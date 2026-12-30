use tui_lipan::prelude::*;
use tui_lipan::{TerminalColorPalette, TerminalKeyModes};

use crate::AppRoot;
use crate::actions::execute_action;
use crate::control::{
    CaptureRender, CaptureScrollback, ControlCommand, ControlEnvelope, ControlErrorCode,
    ControlResponse,
};
use crate::input::Action;
use crate::input::send_keys::{SendKeysItem, parse_send_keys_arg};
use crate::ops::focus::{
    focus_pane_anywhere, move_focused_to_workspace, request_current_pane_focus, switch_workspace,
};
use crate::pane::id::PaneId;
use crate::pane::lifecycle::{find_pane_mut, spawn_interactive_pane_with_focus};
use crate::state::PaneIdentity;
use tui_lipan::key_event_to_bytes;

/// The documents this endpoint answers with are the CLI's contract, not this module's, so their
/// shapes live in [`crate::control`] and both control surfaces fill the same types.
use crate::control::{NewPaneAccepted, PaneCapture, PaneInfo, UiCapture};

pub(crate) fn handle_control_request(
    ctx: &mut Context<AppRoot>,
    envelope: ControlEnvelope,
) -> Update {
    handle_request(ctx, envelope, false)
}

/// Run a layout write the session server relayed to this UI because it holds layout control.
///
/// The request comes from the session's host, not from this machine, so a split opens in the
/// session, never in this UI's scratchpad, and in the directory the request names there.
/// [`crate::ops::controller_relay`] has already refused everything that is not such a write.
pub(crate) fn handle_relayed_request(
    ctx: &mut Context<AppRoot>,
    envelope: ControlEnvelope,
) -> Update {
    handle_request(ctx, envelope, true)
}

fn handle_request(
    ctx: &mut Context<AppRoot>,
    mut envelope: ControlEnvelope,
    relayed: bool,
) -> Update {
    if let Err(response) = crate::ops::caller_context::validate(&ctx.state, &envelope.request) {
        let _ = envelope.reply.send(response);
        return Update::none();
    }
    if envelope
        .request
        .extension
        .as_ref()
        .is_some_and(|provenance| {
            !crate::config::provenance_is_active(&ctx.state.extension_generations, provenance)
        })
    {
        let _ = envelope.reply.send(ControlResponse::error_with(
            ControlErrorCode::ExtensionInactive,
            "extension generation is not active",
        ));
        return Update::none();
    }
    // A placed worker's request is admitted here, in the same update that carries it out, so the
    // session it was checked against is the session it acts on.
    let mut attribution = None;
    if let Some(worker) = envelope.worker {
        let admission =
            crate::ops::extension_workers::live_worker(&ctx.state, worker).and_then(|worker| {
                attribution = Some(worker.clone());
                crate::ops::extension_workers::admit(&ctx.state, worker, &envelope.request)
            });
        match admission {
            Err(response) => {
                let _ = envelope.reply.send(response);
                return Update::none();
            }
            Ok(crate::ops::extension_workers::Admission::EmptyListing) => {
                let response = match envelope.request.command {
                    ControlCommand::AgentsList => {
                        ControlResponse::ok(crate::control::AgentListPayload(Vec::new()))
                    }
                    _ => ControlResponse::ok(crate::control::PaneListPayload(Vec::new())),
                };
                let _ = envelope.reply.send(response);
                return Update::none();
            }
            Ok(crate::ops::extension_workers::Admission::Proceed) => {}
        }
    }
    if envelope.request.command.pane_wait().is_some() {
        return crate::ops::capture_wait::start(ctx, envelope);
    }
    if let Some(response) = linked_control(&ctx.state, &envelope, relayed) {
        let _ = envelope.reply.send(response);
        return Update::none();
    }
    // What a pane says about itself goes to its own session, on screen or held in the background.
    let caller_epoch = if envelope.request.source_session.is_some()
        && envelope.request.command.speaks_for_caller()
    {
        match crate::ops::attached_control::route(&ctx.state, &envelope.request) {
            Ok(epoch) => Some(epoch),
            Err(response) => {
                let _ = envelope.reply.send(response);
                return Update::none();
            }
        }
    } else {
        None
    };
    let extension = envelope.request.extension.clone();
    let response = match envelope.request.command {
        ControlCommand::Unknown => ControlResponse::unsupported_command(false),
        ControlCommand::ListPanes => list_panes(ctx, attribution.as_ref()),
        ControlCommand::Linked { .. } => return crate::ops::linked_store::control(ctx, envelope),
        ControlCommand::ListAttachedPanes => list_attached_panes(ctx, attribution.as_ref()),
        ControlCommand::LayoutGet { workspace } => {
            layout_report(ctx, workspace, attribution.is_some())
        }
        ControlCommand::LayoutSet {
            workspace,
            layout,
            master_ratio,
            tidy,
            if_revision,
        } => match crate::control::LayoutEdit::validate(layout, master_ratio, tidy) {
            Ok(edit) => layout_set(ctx, workspace, edit, if_revision),
            Err(response) => response,
        },
        ControlCommand::PaneSet {
            target,
            floating,
            fullscreen,
            minimized,
            rect,
            rect_fraction,
            split_ratio,
            width_ratio,
            place,
            if_revision,
        } => match crate::control::PaneEdit::validate(
            floating,
            fullscreen,
            minimized,
            rect,
            rect_fraction,
            split_ratio,
            width_ratio,
            place,
        ) {
            Ok(edit) => pane_set(ctx, target, edit, if_revision),
            Err(response) => response,
        },
        ControlCommand::PaneMove {
            target,
            workspace,
            if_revision,
        } => pane_move(ctx, target, workspace, if_revision),
        ControlCommand::AdoptPane { .. } => ControlResponse::unsupported_command(false),
        ControlCommand::TransferPane {
            target,
            ref mut reference,
            ..
        } => {
            if extension.is_some() {
                ControlResponse::error_with(
                    ControlErrorCode::NotPermitted,
                    "an extension cannot transfer panes between sessions",
                )
            } else if let Some(pane) =
                crate::pane::lifecycle::find_pane_in_namespace(&ctx.state, target, false)
                    .filter(|pane| !pane.closing)
            {
                let Some(current) =
                    ctx.state
                        .current()
                        .session_instance
                        .as_ref()
                        .and_then(|instance| {
                            crate::control::LinkedPaneRef::from_launch(
                                instance,
                                target,
                                pane.pty_generation,
                                pane.link_launch,
                            )
                        })
                else {
                    let _ = envelope.reply.send(ControlResponse::error_with(
                        ControlErrorCode::Conflict,
                        "the pane has not finished starting",
                    ));
                    return Update::none();
                };
                reference.get_or_insert(current);
                crate::ops::attached_control::send(
                    ctx,
                    envelope.request,
                    crate::state::AttachedReply::Control(envelope.reply),
                );
                return Update::none();
            } else {
                ControlResponse::error_with(ControlErrorCode::PaneNotFound, "shared pane not found")
            }
        }
        ControlCommand::PaneSwap {
            target,
            with,
            if_revision,
        } => pane_swap(ctx, target, with, if_revision),
        ControlCommand::PaneReveal { target } => pane_reveal(ctx, target),
        ControlCommand::PaneClose {
            target,
            if_revision,
        } => {
            // Closing schedules the pane's prune once its close animation ends, so the update is
            // this arm's to return rather than the plain redraw every other reply gets.
            let (response, update) = pane_close(ctx, target, if_revision);
            let _ = envelope.reply.send(response);
            return update;
        }
        ControlCommand::AgentsList => ControlResponse::ok(crate::control::AgentListPayload(
            list_agents(ctx, crate::control::AgentListing::Conversations),
        )),
        ControlCommand::AgentsOverview => ControlResponse::ok(
            crate::control::GlobalAgentListPayload(crate::ops::agents::overview(&ctx.state)),
        ),
        ControlCommand::AgentGo { location } => {
            match crate::ops::agents::location_from_spec(&ctx.state, &location) {
                Ok(location) => {
                    let update = crate::ops::agents::go_to(ctx, location);
                    let _ = envelope.reply.send(ControlResponse::empty());
                    return update;
                }
                Err(message) => ControlResponse::error_with(
                    crate::control::ControlErrorCode::InvalidArgument,
                    message,
                ),
            }
        }
        ControlCommand::ExtensionRuntimeStatus => {
            ControlResponse::ok(crate::ops::placement::status_report(&ctx.state))
        }
        ControlCommand::PortsList => {
            ControlResponse::ok(crate::ops::ports::list_control_forwards(&ctx.state))
        }
        ControlCommand::PortsForward {
            remote,
            host,
            port,
            local_port,
        } => {
            let (response, update) = crate::ops::ports::control_forward(
                ctx,
                remote.as_deref(),
                host.as_deref(),
                port,
                local_port,
            );
            let _ = envelope.reply.send(response);
            return update;
        }
        ControlCommand::PortsClose { remote, host, port } => {
            let (response, update) =
                crate::ops::ports::control_close(ctx, remote.as_deref(), host.as_deref(), port);
            let _ = envelope.reply.send(response);
            return update;
        }
        // A UI has no session server's deployment store. `extensions deploy`, `undeploy`, and a
        // status that named a session are routed there by the CLI; reaching these here means the
        // caller addressed a UI directly.
        ControlCommand::ExtensionsDeploy { .. }
        | ControlCommand::ExtensionsUndeploy { .. }
        | ControlCommand::ExtensionsStatus => ControlResponse::error_with(
            crate::control::ControlErrorCode::Unsupported,
            "extension deployments belong to a session server; pass `--session <NAME>`",
        ),
        // The CLI sends these from a pane to its own session server; reaching a UI means the
        // caller is outside any session.
        ControlCommand::AgentAsk { .. }
        | ControlCommand::AgentSent { .. }
        | ControlCommand::AgentReply { .. }
        | ControlCommand::AgentReplyLater { .. }
        | ControlCommand::AgentAwait { .. }
        | ControlCommand::AgentRequest { .. }
        | ControlCommand::AgentRequests { .. }
        | ControlCommand::AgentCancel { .. }
        | ControlCommand::AgentAttach { .. }
        | ControlCommand::AgentAttachCancel { .. } => ControlResponse::error_with(
            crate::control::ControlErrorCode::Unsupported,
            "agent requests belong to a session server; run this from a pane or pass `--session <NAME>`",
        ),
        ControlCommand::ShareGrant { .. }
        | ControlCommand::ShareRevoke { .. }
        | ControlCommand::ShareList => ControlResponse::error_with(
            crate::control::ControlErrorCode::Unsupported,
            "sharing belongs to a session server; use `rozi sessions share <NAME>`",
        ),
        ControlCommand::AgentGet { target } => match resolve_agent(ctx, &target) {
            Ok(agent) => ControlResponse::ok(agent),
            Err(response) => response,
        },
        ControlCommand::AgentRead { target, scrollback } => match resolve_agent(ctx, &target) {
            Ok(agent) => match validate_agent_input_reference(ctx, &agent.reference) {
                Ok(()) => capture_pane(
                    ctx,
                    Some(agent.pane),
                    scrollback,
                    CaptureRender::Text,
                    None,
                    false,
                ),
                Err(response) => response,
            },
            Err(response) => response,
        },
        ControlCommand::Metrics => {
            let response = runtime_metrics(ctx);
            let _ = envelope.reply.send(response);
            return Update::none();
        }
        ControlCommand::Focus { target } => focus_target(ctx, target),
        ControlCommand::SendText { target, text, .. } => {
            send_text(ctx, target.or(envelope.request.source_pane), text)
        }
        ControlCommand::SendKeys {
            target,
            keys,
            literal,
            ..
        } => send_keys(ctx, target.or(envelope.request.source_pane), keys, literal),
        ControlCommand::SendMouse { target, action, .. } => {
            return send_mouse(
                ctx,
                target.or(envelope.request.source_pane),
                action,
                envelope.reply,
            );
        }
        ControlCommand::NewPane {
            command,
            argv,
            local_cwd,
            cwd,
            title,
            keep_open,
            focus,
            workspace,
            size,
            target,
            split_ratio,
            direction,
        } => {
            let placement = match crate::control::SplitPlacement::validate(
                target,
                workspace,
                split_ratio,
                direction,
            ) {
                Ok(placement) => placement,
                Err(response) => {
                    let _ = envelope.reply.send(response);
                    return Update::none();
                }
            };
            return new_pane(
                ctx,
                envelope.request.source_pane,
                NewPaneRequest {
                    command,
                    argv,
                    cwd: if relayed || ctx.state.current().remote_host.is_some() {
                        cwd
                    } else {
                        local_cwd.or(cwd)
                    },
                    title,
                    keep_open,
                    focus,
                    workspace,
                    size,
                    placement,
                    relayed,
                },
                envelope.reply,
            );
        }
        ControlCommand::RunAction { action } => {
            return run_action(ctx, &action, envelope.reply);
        }
        ControlCommand::CapturePane {
            target,
            scrollback,
            render,
            scale,
            wait: _,
            image_pixels,
        } => capture_pane(
            ctx,
            target.or(envelope.request.source_pane),
            scrollback,
            render,
            scale,
            image_pixels,
        ),
        ControlCommand::CaptureUi {
            render,
            scale,
            image_pixels,
        } => {
            let form = crate::control::capture_scale(render, scale).and_then(|scale| {
                crate::control::capture_image_pixels(render, image_pixels)
                    .map(|image_pixels| (render, scale, image_pixels))
            });
            match form {
                Ok(form) => capture_ui(ctx, form, envelope.reply),
                Err(response) => {
                    let _ = envelope.reply.send(response);
                }
            }
            return Update::none();
        }
        ControlCommand::Notify {
            message,
            title,
            level,
        } => match &attribution {
            // A toast from another machine names it, so it cannot pass for this client's own.
            Some(worker) => notify_command(
                ctx,
                crate::ops::extension_workers::attribute(worker, &message),
                title.map(|title| crate::ops::extension_workers::attribute(worker, &title)),
                level,
            ),
            None => notify_command(ctx, message, title, level),
        },
        ControlCommand::CommandVisibility { command, visible } => {
            crate::ops::command_visibility::set(
                &mut ctx.state,
                extension.as_ref(),
                &command,
                visible,
            )
        }
        ControlCommand::SwitchWorkspace { index } => switch_workspace_command(ctx, index),
        ControlCommand::MoveToWorkspace { index } => move_to_workspace_command(ctx, index),
        ControlCommand::Popup {
            command,
            cwd,
            width,
            height,
            title,
            keep_open,
        } => {
            let keep_open = keep_open.unwrap_or(true);
            if let Some(update) = crate::ops::session::ensure_session_for_pty(
                ctx,
                crate::state::PendingSessionAction::Popup {
                    command: command.clone(),
                    cwd: cwd.clone(),
                    width,
                    height,
                    title: title.clone(),
                    keep_open,
                },
            ) {
                ctx.state.pending_control_reply = Some(envelope.reply);
                return update;
            }
            match crate::ops::popup::open(
                ctx,
                command,
                cwd,
                width,
                height,
                title,
                keep_open,
                Vec::new(),
            ) {
                Ok(update) => {
                    let _ = envelope.reply.send(ControlResponse::empty());
                    return update;
                }
                Err(error) => ControlResponse::error(error),
            }
        }
        ControlCommand::Subscribe { .. } => {
            ControlResponse::error("subscribe is handled by the control listener")
        }
        ControlCommand::Publish { .. } => {
            ControlResponse::error("publish is handled by the control listener")
        }
        ControlCommand::SidebarPublish { .. } => {
            ControlResponse::error("sidebar-publish is handled by the control listener")
        }
        ControlCommand::MenuPublish { .. } => {
            ControlResponse::error("menu-publish is handled by the control listener")
        }
        ControlCommand::Pick { .. } => {
            ControlResponse::error("pick is handled by the control listener")
        }
        ControlCommand::Prompt { .. } => {
            ControlResponse::error("prompt is handled by the control listener")
        }
        ControlCommand::PaneLogging { target, enabled } => {
            let id = target
                .or(envelope.request.source_pane)
                .or(ctx.state.focused_pane());
            match id.and_then(|id| crate::pane::lifecycle::find_pane(&ctx.state, id)) {
                Some(pane) => {
                    if let Some(client) = ctx.state.pty_client_for_pane(pane.id) {
                        client.set_pane_logging(
                            pane.id,
                            pane.pty_generation,
                            crate::pane::lifecycle::pane_is_local(&ctx.state, pane.id),
                            enabled.unwrap_or(!pane.logging),
                        );
                    }
                    ControlResponse::empty()
                }
                None => {
                    ControlResponse::error_with(ControlErrorCode::PaneNotFound, "pane not found")
                }
            }
        }
        ControlCommand::SetStatus {
            target,
            status,
            reason,
        } => set_status(
            ctx,
            target.or(envelope.request.source_pane).or_else(|| {
                // The focused pane is the session on screen's, never a caller's elsewhere.
                caller_epoch
                    .is_none()
                    .then(|| ctx.state.focused_pane())
                    .flatten()
            }),
            caller_epoch,
            status,
            reason,
        ),
        ControlCommand::Context => {
            let displayed = ctx.state.current().session_instance.clone();
            let held: Vec<_> = std::iter::once(ctx.state.current())
                .chain(ctx.state.background.values())
                .filter_map(|attachment| attachment.session_instance.clone())
                .collect();
            ControlResponse::ok(crate::control::UiContextMetadata {
                displayed_session: displayed,
                held_sessions: held,
                controls_layout: ctx.state.current().session_attached
                    && ctx.state.current().is_controller(),
                terminal_engine: Some(crate::pane::TERMINAL_ENGINE.into()),
            })
        }
        ControlCommand::Invoke { .. }
        | ControlCommand::InvocationList
        | ControlCommand::InvocationCancel { .. }
        | ControlCommand::ActionsList => {
            return crate::ops::attached_control::forward_action(
                ctx,
                envelope.request,
                envelope.reply,
                envelope.caller,
            );
        }
        ControlCommand::AgentsAvailable
        | ControlCommand::AgentResponse { .. }
        | ControlCommand::AgentResponses { .. }
        | ControlCommand::AgentWait { .. }
        | ControlCommand::AgentPrompt { .. }
        | ControlCommand::AgentQuestion { .. }
        | ControlCommand::AgentAnswer { .. }
        | ControlCommand::AgentSeen { .. } => {
            return crate::ops::attached_control::forward_agent(
                ctx,
                envelope.request,
                envelope.reply,
            );
        }
        ControlCommand::RecordStart { .. }
        | ControlCommand::RecordStop { .. }
        | ControlCommand::RecordList
        | ControlCommand::RecordMark { .. } => {
            return crate::ops::attached_control::forward_recording(
                ctx,
                envelope.request,
                envelope.reply,
            );
        }
        ControlCommand::RecordUiStart {
            output,
            max_fps,
            duration_ms,
            max_bytes,
            force,
            hide_indicator,
        } => {
            return crate::ops::ui_recording::start_command(
                ctx,
                crate::ops::ui_recording::StartRequest {
                    output,
                    max_fps,
                    duration_ms,
                    max_bytes,
                    force,
                    hide_indicator,
                },
                envelope.reply,
            );
        }
        ControlCommand::RecordUiStop => {
            return crate::ops::ui_recording::stop_command(ctx, envelope.reply);
        }
        ControlCommand::RecordUiMark { label } => {
            crate::ops::ui_recording::mark_command(ctx, &label)
        }
        ControlCommand::AgentReport {
            response,
            target,
            agent,
            integration,
            state,
            reason,
            native_session,
            unless_quiet,
            ended,
            seq,
        } => {
            return report_agent(
                ctx,
                target.or(envelope.request.source_pane),
                caller_epoch,
                Some(agent),
                integration,
                Some(state),
                response,
                reason,
                native_session,
                unless_quiet,
                ended,
                seq,
                envelope.reply,
            );
        }
        ControlCommand::AgentSession {
            target,
            agent,
            native_session,
            from_hook,
            response: _,
        } => {
            if from_hook {
                let _ = envelope.reply.send(ControlResponse::error_with(
                    ControlErrorCode::Unsupported,
                    "use rozi --here agents report --from-hook to reach the pane's session directly",
                ));
                return Update::none();
            }
            return report_agent_session(
                ctx,
                target.or(envelope.request.source_pane),
                caller_epoch,
                agent,
                native_session,
                envelope.reply,
            );
        }
        ControlCommand::AgentRelease {
            target,
            integration,
            seq,
        } => {
            return report_agent(
                ctx,
                target.or(envelope.request.source_pane),
                caller_epoch,
                None,
                integration,
                None,
                None,
                None,
                None,
                None,
                false,
                seq,
                envelope.reply,
            );
        }
    };
    let _ = envelope.reply.send(response);
    Update::full()
}

pub(super) fn unsupported_linked_target(id: PaneId) -> ControlResponse {
    ControlResponse::error_with(
        ControlErrorCode::Unsupported,
        format!(
            "Pane {id} is a linked tile. Run this command on the original pane in its own session."
        ),
    )
}

/// Resolve client-local tiles before any operation can treat their ids as server pane ids.
/// A placed worker, controller relay or verified session request has no cross-session authority.
fn linked_control(
    state: &crate::state::State,
    envelope: &ControlEnvelope,
    relayed: bool,
) -> Option<ControlResponse> {
    use crate::control::ControlCommand::*;
    let request = &envelope.request;
    let command = &request.command;
    let source = request.source_pane;
    let scoped = relayed || envelope.worker.is_some() || request.caller_context.is_some();
    let is_tile = |id| crate::pane::pty_events::input::linked_tile(state, id, false).is_some();
    // Tiles have no processes, so one can never be the calling pane.
    if let Some(id) = source.filter(|id| is_tile(*id)) {
        return Some(unsupported_linked_target(id));
    }
    if command.relays_to_controller() {
        return command
            .relayed_targets(source)
            .into_iter()
            .find(|id| is_tile(*id))
            .map(unsupported_linked_target);
    }
    let id = match command {
        SendText { target, .. }
        | SendKeys { target, .. }
        | SendMouse { target, .. }
        | CapturePane { target, .. }
        | PaneLogging { target, .. }
        | SetStatus { target, .. }
        | RecordStart { target, .. } => target.or(source).or_else(|| state.focused_pane()),
        RecordStop { target, .. }
        | RecordMark { target, .. }
        | AgentReport { target, .. }
        | AgentSession { target, .. }
        | AgentRelease { target, .. } => target.or(source),
        PaneReveal { target } | Focus { target } => Some(*target),
        MoveToWorkspace { .. } => state.focused_pane(),
        RunAction { .. } if scoped => state.focused_pane(),
        _ => match command.routed_agent_target() {
            Some(crate::control::AgentTarget::Pane(id)) => Some(*id),
            _ => None,
        },
    }?;
    // A pane-originated recording can be routed to a parked attachment.
    if matches!(
        command,
        RecordStart { .. } | RecordStop { .. } | RecordMark { .. }
    ) && let Some(instance) = &request.source_session
        && state.background.values().any(|attachment| {
            attachment.session_instance.as_ref() == Some(instance)
                && attachment
                    .workspaces
                    .iter()
                    .flat_map(|ws| &ws.panes)
                    .any(|pane| pane.id == id && pane.linked.is_some())
        })
    {
        return Some(unsupported_linked_target(id));
    }
    let tile = crate::pane::lifecycle::find_pane(state, id)?;
    let link = tile.linked.as_ref()?;
    if scoped {
        return Some(ControlResponse::error_with(
            ControlErrorCode::OutOfScope,
            "Linked tiles are private to the UI.",
        ));
    }
    if matches!(command, Focus { .. } | PaneReveal { .. }) {
        return None;
    }
    if tile.closing {
        return Some(ControlResponse::missing_pane(id, None));
    }
    if !matches!(
        command,
        SendText { .. } | SendKeys { .. } | CapturePane { .. }
    ) {
        return Some(unsupported_linked_target(id));
    }
    Some(linked_pane_command(state, id, link, command))
}

/// Read the same screen the tile displays. Only immediate input has a launch-aware protocol,
/// and its permissions and key modes belong to the source attachment.
fn linked_pane_command(
    state: &crate::state::State,
    id: PaneId,
    link: &crate::control::LinkedPaneRef,
    command: &ControlCommand,
) -> ControlResponse {
    if !state.is_controller() || state.current().is_read_only() {
        return ControlResponse::error_with(
            ControlErrorCode::NotController,
            "Linked tile control requires a controlling UI. Target the original session directly.",
        );
    }
    let (_, source, pane) = match state.linked_screen(link) {
        Ok(resolved) => resolved,
        Err(why) => return ControlResponse::error_with(ControlErrorCode::StaleReference, why),
    };
    if !source.session_attached || source.session_client.is_none() {
        return ControlResponse::error_with(
            ControlErrorCode::SessionNotAttached,
            "linked session is detached",
        );
    }
    if let ControlCommand::CapturePane {
        scrollback,
        render,
        scale,
        image_pixels,
        ..
    } = command
    {
        return capture_screen(id, pane, scrollback.clone(), *render, *scale, *image_pixels);
    }
    if source.is_read_only() {
        return ControlResponse::error_with(
            ControlErrorCode::ReadOnly,
            "linked session is read-only",
        );
    }
    let (_, client) = match crate::pane::pty_events::input::linked_client(state, link) {
        Ok(destination) => destination,
        Err(why) => return ControlResponse::error(why),
    };
    let bytes = match command {
        ControlCommand::SendText { text, .. } => text.as_bytes().to_vec(),
        ControlCommand::SendKeys { keys, literal, .. } => {
            let modes = pane.terminal.screen_handle().key_modes();
            match encode_control_keys(keys, *literal, modes) {
                Ok(bytes) => bytes,
                Err(response) => return response,
            }
        }
        _ => return unsupported_linked_target(id),
    };
    client.send_linked_input(link.pane_id, link.generation, link.launch, bytes, true);
    ControlResponse::empty()
}

fn runtime_metrics(ctx: &Context<AppRoot>) -> ControlResponse {
    if let Some(client) = &ctx.state.current().session_client {
        // Refresh asynchronously for the next sample; this response always uses the cache.
        client.request_runtime_metrics();
    }
    ControlResponse::ok(ctx.state.current().runtime_metrics())
}

impl PaneInfo {
    /// Scratch panes report workspace `0`; a tiled pane reports its one-based workspace number.
    fn new(
        pane: &crate::state::Pane,
        workspace: usize,
        session: &str,
        session_instance: Option<&crate::session::protocol::SessionInstanceId>,
    ) -> Self {
        // A linked tile's id belongs to the UI. Only the original pane has a server reference.
        let session_instance = session_instance.filter(|_| pane.linked.is_none());
        // The agent a pane id names: its own, or the published row on screen.
        let runtime = match crate::session::protocol::pane_agent(
            pane.agent_runtimes(),
            &pane.terminal.published_rows,
        ) {
            crate::session::protocol::PaneAgent::One(runtime) => Some(*runtime),
            _ => None,
        };
        Self {
            session: session.to_string(),
            id: pane.id,
            reference: session_instance.map(|session_instance| crate::session::protocol::PaneRef {
                session_instance: session_instance.clone(),
                pane_id: pane.id,
                generation: pane.pty_generation,
            }),
            link: pane.linked.clone().or_else(|| {
                session_instance.and_then(|instance| {
                    crate::control::LinkedPaneRef::from_launch(
                        instance,
                        pane.id,
                        pane.pty_generation,
                        pane.link_launch,
                    )
                })
            }),
            on_screen: true,
            agent_ref: session_instance
                .and_then(|_| runtime.as_ref().map(|runtime| runtime.reference.clone())),
            title: pane.display_title(pane.terminal.title()),
            // A title an older server sent may be the user's name for the pane.
            program_title: pane
                .terminal
                .title()
                .filter(|_| pane.terminal.title_from_program),
            workspace,
            command: pane
                .identity
                .launch
                .as_ref()
                .and_then(crate::pane::launch::PaneLaunch::shell_command)
                .map(str::to_string),
            argv: pane
                .identity
                .launch
                .as_ref()
                .and_then(crate::pane::launch::PaneLaunch::argv)
                .map(<[String]>::to_vec),
            foreground_program: pane.terminal.foreground_program.clone(),
            foreground_programs: pane.terminal.foreground_programs.clone(),
            foreground_arguments: pane.terminal.foreground_arguments.clone(),
            foreground_pid: pane.terminal.foreground_pid,
            cwd: pane.live_cwd().or_else(|| pane.identity.cwd.clone()),
            status: pane.terminal.status_text(),
            reported_status: pane
                .terminal
                .reported_status
                .as_ref()
                .map(|status| status.value.clone()),
            status_reason: pane
                .terminal
                .reported_status
                .as_ref()
                .and_then(|status| status.reason.clone()),
            agent: runtime.as_ref().map(|runtime| runtime.identity.id.clone()),
            agent_state: runtime
                .as_ref()
                .map(|runtime| runtime.state.as_str().to_string()),
            agent_session: pane
                .terminal
                .agent_integration
                .as_ref()
                .and_then(|report| report.native_session.clone()),
            recording: pane.terminal.recording,
            floating: pane.floating,
            pinned: pane.pinned,
            minimized: pane.minimized,
        }
    }
}

/// The session name a report carries, qualified with its host when the attachment is remote so
/// two same-name sessions do not look interchangeable.
fn session_label(attachment: &crate::state::Attachment) -> String {
    let name = attachment.session_name.as_deref().unwrap_or("local");
    attachment
        .remote_host
        .as_deref()
        .map_or_else(|| name.to_string(), |host| format!("{name}@{host}"))
}

/// The canvas this UI's shared rects are measured against: the controller's canonical canvas for
/// a follower, this client's own pane canvas otherwise - the one it commits with.
fn layout_canvas(ctx: &Context<AppRoot>) -> (u16, u16) {
    ctx.state.follower_canonical_canvas().unwrap_or_else(|| {
        let bounds = ctx
            .state
            .canvas_bounds_from_terminal_viewport(ctx.viewport());
        (
            bounds.w.round().max(1.0) as u16,
            bounds.h.round().max(1.0) as u16,
        )
    })
}

/// Send any layout change this UI is still debouncing, then name the revision its layout has.
///
/// A controller pipelines commits ahead of the server's acknowledgement, so its layout's revision
/// is the one it last sent (`assumed_rev`); `committed` says whether the server has confirmed it.
/// Flushing first is what makes that revision describe the layout the report shows: without it a
/// change still inside the debounce window would have no revision at all. A follower has nothing
/// of its own to send and reports what it applied.
fn flushed_revision(ctx: &mut Context<AppRoot>) -> (Option<u64>, bool) {
    crate::ops::session::flush_layout_commit(ctx);
    match ctx.state.current().shared.as_ref() {
        None => (None, true),
        Some(shared) if shared.is_controller() => (
            Some(shared.assumed_rev),
            shared.assumed_rev == shared.layout_rev
                && shared.spawn_in_flight.is_none()
                && ctx.state.current().pending_spawns.is_empty(),
        ),
        Some(shared) => (Some(shared.layout_rev), true),
    }
}

/// Describe `layout`'s workspaces, adding where this UI draws each pane of the one it shows.
fn workspace_reports(
    ctx: &Context<AppRoot>,
    layout: &crate::layout::shared::SharedLayout,
    only: Option<usize>,
) -> Vec<crate::control::WorkspaceLayout> {
    let attachment = ctx.state.current();
    let mut workspaces = crate::control::WorkspaceLayout::from_shared(
        layout,
        only,
        attachment.session_instance.as_ref(),
    );
    let active_workspace = attachment.active_workspace + 1;
    if let Some(active) = workspaces
        .iter_mut()
        .find(|workspace| workspace.index == active_workspace)
    {
        let view_rects = crate::view::settled_active_pane_rects(&ctx.state, ctx.viewport());
        for pane in &mut active.panes {
            pane.view_rect = view_rects
                .iter()
                .find(|(id, _)| *id == pane.id)
                .map(|(_, rect)| crate::control::CellRect::from_float(*rect));
        }
    }
    workspaces
}

/// The shared document `layout get` describes from this UI.
///
/// A follower reports the document it last applied, exactly as the server holds it. Rebuilding one
/// from its own `State` would be wrong wherever the two differ: a document the server started for a
/// headless `split` names only the workspaces it placed panes in, and the follower's other
/// workspaces carry its local defaults, which nobody shared. A controller's own `State` *is* the
/// layout, and it commits that document on its next update whether or not anyone asks - so that
/// is the one it reports.
fn reported_layout(ctx: &Context<AppRoot>) -> crate::layout::shared::SharedLayout {
    ctx.state
        .current()
        .shared
        .as_ref()
        .filter(|shared| !shared.is_controller())
        .and_then(|shared| shared.last_committed_layout.clone())
        .unwrap_or_else(|| {
            crate::layout::shared::shared_layout_from_state(&ctx.state, layout_canvas(ctx))
        })
}

/// `layout get` from this UI.
///
/// The shared half is built from the document this client would commit, measured against
/// [`layout_canvas`]. That is the same document a session endpoint reports, so the two answers
/// agree once the client's changes are committed. The client half adds what only this UI knows:
/// focus, the workspace it shows, and where it draws each pane.
fn layout_report(
    ctx: &mut Context<AppRoot>,
    workspace: Option<usize>,
    worker: bool,
) -> ControlResponse {
    if let Err(response) = crate::control::validate_layout_workspace(workspace) {
        return response;
    }
    let (revision, committed) = flushed_revision(ctx);
    let layout = reported_layout(ctx);
    let workspaces = workspace_reports(ctx, &layout, workspace);
    let viewport = ctx.viewport();
    let attachment = ctx.state.current();
    ControlResponse::ok(crate::control::LayoutReport {
        session: session_label(attachment),
        revision,
        canvas: Some(crate::control::CellSize {
            cols: layout.canvas_cols,
            rows: layout.canvas_rows,
        }),
        workspaces,
        unplaced_panes: Vec::new(),
        client: Some(crate::control::ClientLayoutView {
            active_workspace: attachment.active_workspace + 1,
            focused_pane: attachment.focused_pane.filter(|id| {
                !worker
                    || crate::pane::pty_events::input::linked_tile(&ctx.state, *id, false).is_none()
            }),
            controller: ctx.state.is_controller(),
            committed,
            viewport: crate::control::CellSize {
                cols: viewport.w,
                rows: viewport.h,
            },
        }),
    })
}

/// Refuse a layout write from a UI that may not make one, before anything is checked or changed.
///
/// The same lease that stops a follower's keyboard stops its socket: a script driving a follower
/// would otherwise reshape a session someone else is arranging.
fn layout_write_gate(ctx: &Context<AppRoot>) -> std::result::Result<(), ControlResponse> {
    if ctx
        .state
        .current()
        .shared
        .as_ref()
        .is_some_and(|shared| shared.read_only)
    {
        return Err(ControlResponse::error_with(
            ControlErrorCode::ReadOnly,
            "this UI is attached read-only and cannot change the layout",
        ));
    }
    if !ctx.state.is_controller() {
        return Err(ControlResponse::error_with(
            ControlErrorCode::NotController,
            "this UI does not hold layout control; take control first, or change the layout from the UI that has it",
        ));
    }
    Ok(())
}

/// The checks every layout write makes before looking at its target: authority, then revision.
///
/// A pointer gesture ends between the two. Ending a lifted tiled pane's drag drops it, which is a
/// revision of its own, so `if_revision` is checked against the layout the write will actually edit.
/// A write refused for its revision has still ended the gesture; one refused for authority has not.
fn layout_write_preflight(
    ctx: &mut Context<AppRoot>,
    if_revision: Option<u64>,
) -> std::result::Result<(), ControlResponse> {
    layout_write_gate(ctx)?;
    crate::ops::resize_move::finish_shared_pointer_gesture(ctx);
    let (revision, _) = flushed_revision(ctx);
    crate::control::check_if_revision(if_revision, revision)
}

/// The zero-based workspace holding live pane `target`, and whether it floats.
fn locate_layout_pane(
    ctx: &Context<AppRoot>,
    target: PaneId,
) -> std::result::Result<(usize, bool), ControlResponse> {
    let found = ctx
        .state
        .current()
        .workspaces
        .iter()
        .enumerate()
        .find_map(|(index, workspace)| {
            workspace
                .panes
                .iter()
                .find(|pane| pane.id == target && !pane.closing)
                .map(|pane| (index, pane.floating))
        });
    if let Some((index, _)) = found
        && !ctx.state.shows_workspace(index)
    {
        return Err(another_windows_workspace(index + 1));
    }
    found.ok_or_else(|| {
        if ctx.state.scratch.panes.iter().any(|pane| pane.id == target) {
            ControlResponse::error_with(
                ControlErrorCode::Unsupported,
                format!(
                    "pane {target} is a scratch pane, which is client-local and has no shared layout"
                ),
            )
        } else {
            ControlResponse::error_with(
                ControlErrorCode::PaneNotFound,
                format!("pane {target} not found"),
            )
        }
    })
}

/// Commit a layout write and describe the workspace it touched.
fn layout_change_reply(
    ctx: &mut Context<AppRoot>,
    changed: bool,
    workspace: usize,
    layout: crate::layout::shared::SharedLayout,
) -> ControlResponse {
    if changed {
        // Arranging a session is using it: from here on it is not a disposable one.
        ctx.state.current_mut().engaged = true;
    }
    crate::ops::session::control_lease::commit_layout_document(
        &mut ctx.state,
        layout.clone(),
        false,
    );
    let (revision, committed) = flushed_revision(ctx);
    let Some(workspace) = workspace_reports(ctx, &layout, Some(workspace + 1)).pop() else {
        return ControlResponse::error(format!("workspace {} is missing", workspace + 1));
    };
    ControlResponse::ok(crate::control::LayoutChange {
        changed,
        revision,
        committed,
        workspace,
    })
}

/// Spatial depends on the session retaining and validating absolute places.
pub(crate) fn spatial_unavailable(state: &crate::state::State) -> Option<String> {
    crate::input::capability_disabled_reason(
        Some(crate::session::protocol::Capability::SpatialLayout),
        state
            .current()
            .session_client
            .as_ref()
            .map(|client| client.capabilities()),
    )
}

/// `layout set` from this UI. `workspace` is one-based.
fn layout_set(
    ctx: &mut Context<AppRoot>,
    workspace: usize,
    edit: crate::control::LayoutEdit,
    if_revision: Option<u64>,
) -> ControlResponse {
    let index = workspace.wrapping_sub(1);
    if let Err(response) = crate::control::validate_layout_workspace(Some(workspace))
        .and_then(|()| layout_write_preflight(ctx, if_revision))
        .and_then(|()| edit.check(ctx.state.current().workspaces[index].layout_kind))
    {
        return response;
    }
    if (edit.kind == Some(crate::layout::model::LayoutKind::Spatial) || edit.tidy)
        && let Some(reason) = spatial_unavailable(&ctx.state)
    {
        return ControlResponse::error_with(ControlErrorCode::Unsupported, reason);
    }
    let mut layout = crate::layout::shared::live_layout_from_state(&ctx.state, layout_canvas(ctx));
    let mut changed = edit
        .kind
        .is_some_and(|kind| layout.set_layout_kind(index, kind));
    if edit.tidy {
        changed |= layout.tidy(index);
    }
    if let Some(ratio) = edit.master_ratio {
        changed |= layout.set_master_ratio(index, ratio);
    }
    crate::layout::shared::reconcile_controller_layout(&mut ctx.state, &layout);
    if changed && edit.kind.is_some() {
        let workspace = &mut ctx.state.current_mut().workspaces[index];
        workspace.last_move_swap = None;
        workspace.last_directional_focus = None;
    }
    if changed && index == ctx.state.current().active_workspace {
        ctx.state.commands_dirty = true;
        ctx.state.animation = crate::layout::anim::GeometryAnimation::AxisChange;
        if !ctx.state.scratch_visible
            && let Some(id) = ctx.state.focused_pane()
        {
            crate::ops::spatial::reveal(&mut ctx.state, id);
        }
    }
    layout_change_reply(ctx, changed, index, layout)
}

/// `pane set` from this UI.
///
/// The shared document resolves the edit. Reconciliation preserves existing terminals and local
/// view state; presentation consequences apply after the document is settled.
fn pane_set(
    ctx: &mut Context<AppRoot>,
    target: PaneId,
    edit: crate::control::PaneEdit,
    if_revision: Option<u64>,
) -> ControlResponse {
    let (index, floating_now) = match layout_write_preflight(ctx, if_revision)
        .and_then(|()| locate_layout_pane(ctx, target))
    {
        Ok(found) => found,
        Err(response) => return response,
    };
    if edit.place.is_some()
        && let Some(reason) = spatial_unavailable(&ctx.state)
    {
        return ControlResponse::error_with(ControlErrorCode::Unsupported, reason);
    }
    if edit.minimized.is_some()
        && let Some(reason) = crate::ops::minimize::unsupported_reason(&ctx.state)
    {
        return ControlResponse::error_with(ControlErrorCode::Unsupported, reason);
    }
    let in_split = {
        let workspace = &ctx.state.current().workspaces[index];
        crate::layout::effective_tile_tree(workspace, None)
            .is_some_and(|tree| crate::layout::tiling::leaf_share(&tree, target).is_some())
    };
    if let Err(response) = edit.check_rect_target(floating_now).and_then(|()| {
        edit.check_sizes(
            floating_now,
            ctx.state.current().workspaces[index].layout_kind,
            in_split,
        )
    }) {
        return response;
    }

    let canvas = layout_canvas(ctx);
    let before = crate::layout::shared::live_layout_from_state(&ctx.state, canvas);
    let mut layout = before.clone();
    let changed = match layout.edit_pane(target, edit) {
        Ok(changed) => changed,
        Err(error) => {
            return ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                error.to_string(),
            );
        }
    };
    let old = &before.workspaces[index].panes;
    let new = &layout.workspaces[index].panes;
    let moved = old
        .iter()
        .zip(new)
        .any(|(a, b)| a.floating != b.floating || a.rect != b.rect || a.place != b.place);
    let fullscreen_changed = old
        .iter()
        .zip(new)
        .any(|(a, b)| a.fullscreen != b.fullscreen);
    crate::layout::shared::reconcile_controller_layout(&mut ctx.state, &layout);
    // A preview or hidden workspace has no live terminal size callback.
    if changed
        && edit.place.is_some()
        && let Some(place) = layout.workspaces[index].spatial_place(target)
    {
        let (cols, rows) = layout.pane_geometry.spatial_grid(place);
        crate::pane::pty_events::handle_pane_resize(ctx, target, cols, rows);
    }
    apply_pane_edit_presentation(
        ctx,
        target,
        index,
        changed,
        moved,
        fullscreen_changed,
        edit.floats(floating_now) != floating_now,
    );
    layout_change_reply(ctx, changed, index, layout)
}

fn apply_pane_edit_presentation(
    ctx: &mut Context<AppRoot>,
    target: PaneId,
    index: usize,
    changed: bool,
    moved: bool,
    fullscreen_changed: bool,
    retiled: bool,
) {
    if retiled {
        let workspace = &mut ctx.state.current_mut().workspaces[index];
        workspace.last_move_swap = None;
        workspace.last_directional_focus = None;
    }
    if (moved || fullscreen_changed)
        && let Some(pane) = ctx.state.current_mut().workspaces[index]
            .panes
            .iter_mut()
            .find(|pane| pane.id == target)
    {
        pane.opening = false;
    }
    if changed && index == ctx.state.current().active_workspace {
        ctx.state.animation = if moved {
            crate::layout::anim::GeometryAnimation::TileFloat
        } else if fullscreen_changed {
            crate::layout::anim::GeometryAnimation::Fullscreen
        } else {
            ctx.state.animation
        };
    }
}

/// `pane move` from this UI. `workspace` is one-based.
///
/// Focus stays where it is unless the moved pane had it, and then it falls back inside the
/// workspace the pane left, as it would if the pane had closed.
fn pane_move(
    ctx: &mut Context<AppRoot>,
    target: PaneId,
    workspace: usize,
    if_revision: Option<u64>,
) -> ControlResponse {
    let source = match crate::control::validate_layout_workspace(Some(workspace))
        .and_then(|()| layout_write_preflight(ctx, if_revision))
        .and_then(|()| locate_layout_pane(ctx, target))
    {
        Ok((source, _)) => source,
        Err(response) => return response,
    };
    let destination = workspace - 1;
    if !ctx.state.take_workspace(destination) {
        return another_windows_workspace(workspace);
    }
    let mut layout = crate::layout::shared::live_layout_from_state(&ctx.state, layout_canvas(ctx));
    let changed = match layout.move_pane(target, destination) {
        Ok(changed) => changed,
        Err(error) => return ControlResponse::error(error.to_string()),
    };
    crate::layout::shared::reconcile_controller_layout(&mut ctx.state, &layout);
    if changed {
        apply_pane_move_presentation(ctx, target, source, destination);
    }
    layout_change_reply(ctx, changed, destination, layout)
}

fn apply_pane_move_presentation(
    ctx: &mut Context<AppRoot>,
    target: PaneId,
    source: usize,
    destination: usize,
) {
    for index in [source, destination] {
        let workspace = &mut ctx.state.current_mut().workspaces[index];
        workspace.last_move_swap = None;
        workspace.last_directional_focus = None;
    }
    if let Some(pane) = ctx.state.current_mut().workspaces[destination]
        .panes
        .iter_mut()
        .find(|pane| pane.id == target)
    {
        pane.opening = false;
    }
    let active = ctx.state.current().active_workspace;
    if source == active && !ctx.state.scratch_visible {
        crate::ops::focus::choose_fallback_focus(&mut ctx.state);
    } else {
        let left = &mut ctx.state.current_mut().workspaces[source];
        if left.focused_pane == Some(target) {
            left.focused_pane = crate::ops::focus::first_visible_pane(left);
        }
    }
    if source == active || destination == active {
        ctx.state.animation = crate::layout::anim::GeometryAnimation::TileFloat;
    }
}

/// `pane reveal` from this UI: a view change, not a layout write, so it needs no layout control
/// and leaves the revision and focus alone.
fn pane_reveal(ctx: &mut Context<AppRoot>, target: PaneId) -> ControlResponse {
    let index = match locate_layout_pane(ctx, target) {
        Ok((index, _)) => index,
        Err(response) => return response,
    };
    let changed = crate::ops::focus::reveal_pane(&mut ctx.state, index, target);
    ControlResponse::ok(crate::control::PaneRevealed {
        changed,
        workspace: index + 1,
    })
}

/// `pane swap` from this UI.
fn pane_swap(
    ctx: &mut Context<AppRoot>,
    target: PaneId,
    with: PaneId,
    if_revision: Option<u64>,
) -> ControlResponse {
    let found = layout_write_preflight(ctx, if_revision)
        .and_then(|()| locate_layout_pane(ctx, target))
        .and_then(|first| locate_layout_pane(ctx, with).map(|second| (first, second)));
    let index = match found {
        Ok(((index, false), (other_index, false))) if index == other_index && target != with => {
            index
        }
        Ok(_) => {
            return ControlResponse::error_with(
                ControlErrorCode::InvalidArgument,
                format!(
                    "panes {target} and {with} cannot swap; a swap exchanges two different tiled panes of one workspace"
                ),
            );
        }
        Err(response) => return response,
    };
    let mut layout = crate::layout::shared::live_layout_from_state(&ctx.state, layout_canvas(ctx));
    let changed = match layout.swap_panes(target, with) {
        Ok(changed) => changed,
        Err(error) => return ControlResponse::error(error.to_string()),
    };
    crate::layout::shared::reconcile_controller_layout(&mut ctx.state, &layout);
    if changed {
        let workspace = &mut ctx.state.current_mut().workspaces[index];
        workspace.last_move_swap = None;
        workspace.last_directional_focus = None;
    }
    if changed && index == ctx.state.current().active_workspace {
        ctx.state.animation = crate::layout::anim::GeometryAnimation::TileFloat;
    }
    layout_change_reply(ctx, changed, index, layout)
}

/// `pane close` from this UI: the request is the confirmation, so `[confirm]` is not consulted.
fn pane_close(
    ctx: &mut Context<AppRoot>,
    target: PaneId,
    if_revision: Option<u64>,
) -> (ControlResponse, Update) {
    let index = match layout_write_preflight(ctx, if_revision)
        .and_then(|()| locate_layout_pane(ctx, target))
    {
        Ok((index, _)) => index,
        Err(response) => return (response, Update::none()),
    };
    ctx.state.current_mut().engaged = true;
    let mut layout = crate::layout::shared::live_layout_from_state(&ctx.state, layout_canvas(ctx));
    layout.remove_pane(target);
    let update = crate::pane::lifecycle::close_pane(ctx, target);
    crate::ops::session::control_lease::commit_layout_document(&mut ctx.state, layout, false);
    let (revision, committed) = flushed_revision(ctx);
    let layout = crate::layout::shared::live_layout_from_state(&ctx.state, layout_canvas(ctx));
    let workspace = workspace_reports(ctx, &layout, Some(index + 1)).pop();
    (
        ControlResponse::ok(crate::control::PaneClosed {
            id: target,
            revision,
            committed,
            workspace,
        }),
        update,
    )
}

fn list_panes(ctx: &Context<AppRoot>, caller: Option<&crate::state::Worker>) -> ControlResponse {
    let mut panes = attachment_panes(&ctx.state, ctx.state.current(), true, caller);
    // The scratchpad's panes are this client's own, never a placed worker's to see.
    if caller.is_none() {
        panes.extend(scratch_panes(ctx));
    }
    ControlResponse::ok(crate::control::PaneListPayload(panes))
}

/// Every attached session's panes. A placed worker sees those within its placement, and never the
/// scratchpad's, which are this client's own.
fn list_attached_panes(
    ctx: &Context<AppRoot>,
    worker: Option<&crate::state::Worker>,
) -> ControlResponse {
    let current = ctx.state.current();
    let mut panes = Vec::new();
    for attachment in std::iter::once(current).chain(ctx.state.background.values()) {
        let admitted = worker.is_none_or(|worker| {
            worker.binding.admits(
                &crate::state::HostKey::of(attachment.remote_target.as_ref()),
                attachment.session_instance.as_ref(),
            )
        });
        if admitted && attachment.session_attached {
            panes.extend(attachment_panes(
                &ctx.state,
                attachment,
                std::ptr::eq(attachment, current),
                worker,
            ));
        }
    }
    if worker.is_none() {
        panes.extend(scratch_panes(ctx));
    }
    ControlResponse::ok(crate::control::PaneListPayload(panes))
}

/// `attachment`'s panes as `caller` sees them: a placed worker, or a caller on this machine.
fn attachment_panes(
    state: &crate::state::State,
    attachment: &crate::state::Attachment,
    on_screen: bool,
    caller: Option<&crate::state::Worker>,
) -> Vec<PaneInfo> {
    let mut panes = Vec::new();
    let session = session_label(attachment);
    let session_instance = attachment.session_instance.as_ref();
    // A pid names a process on the server's host. A caller elsewhere would match it against its
    // own processes, so only a caller on that host learns it: anyone here for a local session, and
    // a worker placed on the remote host for one of that host's sessions.
    let same_host = attachment.remote_host.is_none()
        || attachment
            .remote_target
            .as_ref()
            .zip(caller)
            .is_some_and(|(target, worker)| worker.binding.host.remote() == Some(target));
    for (workspace_index, workspace) in attachment.workspaces.iter().enumerate() {
        for pane in workspace.panes.iter().filter(|pane| !pane.closing) {
            if caller.is_some() && pane.linked.is_some() {
                continue;
            }
            let mut info = PaneInfo::new(pane, workspace_index + 1, &session, session_instance);
            if let Some(link) = &pane.linked {
                info.status = match state.linked_screen(link) {
                    Ok((_, _, original)) => original.terminal.status_text(),
                    Err(why) => why.to_owned(),
                };
            }
            info.on_screen = on_screen;
            if !same_host {
                info.foreground_pid = None;
            }
            panes.push(info);
        }
    }
    panes
}

fn scratch_panes(ctx: &Context<AppRoot>) -> Vec<PaneInfo> {
    let session = session_label(ctx.state.current());
    ctx.state
        .scratch
        .panes
        .iter()
        .filter(|pane| !pane.closing)
        .map(|pane| PaneInfo::new(pane, 0, &session, None))
        .collect()
}

fn list_agents(
    ctx: &Context<AppRoot>,
    listing: crate::control::AgentListing,
) -> Vec<crate::control::AgentInfo> {
    let attachment = ctx.state.current();
    let session = session_label(attachment);
    let mut agents = Vec::new();
    for (workspace_index, workspace) in attachment.workspaces.iter().enumerate() {
        for pane in workspace.panes.iter().filter(|pane| !pane.closing) {
            for runtime in listing.runtimes(pane.agent_runtimes(), &pane.terminal.published_rows) {
                agents.push(crate::control::AgentInfo {
                    session: session.clone(),
                    pane: pane.id,
                    workspace: workspace_index + 1,
                    agent: runtime.identity.id,
                    label: runtime.label,
                    handle: runtime.handle,
                    state: runtime.state,
                    reason: runtime.reason,
                    blocker: runtime.blocker,
                    task: runtime.task,
                    task_updated_at_unix_ms: runtime.task_updated_at_unix_ms,
                    completions: runtime.completions,
                    answered: runtime.answered,
                    seen: runtime.seen,
                    held: runtime.held,
                    awaiting: runtime.awaiting,
                    helper: runtime.helper,
                    follow_ups: runtime.follow_ups,
                    cwd: crate::session::protocol::occupant_cwd(
                        &pane.terminal.published_rows,
                        runtime.reference.slot.as_ref(),
                        pane.live_cwd().or_else(|| pane.identity.cwd.clone()),
                    ),
                    native_session: crate::session::protocol::occupant_native_session(
                        &pane.terminal.published_rows,
                        pane.terminal.agent_integration.as_deref(),
                        runtime.reference.slot.as_ref(),
                    ),
                    reference: runtime.reference,
                    source: runtime.source,
                });
            }
        }
    }
    agents.sort_by(|left, right| {
        left.pane
            .cmp(&right.pane)
            .then_with(|| left.reference.slot.cmp(&right.reference.slot))
    });
    agents
}

fn resolve_agent(
    ctx: &Context<AppRoot>,
    target: &crate::control::AgentTarget,
) -> std::result::Result<crate::control::AgentInfo, ControlResponse> {
    let mut agents = list_agents(ctx, crate::control::AgentListing::AllSlots);
    match target {
        crate::control::AgentTarget::Pane(pane_id) => {
            let Some(pane) = crate::pane::lifecycle::find_pane(&ctx.state, *pane_id) else {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::PaneNotFound,
                    format!("pane {pane_id} does not exist"),
                ));
            };
            let chosen = match crate::session::protocol::pane_agent(
                pane.agent_runtimes(),
                &pane.terminal.published_rows,
            ) {
                crate::session::protocol::PaneAgent::One(runtime) => runtime.reference,
                crate::session::protocol::PaneAgent::Missing => {
                    return Err(ControlResponse::error_with(
                        ControlErrorCode::AgentGone,
                        format!(
                            "pane {pane_id} has no agent; `agents wait` waits for one to appear"
                        ),
                    ));
                }
                crate::session::protocol::PaneAgent::NoneOnScreen => {
                    return Err(ControlResponse::error_with(
                        ControlErrorCode::TargetRequired,
                        crate::session::protocol::none_on_screen_message(pane_id),
                    ));
                }
            };
            agents
                .into_iter()
                .find(|agent| agent.reference == chosen)
                .ok_or_else(|| {
                    ControlResponse::error_with(
                        ControlErrorCode::AgentGone,
                        format!("pane {pane_id} has no agent in this session"),
                    )
                })
        }
        crate::control::AgentTarget::Handle(handle) => agents
            .into_iter()
            .find(|agent| agent.handle.as_deref() == Some(handle.as_str()))
            .ok_or_else(|| {
                ControlResponse::error_with(
                    ControlErrorCode::AgentGone,
                    format!("no agent called {handle} in this session"),
                )
            }),
        crate::control::AgentTarget::Ref(reference) => {
            let current_instance = ctx.state.current().session_instance.as_ref();
            if current_instance != Some(&reference.pane.session_instance) {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::StaleReference,
                    "agent reference belongs to a different session server instance",
                ));
            }
            // The exact reference, else the one the agent goes by now; see `AgentInstance`.
            let exact = agents
                .iter()
                .position(|agent| agent.reference == *reference);
            exact
                .or_else(|| {
                    agents
                        .iter()
                        .position(|agent| agent.reference.instance() == reference.instance())
                })
                .map(|index| agents.swap_remove(index))
                .ok_or_else(|| {
                    ControlResponse::error_with(
                        ControlErrorCode::AgentReplaced,
                        "agent reference no longer names the current incarnation",
                    )
                })
        }
    }
}

fn validate_agent_input_reference(
    ctx: &Context<AppRoot>,
    reference: &crate::session::protocol::AgentRef,
) -> std::result::Result<(), ControlResponse> {
    let Some(slot) = reference.slot.as_ref() else {
        return Ok(());
    };
    let rows = crate::pane::lifecycle::find_pane(&ctx.state, reference.pane.pane_id)
        .map_or(&[][..], |pane| &pane.terminal.published_rows);
    match crate::session::protocol::slot_input_refusal(rows, slot) {
        None => Ok(()),
        Some(message) => Err(ControlResponse::error_with(
            ControlErrorCode::Conflict,
            message,
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn report_agent(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
    origin_epoch: Option<u64>,
    agent: Option<String>,
    integration: String,
    state: Option<crate::session::protocol::AgentState>,
    response: Option<crate::control::AgentResponsePayload>,
    reason: Option<String>,
    native_session: Option<String>,
    unless_quiet: Option<crate::session::protocol::AgentState>,
    ended: bool,
    seq: u64,
    reply: std::sync::mpsc::Sender<ControlResponse>,
) -> Update {
    let Some(id) = target else {
        let _ = reply.send(ControlResponse::error_with(
            ControlErrorCode::TargetRequired,
            "agents report requires --target or ROZI_PANE",
        ));
        return Update::none();
    };
    let destination = match agent_report_destination(&ctx.state, id, origin_epoch) {
        Ok(destination) => destination,
        Err(response) => {
            let _ = reply.send(response);
            return Update::none();
        }
    };
    crate::ops::attached_control::forget_orphans(&mut ctx.state);
    let request_id = ctx.state.next_agent_report_request_id;
    ctx.state.next_agent_report_request_id = ctx
        .state
        .next_agent_report_request_id
        .wrapping_add(1)
        .max(1);
    ctx.state.pending_agent_report_replies.insert(
        request_id,
        crate::state::PendingAgentReportReply {
            origin_epoch: destination.origin_epoch,
            reply,
        },
    );
    destination.client.report_agent(
        request_id,
        id,
        destination.generation,
        destination.local,
        agent,
        integration,
        state,
        response,
        reason,
        native_session,
        unless_quiet,
        ended,
        seq,
    );
    Update::none()
}

/// Name the conversation a pane's agent is in, on the session server that owns the pane, without
/// reporting its state.
fn report_agent_session(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
    origin_epoch: Option<u64>,
    agent: String,
    native_session: String,
    reply: std::sync::mpsc::Sender<ControlResponse>,
) -> Update {
    let Some(id) = target else {
        let _ = reply.send(ControlResponse::error_with(
            ControlErrorCode::TargetRequired,
            "agents report requires --target or ROZI_PANE",
        ));
        return Update::none();
    };
    let destination = match agent_report_destination(&ctx.state, id, origin_epoch) {
        Ok(destination) => destination,
        Err(response) => {
            let _ = reply.send(response);
            return Update::none();
        }
    };
    let capability = crate::session::protocol::Capability::AgentSessionReports;
    if !destination.client.supports(capability) {
        let _ = reply.send(ControlResponse::error_with(
            ControlErrorCode::Unsupported,
            format!(
                "a report without --state needs this session on rozi ≥ {}",
                capability.introduced_in()
            ),
        ));
        return Update::none();
    }
    crate::ops::attached_control::forget_orphans(&mut ctx.state);
    let request_id = ctx.state.next_agent_report_request_id;
    ctx.state.next_agent_report_request_id = ctx
        .state
        .next_agent_report_request_id
        .wrapping_add(1)
        .max(1);
    ctx.state.pending_agent_report_replies.insert(
        request_id,
        crate::state::PendingAgentReportReply {
            origin_epoch: destination.origin_epoch,
            reply,
        },
    );
    destination.client.report_agent_session(
        request_id,
        id,
        destination.generation,
        destination.local,
        agent,
        native_session,
    );
    Update::none()
}

struct AgentReportDestination {
    generation: u64,
    local: bool,
    origin_epoch: Option<u64>,
    client: crate::session::client::SessionClient,
}

fn agent_report_destination(
    state: &crate::state::State,
    id: PaneId,
    origin_epoch: Option<u64>,
) -> std::result::Result<AgentReportDestination, ControlResponse> {
    let pane = match origin_epoch {
        Some(epoch) => state.attachment_for_epoch(epoch).and_then(|attachment| {
            attachment
                .workspaces
                .iter()
                .flat_map(|workspace| workspace.panes.iter())
                .find(|pane| pane.id == id)
        }),
        None => crate::pane::lifecycle::find_pane(state, id),
    }
    .filter(|pane| !pane.closing)
    .ok_or_else(|| {
        ControlResponse::error_with(
            ControlErrorCode::PaneNotFound,
            format!("pane {id} not found"),
        )
    })?;
    if pane.linked.is_some() {
        return Err(unsupported_linked_target(id));
    }
    let client = match origin_epoch {
        Some(epoch) => state
            .attachment_for_epoch(epoch)
            .and_then(|attachment| attachment.session_client.clone()),
        None => state.pty_client_for_pane(id),
    }
    .ok_or_else(|| {
        ControlResponse::error_with(
            ControlErrorCode::SessionNotConnected,
            format!("pane {id} has no session server"),
        )
    })?;
    Ok(AgentReportDestination {
        generation: pane.pty_generation,
        local: origin_epoch.is_none() && crate::pane::lifecycle::pane_is_local(state, id),
        origin_epoch: origin_epoch
            .or_else(|| (!crate::scratchpad::contains(state, id)).then_some(state.runtime_epoch)),
        client,
    })
}

/// Set a pane's reported status. A caller in a session held in the background, `origin_epoch`,
/// sets it there: the status belongs to the caller's own session, not to the one on screen.
fn set_status(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
    origin_epoch: Option<u64>,
    status: Option<String>,
    reason: Option<String>,
) -> ControlResponse {
    let Some(id) = target else {
        return ControlResponse::error_with(
            ControlErrorCode::TargetRequired,
            "no target pane and no focused pane",
        );
    };
    if let Some(epoch) = origin_epoch.filter(|epoch| *epoch != ctx.state.runtime_epoch) {
        return set_background_status(&ctx.state, epoch, id, status, reason);
    }
    let Some(pane) = crate::pane::lifecycle::find_pane(&ctx.state, id).filter(|pane| !pane.closing)
    else {
        return ControlResponse::error_with(
            ControlErrorCode::PaneNotFound,
            format!("pane {id} not found"),
        );
    };
    let generation = pane.pty_generation;
    let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
    if !crate::scratchpad::contains(&ctx.state, id)
        && let Err(response) = status_writable(ctx.state.current(), id)
    {
        return response;
    }
    let Some(client) = ctx.state.pty_client_for_pane(id) else {
        return ControlResponse::error_with(
            ControlErrorCode::SessionNotConnected,
            format!("pane {id} session is not connected"),
        );
    };
    client.set_pane_status(id, generation, local, status, reason);
    ControlResponse::empty()
}

/// [`set_status`] for a pane of a session held in the background. Its panes are all shared: only
/// the session on screen has panes of this client's own.
fn set_background_status(
    state: &crate::state::State,
    epoch: u64,
    id: PaneId,
    status: Option<String>,
    reason: Option<String>,
) -> ControlResponse {
    let Some(attachment) = state.attachment_for_epoch(epoch) else {
        return ControlResponse::error_with(
            ControlErrorCode::SessionNotAttached,
            format!("pane {id} session is not attached"),
        );
    };
    let Some(pane) = attachment
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.panes.iter())
        .find(|pane| pane.id == id && !pane.closing)
    else {
        return ControlResponse::error_with(
            ControlErrorCode::PaneNotFound,
            format!("pane {id} not found"),
        );
    };
    if pane.linked.is_some() {
        return unsupported_linked_target(id);
    }
    if let Err(response) = status_writable(attachment, id) {
        return response;
    }
    let Some(client) = attachment.session_client.as_ref() else {
        return ControlResponse::error_with(
            ControlErrorCode::SessionNotConnected,
            format!("pane {id} session is not connected"),
        );
    };
    client.set_pane_status(id, pane.pty_generation, false, status, reason);
    ControlResponse::empty()
}

/// Whether this client may set a pane's status in `attachment`'s session.
fn status_writable(
    attachment: &crate::state::Attachment,
    id: PaneId,
) -> std::result::Result<(), ControlResponse> {
    if !attachment.session_attached {
        return Err(ControlResponse::error_with(
            ControlErrorCode::SessionNotAttached,
            format!("pane {id} session is not attached"),
        ));
    }
    if attachment
        .shared
        .as_ref()
        .is_some_and(|shared| shared.read_only)
    {
        return Err(ControlResponse::error_with(
            ControlErrorCode::ReadOnly,
            "attached read-only",
        ));
    }
    Ok(())
}

fn focus_target(ctx: &mut Context<AppRoot>, target: PaneId) -> ControlResponse {
    if crate::scratchpad::contains(&ctx.state, target) {
        if !ctx.state.scratch_visible {
            return ControlResponse::error("scratchpad is hidden");
        }
        crate::ops::focus::focus_pane(&mut ctx.state, target);
        crate::ops::focus::request_pane_focus(ctx, target);
        return ControlResponse::empty();
    }
    if ctx.state.scratch_visible {
        return ControlResponse::error("scratchpad is open");
    }
    if !focus_pane_anywhere(ctx, target) {
        return ControlResponse::error_with(
            ControlErrorCode::PaneNotFound,
            format!("pane {target} not found"),
        );
    }
    ControlResponse::empty()
}

/// A resolved `send-text` / `send-keys` destination.
pub(super) struct InputTarget {
    pub(super) id: PaneId,
    pub(super) generation: u64,
    pub(super) local: bool,
    modes: TerminalKeyModes,
    /// The PTY accepts input now. When false the spawn is still in flight and bytes are queued as
    /// type-ahead instead.
    pub(super) starting: bool,
    pub(super) client: Option<crate::session::client::SessionClient>,
}

/// Resolve and validate the pane a control input request targets.
///
/// A pane whose PTY is still starting is a valid target: its bytes are queued rather than rejected,
/// which is what a person typing into a freshly split pane already gets. A pane that has exited or
/// failed is not — those keep failing loudly, because nothing will ever read the input.
fn control_input_target(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
) -> std::result::Result<InputTarget, ControlResponse> {
    if let Some(reason) = ctx.state.pane_input_block_reason() {
        return Err(ControlResponse::error(reason));
    }
    let Some(id) = target.or(ctx.state.focused_pane()) else {
        return Err(ControlResponse::error_with(
            ControlErrorCode::TargetRequired,
            "no target pane and no focused pane",
        ));
    };
    let client = ctx.state.pty_client_for_pane(id);
    let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
    let Some(pane) = find_pane_mut(&mut ctx.state, id).filter(|pane| !pane.closing) else {
        return Err(ControlResponse::error_with(
            ControlErrorCode::PaneNotFound,
            format!("pane {id} not found"),
        ));
    };
    if pane.linked.is_some() {
        return Err(unsupported_linked_target(id));
    }
    let ready = pane.terminal.accepts_input();
    if !ready && !pane.terminal.is_running() {
        return Err(ControlResponse::error_with(
            ControlErrorCode::PaneNotRunning,
            format!("pane {id} PTY is not running"),
        ));
    }
    if ready && client.is_none() {
        return Err(ControlResponse::error_with(
            ControlErrorCode::SessionNotConnected,
            format!("pane {id} session is not connected"),
        ));
    }
    Ok(InputTarget {
        id,
        generation: pane.pty_generation,
        local,
        modes: pane.terminal.snapshot().key_modes,
        starting: !ready,
        client,
    })
}

/// Write control input to the PTY, or append it to the pane's type-ahead queue while the spawn is
/// still in flight (see [`crate::state::State::pending_control_input`]).
///
/// A `mark` asks the server to answer it in the same step as writing the bytes (see
/// [`crate::session::protocol::ClientMessage::MarkedInput`]). Queued input carries no mark; its
/// waits are marked when the queue is written.
fn deliver_control_input(
    ctx: &mut Context<AppRoot>,
    target: &InputTarget,
    bytes: Vec<u8>,
    mark: Option<u64>,
) {
    if target.starting {
        ctx.state
            .pending_control_input
            .entry((target.local, target.id, target.generation))
            .or_default()
            .extend(bytes);
        return;
    }
    if let Some(client) = target.client.as_ref() {
        match mark {
            Some(token) => {
                client.send_marked_input(target.id, target.generation, target.local, bytes, token);
            }
            None => client.send_input(target.id, target.generation, target.local, bytes),
        }
    }
}

fn send_text(ctx: &mut Context<AppRoot>, target: Option<PaneId>, text: String) -> ControlResponse {
    let target = match control_input_target(ctx, target) {
        Ok(target) => target,
        Err(response) => return response,
    };
    deliver_control_input(ctx, &target, text.into_bytes(), None);
    ControlResponse::empty()
}

fn send_keys(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
    keys: Vec<String>,
    literal: bool,
) -> ControlResponse {
    match send_keys_to(ctx, target, &keys, literal, None) {
        Ok(_) => ControlResponse::empty(),
        Err(response) => response,
    }
}

fn send_keys_to(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
    keys: &[String],
    literal: bool,
    mark: Option<u64>,
) -> std::result::Result<InputTarget, ControlResponse> {
    let target = control_input_target(ctx, target)?;
    let bytes = encode_control_keys(keys, literal, target.modes)?;
    deliver_control_input(ctx, &target, bytes, mark);
    Ok(target)
}

fn encode_control_keys(
    keys: &[String],
    literal: bool,
    modes: TerminalKeyModes,
) -> std::result::Result<Vec<u8>, ControlResponse> {
    // Encode every argument before writing any so invalid input never reaches the PTY, and so a
    // queued batch is all-or-nothing rather than half-written when a later key is unrepresentable.
    let mut bytes = Vec::new();
    for key in keys {
        match parse_send_keys_arg(key, literal).map_err(ControlResponse::error)? {
            SendKeysItem::Text(text) => bytes.extend(text.into_bytes()),
            SendKeysItem::Key(event) => {
                let Some(encoded) = key_event_to_bytes(event, modes) else {
                    return Err(ControlResponse::error(
                        "key is not representable for session forwarding yet",
                    ));
                };
                bytes.extend(encoded);
            }
        }
    }

    Ok(bytes)
}

pub(super) struct MarkedMouseSend {
    pub(super) id: PaneId,
    pub(super) local: bool,
    pub(super) generation: u64,
    pub(super) request_id: u64,
    pub(super) origin_epoch: Option<u64>,
}

struct MouseTarget {
    id: PaneId,
    generation: u64,
    local: bool,
    origin_epoch: Option<u64>,
    client: crate::session::client::SessionClient,
}

fn control_mouse_target(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
) -> std::result::Result<MouseTarget, ControlResponse> {
    let target = control_input_target(ctx, target)?;
    if target.starting {
        return Err(ControlResponse::error_with(
            ControlErrorCode::PaneNotRunning,
            format!("pane {} is still starting", target.id),
        ));
    }
    let Some(client) = target.client else {
        return Err(ControlResponse::error_with(
            ControlErrorCode::SessionNotConnected,
            format!("pane {} session is not connected", target.id),
        ));
    };
    let capability = crate::session::protocol::Capability::SendMouse;
    if !client.supports(capability) {
        return Err(ControlResponse::error_with(
            ControlErrorCode::Unsupported,
            format!(
                "send-mouse needs rozi >= {} (missing {capability})",
                capability.introduced_in()
            ),
        ));
    }
    let origin_epoch =
        (!crate::scratchpad::contains(&ctx.state, target.id)).then_some(ctx.state.runtime_epoch);
    Ok(MouseTarget {
        id: target.id,
        generation: target.generation,
        local: target.local,
        origin_epoch,
        client,
    })
}

fn allocate_send_mouse_request_id(state: &mut crate::state::State) -> u64 {
    let request_id = state.next_send_mouse_request_id;
    state.next_send_mouse_request_id = state.next_send_mouse_request_id.wrapping_add(1).max(1);
    request_id
}

fn send_mouse(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
    action: crate::control::MouseAction,
    reply: std::sync::mpsc::Sender<ControlResponse>,
) -> Update {
    crate::ops::attached_control::forget_orphans(&mut ctx.state);
    let destination = match control_mouse_target(ctx, target) {
        Ok(destination) => destination,
        Err(response) => {
            let _ = reply.send(response);
            return Update::none();
        }
    };
    let request_id = allocate_send_mouse_request_id(&mut ctx.state);
    ctx.state.pending_send_mouse_replies.insert(
        request_id,
        crate::state::PendingAgentReportReply {
            origin_epoch: destination.origin_epoch,
            reply,
        },
    );
    destination.client.send_mouse(
        request_id,
        destination.id,
        destination.generation,
        destination.local,
        action,
        false,
    );
    Update::none()
}

pub(super) fn send_mouse_marked(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
    action: crate::control::MouseAction,
) -> std::result::Result<MarkedMouseSend, ControlResponse> {
    let destination = control_mouse_target(ctx, target)?;
    let request_id = allocate_send_mouse_request_id(&mut ctx.state);
    destination.client.send_mouse(
        request_id,
        destination.id,
        destination.generation,
        destination.local,
        action,
        true,
    );
    Ok(MarkedMouseSend {
        id: destination.id,
        local: destination.local,
        generation: destination.generation,
        request_id,
        origin_epoch: destination.origin_epoch,
    })
}

/// Write a `send-text` or `send-keys` request's input as it would be without a wait, marked with
/// `mark` unless the pane is still starting, and say where it went.
pub(super) fn deliver_send(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
    command: &ControlCommand,
    mark: u64,
) -> std::result::Result<InputTarget, ControlResponse> {
    match command {
        ControlCommand::SendText { text, .. } => {
            let target = control_input_target(ctx, target)?;
            deliver_control_input(ctx, &target, text.clone().into_bytes(), Some(mark));
            Ok(target)
        }
        ControlCommand::SendKeys { keys, literal, .. } => {
            send_keys_to(ctx, target, keys, *literal, Some(mark))
        }
        _ => Err(ControlResponse::error("not a send command")),
    }
}

/// Run any keybindable action by its stable id, the same names used in `[keys]` config and the
/// command palette (see `Action::id`/`Action::from_id`).
fn run_action(
    ctx: &mut Context<AppRoot>,
    action_id: &str,
    reply: std::sync::mpsc::Sender<ControlResponse>,
) -> Update {
    let action = action_from_runtime_id(&ctx.state, action_id);
    let Some(action) = action else {
        let error = if crate::config::is_extension_scoped_id(action_id) {
            let extension = action_id
                .split_once('.')
                .map(|(id, _)| id)
                .unwrap_or_default();
            if ctx.state.config.active_extensions.contains(extension) {
                format!("extension `{extension}` does not define command `{action_id}`")
            } else {
                format!(
                    "extension command `{action_id}` is unavailable; run `rozi extensions list --verbose`"
                )
            }
        } else {
            format!("unknown action `{action_id}`")
        };
        let _ = reply.send(ControlResponse::error(error));
        return Update::full();
    };
    if crate::actions::is_layout_mutating(&ctx.state, action)
        && !ctx.state.scratch_visible
        && !ctx.state.is_controller()
    {
        let _ = reply.send(ControlResponse::error_with(
            ControlErrorCode::NotController,
            "not controller",
        ));
        return Update::full();
    }
    if crate::actions::is_blocked_by_scratchpad(&ctx.state, action) {
        let _ = reply.send(ControlResponse::error("scratchpad is open"));
        return Update::none();
    }
    // Leaving is interactive: it can raise the prompt that asks whether to keep a temporary
    // session, and there is nobody on this socket to answer it. A scripted exit takes the
    // preserving path instead, so automation can never be what closes a session.
    if action == Action::Quit {
        let update = crate::ops::exit::leave_client_unattended(ctx);
        let _ = reply.send(ControlResponse::empty());
        return update;
    }
    let update = execute_action(ctx, action);
    let _ = reply.send(ControlResponse::empty());
    update
}

fn action_from_runtime_id(state: &crate::state::State, action_id: &str) -> Option<Action> {
    Action::from_id(action_id).or_else(|| {
        state
            .config
            .commands
            .iter()
            .position(|command| command.id == action_id)
            .map(Action::RunNamedCommand)
    })
}

fn capture_pane(
    ctx: &mut Context<AppRoot>,
    target: Option<PaneId>,
    scrollback: Option<CaptureScrollback>,
    render: CaptureRender,
    scale: Option<u8>,
    image_pixels: bool,
) -> ControlResponse {
    let Some(id) = target.or(ctx.state.focused_pane()) else {
        return ControlResponse::error_with(
            ControlErrorCode::TargetRequired,
            "no target pane and no focused pane",
        );
    };
    let Some(pane) = find_pane_mut(&mut ctx.state, id) else {
        return ControlResponse::missing_pane(
            id,
            ctx.state.current().recent_pane_exits.code(id, None),
        );
    };
    capture_screen(id, pane, scrollback, render, scale, image_pixels)
}

fn capture_screen(
    id: PaneId,
    pane: &crate::state::Pane,
    scrollback: Option<CaptureScrollback>,
    render: CaptureRender,
    scale: Option<u8>,
    image_pixels: bool,
) -> ControlResponse {
    let content = match pane.terminal.with_screen_mut(|screen| {
        crate::pane::capture_screen(screen, scrollback, render, scale, image_pixels)
    }) {
        Ok(content) => content,
        Err(response) => return response,
    };
    let title = pane.terminal.title();
    PaneCapture { id, title, content }.into_response()
}

/// What a `capture-ui` request asks the frame to be encoded as: its render, checked PNG scale, and
/// checked `image_pixels`.
type UiCaptureForm = (CaptureRender, u8, bool);

/// Something waiting for the next painted frame of the whole client.
#[derive(Clone)]
enum UiCaptureWaiter {
    /// A `capture-ui` request, answered on its control connection.
    Control(UiCaptureForm, std::sync::mpsc::Sender<ControlResponse>),
    /// The Screenshot UI action, which writes a file and reports back to the UI.
    Screenshot(crate::ops::screenshot::ScreenshotJob),
}

/// `capture-ui` requests and screenshots that will be answered from the same painted frame.
#[derive(Default)]
pub(crate) struct UiCaptureBatch {
    waiters: Vec<UiCaptureWaiter>,
    /// A snapshot callback is already queued for the next paint.
    requested: bool,
    /// The frame has arrived; a request after this waits for the next one.
    served: bool,
}

/// Whether a Screenshot UI is still waiting for the frame it will save.
///
/// Read from the batch rather than kept as a flag, so it ends the moment that frame is taken: not
/// when the file is written, and not when an earlier screenshot's write finishes under a later one.
pub(crate) fn ui_screenshot_waiting(state: &crate::state::State) -> bool {
    state.pending_ui_capture.as_ref().is_some_and(|batch| {
        let batch = batch.borrow();
        !batch.served
            && batch
                .waiters
                .iter()
                .any(|waiter| matches!(waiter, UiCaptureWaiter::Screenshot(_)))
    })
}

/// Answer `capture-ui` with the next frame the client paints.
///
/// The request forces that paint, so an idle client answers too. Requests that arrive before it
/// join one batch: tui-lipan hands the frame to a single callback, which encodes each form asked
/// for once and answers every waiter from it, so four agents asking for a PNG at once cost one
/// encode rather than four.
fn capture_ui(
    ctx: &mut Context<AppRoot>,
    form: UiCaptureForm,
    reply: std::sync::mpsc::Sender<ControlResponse>,
) {
    wait_for_ui_frame(ctx, UiCaptureWaiter::Control(form, reply));
}

/// Hand the next painted frame to the Screenshot UI action, batched with any `capture-ui`
/// requests waiting for the same frame.
pub(crate) fn capture_ui_for_screenshot(
    ctx: &mut Context<AppRoot>,
    job: crate::ops::screenshot::ScreenshotJob,
) {
    wait_for_ui_frame(ctx, UiCaptureWaiter::Screenshot(job));
}

fn wait_for_ui_frame(ctx: &mut Context<AppRoot>, waiter: UiCaptureWaiter) {
    let wait_for_exit = matches!(waiter, UiCaptureWaiter::Screenshot(_))
        && !ctx.state.has_modal_overlay()
        && ctx
            .state
            .dialog_dim_snapshot
            .get()
            .is_some_and(|snapshot| snapshot.dimmed)
        && ctx.state.config.animations.enabled
        && ctx.state.config.animations.picker != crate::layout::anim::PickerAnimationStyle::Off;
    if let Some(batch) = &ctx.state.pending_ui_capture {
        let mut batch = batch.borrow_mut();
        if !(batch.served || wait_for_exit && batch.requested) {
            batch.waiters.push(waiter);
            return;
        }
    }

    let batch = std::rc::Rc::new(std::cell::RefCell::new(UiCaptureBatch {
        waiters: vec![waiter],
        requested: false,
        served: false,
    }));
    ctx.state.pending_ui_capture = Some(std::rc::Rc::clone(&batch));
    if wait_for_exit {
        // The palette is retained for its exit. Wait for that paint lifecycle before saving
        // the underlying UI. An already-requested batch keeps its own control waiters;
        // subsequent captures join this deferred batch instead.
        ctx.state
            .command_link
            .as_ref()
            .expect("screenshot requires a command link")
            .send_after(
                ctx.state
                    .config
                    .animations
                    .picker
                    .exit_transition()
                    .duration,
                crate::Msg::UiScreenshotFrameReady,
            );
        return;
    }
    request_pending_ui_frame(ctx);
}

pub(crate) fn request_pending_ui_frame(ctx: &mut Context<AppRoot>) {
    let Some(batch) = ctx.state.pending_ui_capture.clone().filter(|batch| {
        let batch = batch.borrow();
        !batch.served && !batch.requested
    }) else {
        return;
    };
    batch.borrow_mut().requested = true;
    let theme = &ctx.state.theme;
    let palette = TerminalColorPalette::from_theme(theme, theme.surface.backdrop);
    ctx.request_ui_snapshot(Callback::new(move |snapshot: tui_lipan::UiSnapshot| {
        let waiters = {
            let mut batch = batch.borrow_mut();
            batch.served = true;
            std::mem::take(&mut batch.waiters)
        };
        answer_ui_captures(snapshot.frame, palette, waiters);
    }));
}

/// Encode `frame` once per form the waiters asked for, and once per scale screenshots asked for,
/// and answer each of them.
///
/// A PNG of the whole client takes long enough to encode that it would stall the next frame, so
/// the work runs off the UI thread.
fn answer_ui_captures(
    frame: tui_lipan::CapturedFrame,
    palette: TerminalColorPalette,
    waiters: Vec<UiCaptureWaiter>,
) {
    let fallback = waiters.clone();
    let spawned = std::thread::Builder::new()
        .name("rozi-capture-ui".into())
        .spawn(move || {
            let mut encoded: Vec<(UiCaptureForm, ControlResponse)> = Vec::new();
            let mut pngs: Vec<(u8, std::result::Result<Vec<u8>, String>)> = Vec::new();
            for waiter in waiters {
                let (form, reply) = match waiter {
                    UiCaptureWaiter::Control(form, reply) => (form, reply),
                    UiCaptureWaiter::Screenshot(job) => {
                        let index = match pngs.iter().position(|(scale, _)| *scale == job.scale()) {
                            Some(index) => index,
                            None => {
                                pngs.push((job.scale(), job.encode(&frame, palette)));
                                pngs.len() - 1
                            }
                        };
                        job.save(&pngs[index].1);
                        continue;
                    }
                };
                let response = match encoded.iter().find(|(done, _)| *done == form) {
                    Some((_, response)) => response.clone(),
                    None => {
                        let response = encode_ui_capture(&frame, form, palette);
                        encoded.push((form, response.clone()));
                        response
                    }
                };
                let _ = reply.send(response);
            }
        });
    if let Err(error) = spawned {
        let message = format!("cannot start the capture encoder: {error}");
        for waiter in fallback {
            match waiter {
                UiCaptureWaiter::Control(_, reply) => {
                    let _ = reply.send(ControlResponse::error(message.clone()));
                }
                UiCaptureWaiter::Screenshot(job) => job.fail(message.clone()),
            }
        }
    }
}

fn encode_ui_capture(
    frame: &tui_lipan::CapturedFrame,
    (render, scale, image_pixels): UiCaptureForm,
    palette: TerminalColorPalette,
) -> ControlResponse {
    match crate::pane::capture_ui_frame(frame, render, scale, image_pixels, palette) {
        Ok(content) => UiCapture {
            width: frame.width,
            height: frame.height,
            content,
        }
        .into_response(),
        Err(response) => response,
    }
}

/// Raise a toast on behalf of a script.
///
/// Empty messages are rejected rather than shown: a blank toast is a bug in the caller, and it
/// would still occupy the slot a real message needs.
fn notify_command(
    ctx: &mut Context<AppRoot>,
    message: String,
    title: Option<String>,
    level: crate::control::NotifyLevel,
) -> ControlResponse {
    let message = message.trim().to_string();
    if message.is_empty() {
        return ControlResponse::error("notify requires a message");
    }
    match level {
        // `title` is meaningful only here: a titled toast is drawn in the error style, so an
        // `info` carrying one would read as a failure. Info stays the single-line form.
        crate::control::NotifyLevel::Error => {
            crate::pane::pty_events::notify_error(
                ctx,
                title.unwrap_or_else(|| "Error".to_string()),
                crate::pane::pty_events::ToastBody::verbatim(message),
            );
        }
        crate::control::NotifyLevel::Info => {
            crate::pane::pty_events::notify_info(
                ctx,
                crate::pane::pty_events::ToastBody::verbatim(message),
            );
        }
    }
    ControlResponse::empty()
}

fn switch_workspace_command(ctx: &mut Context<AppRoot>, index: usize) -> ControlResponse {
    if ctx.state.scratch_visible {
        return ControlResponse::error("scratchpad is open");
    }
    let Some(response) = validate_workspace_index(index) else {
        // A workspace another desktop window shows is brought forward there, as its key does.
        let slot = index - 1;
        let what = crate::ops::window_registry::Reveal::Workspace(slot);
        if crate::ops::window_registry::reveal_elsewhere(ctx, slot, what) {
            return ControlResponse::empty();
        }
        switch_workspace(&mut ctx.state, slot);
        if ctx.state.current().active_workspace != slot {
            return another_windows_workspace(index);
        }
        request_current_pane_focus(ctx);
        return ControlResponse::empty();
    };
    response
}

fn another_windows_workspace(index: usize) -> ControlResponse {
    ControlResponse::error(format!("workspace {index} is in another window"))
}

fn move_to_workspace_command(ctx: &mut Context<AppRoot>, index: usize) -> ControlResponse {
    if ctx.state.scratch_visible {
        return ControlResponse::error("scratchpad is open");
    }
    if !ctx.state.is_controller() {
        return ControlResponse::error_with(ControlErrorCode::NotController, "not controller");
    }
    let Some(response) = validate_workspace_index(index) else {
        if !ctx.state.take_workspace(index - 1) {
            return another_windows_workspace(index);
        }
        move_focused_to_workspace(&mut ctx.state, index - 1);
        request_current_pane_focus(ctx);
        return ControlResponse::empty();
    };
    response
}

/// `Some(error response)` when `index` (1-based) is out of the `1..=WORKSPACE_COUNT` range,
/// `None` when it is valid.
fn validate_workspace_index(index: usize) -> Option<ControlResponse> {
    crate::pane::spawn_policy::workspace_index(index)
        .err()
        .map(ControlResponse::error)
}

struct PreparedNewPane {
    workspace: Option<usize>,
    launch: Option<crate::pane::launch::PaneLaunch>,
    scratch_source: bool,
}

fn prepare_new_pane(
    state: &crate::state::State,
    source: Option<PaneId>,
    command: Option<String>,
    argv: Option<Vec<String>>,
    workspace: Option<usize>,
    size: Option<crate::control::PaneSize>,
) -> std::result::Result<PreparedNewPane, ControlResponse> {
    if let Some(size) = size {
        size.validate().map_err(ControlResponse::error)?;
    }
    let workspace = match workspace {
        Some(index) => Some(
            crate::pane::spawn_policy::workspace_index(index).map_err(ControlResponse::error)?,
        ),
        None => None,
    };
    let launch = crate::pane::spawn_policy::requested_launch(command, argv)
        .map_err(ControlResponse::error)?;
    let scratch_source = source.is_some_and(|id| crate::scratchpad::contains(state, id));
    if !scratch_source && !state.is_controller() {
        return Err(ControlResponse::error_with(
            ControlErrorCode::NotController,
            "not controller",
        ));
    }
    Ok(PreparedNewPane {
        workspace,
        launch,
        scratch_source,
    })
}

/// One `new-pane` request's fields, past the checks that need no session.
struct NewPaneRequest {
    command: Option<String>,
    argv: Option<Vec<String>>,
    cwd: Option<String>,
    title: Option<String>,
    keep_open: bool,
    focus: bool,
    workspace: Option<usize>,
    size: Option<crate::control::PaneSize>,
    placement: crate::control::SplitPlacement,
    /// Relayed by the session server, so it opens in the session and never in this UI's
    /// scratchpad, whose panes run on this machine.
    relayed: bool,
}

fn new_pane(
    ctx: &mut Context<AppRoot>,
    source: Option<PaneId>,
    request: NewPaneRequest,
    reply: std::sync::mpsc::Sender<ControlResponse>,
) -> Update {
    let NewPaneRequest {
        command,
        argv,
        cwd,
        title,
        keep_open,
        focus,
        workspace,
        size,
        placement: split,
        relayed,
    } = request;
    // Without a session, the pane is deferred until one is attached, and that attach starts a new
    // session with nothing in it: there is no pane left to split or to share a split with.
    if (split.target.is_some() || split.split_ratio.is_some() || split.direction.is_some())
        && ctx.state.needs_session_for_pty()
    {
        let _ = reply.send(ControlResponse::error_with(
            ControlErrorCode::Unsupported,
            "no session is attached, so the pane would open alone in a new one; --target, --split-ratio, and --direction need a pane to split",
        ));
        return Update::full();
    }
    // A named pane decides where the new one goes, in its own workspace; the caller's pane decides
    // only when nothing is named.
    let target_workspace = match split.target.map(|target| locate_layout_pane(ctx, target)) {
        Some(Ok((index, _))) => Some(index),
        Some(Err(response)) => {
            let _ = reply.send(response);
            return Update::full();
        }
        None => None,
    };
    let source = split.target.or(source);
    if relayed && source.is_some_and(|id| crate::scratchpad::contains(&ctx.state, id)) {
        let _ = reply.send(ControlResponse::error_with(
            ControlErrorCode::OutOfScope,
            "a scratch pane belongs to the controlling client, so a relayed split cannot open there",
        ));
        return Update::full();
    }
    let PreparedNewPane {
        workspace,
        launch,
        scratch_source,
    } = match prepare_new_pane(&ctx.state, source, command, argv, workspace, size) {
        Ok(prepared) => prepared,
        Err(response) => {
            let _ = reply.send(response);
            return Update::full();
        }
    };
    let workspace = workspace.or(target_workspace);
    let into_scratch =
        !relayed && (scratch_source || (ctx.state.scratch_visible && source.is_none()));
    if !into_scratch
        && let Err(response) = refuse_behind_scratch(&ctx.state, source, &launch, focus, workspace)
    {
        let _ = reply.send(response);
        return Update::full();
    }
    // Settling a drag can change which pane an untargeted split would divide.
    if !into_scratch && (split.split_ratio.is_some() || split.direction.is_some()) {
        crate::ops::resize_move::finish_shared_pointer_gesture(ctx);
    }
    if let Err(response) =
        check_spawn_split(ctx, split, into_scratch, source, &launch, focus, workspace)
    {
        let _ = reply.send(response);
        return Update::full();
    }
    if let Some(update) = crate::ops::session::ensure_session_for_pty(
        ctx,
        crate::state::PendingSessionAction::NewPane {
            source,
            launch: launch.clone(),
            cwd: cwd.clone(),
            title: title.clone(),
            keep_open,
            focus,
            workspace,
            size,
        },
    ) {
        ctx.state.pending_control_reply = Some(reply);
        return update;
    }
    if into_scratch {
        let mut identity = PaneIdentity {
            launch,
            cwd,
            keep_open,
            ..PaneIdentity::default()
        };
        if let Some(title) = title {
            identity.set_custom_title(title);
        }
        let previous = source.or(ctx.state.scratch.focused_pane);
        let (id, update) = crate::pane::lifecycle::spawn_pane_in_scratch(ctx, previous, identity);
        if !focus && let Some(previous) = previous {
            crate::ops::focus::focus_pane(&mut ctx.state, previous);
        }
        hold_spawn_reply(ctx, id, reply);
        return update;
    }
    let source_workspace = match workspace_for_source(&ctx.state, source) {
        Ok(index) => index,
        Err(message) => {
            let _ = reply.send(ControlResponse::error(message));
            return Update::full();
        }
    };
    let (id, update) = spawn_new_pane(
        ctx,
        source_workspace,
        source,
        launch,
        cwd,
        title,
        keep_open,
        focus,
        workspace,
        size,
        split,
    );
    hold_spawn_reply(ctx, id, reply);
    update
}

/// Refuse `--split-ratio` and `--direction` where the new pane would have no split to size or tile
/// to divide. Resolve where the pane lands and whether a rule floats it the same way spawn does.
fn check_spawn_split(
    ctx: &Context<AppRoot>,
    split: crate::control::SplitPlacement,
    into_scratch: bool,
    source: Option<PaneId>,
    launch: &Option<crate::pane::launch::PaneLaunch>,
    focus: bool,
    workspace: Option<usize>,
) -> std::result::Result<(), ControlResponse> {
    if split.split_ratio.is_none() && split.direction.is_none() {
        return Ok(());
    }
    if into_scratch {
        return Err(ControlResponse::error_with(
            ControlErrorCode::Unsupported,
            "a scratch pane is client-local and has no shared layout to size",
        ));
    }
    let source_workspace =
        workspace_for_source(&ctx.state, source).map_err(ControlResponse::error)?;
    let rule_command = launch
        .as_ref()
        .map(crate::pane::launch::PaneLaunch::display);
    let (index, divided, placement) = crate::pane::lifecycle::interactive_spawn_target(
        &ctx.state,
        source_workspace,
        source,
        rule_command.as_deref(),
        Some(focus),
        workspace,
    );
    let landing = &ctx.state.current().workspaces[index];
    let shares_split = landing
        .panes
        .iter()
        .any(|pane| !pane.floating && !pane.closing);
    split.check_ratio(placement.float.is_some(), landing.layout_kind, shares_split)?;
    let splits_tile = divided.is_some_and(|id| {
        landing
            .panes
            .iter()
            .any(|pane| pane.id == id && !pane.floating && !pane.closing)
    });
    split.check_direction(placement.float.is_some(), landing.layout_kind, splits_tile)
}

/// How long a held `new-pane` reply waits for the PTY before answering `pty_ready:false` anyway.
/// The control connection gives up at 10s (see [`crate::control::handle_connection`]), so this has
/// to leave room for the reply to travel back; a remote spawn over a slow SSH link is the case that
/// actually uses the budget.
const SPAWN_READY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// Park a `new-pane` reply until the pane's PTY reports ready, so the answer describes readiness
/// rather than acceptance. Falls back to answering immediately when there is no command link to arm
/// the deadline with — without one nothing would ever release the reply.
pub(crate) fn hold_spawn_reply(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    reply: std::sync::mpsc::Sender<ControlResponse>,
) {
    let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
    let generation = crate::pane::lifecycle::find_pane_in_namespace(&ctx.state, id, local)
        .map(|pane| pane.pty_generation);
    let (Some(generation), Some(link)) = (generation, ctx.state.command_link.clone()) else {
        let _ = reply.send(ControlResponse::ok(NewPaneAccepted {
            id,
            accepted: true,
            pty_ready: false,
        }));
        return;
    };
    let epoch = ctx.state.runtime_epoch;
    ctx.state
        .pending_spawn_replies
        .insert((epoch, local, id, generation), reply);
    link.send_after(
        SPAWN_READY_DEADLINE,
        crate::Msg::SpawnReplyDeadline {
            epoch,
            pane_id: id,
            local,
            generation,
        },
    );
}

/// Answer a held `new-pane` reply. `ready` is the pane's real PTY state; `error` replaces the
/// success payload when the spawn failed outright.
pub(crate) fn resolve_spawn_reply(
    state: &mut crate::state::State,
    epoch: u64,
    pane_id: PaneId,
    local: bool,
    generation: u64,
    ready: bool,
    error: Option<&str>,
) {
    let Some(reply) = state
        .pending_spawn_replies
        .remove(&(epoch, local, pane_id, generation))
    else {
        return;
    };
    let _ = reply.send(match error {
        Some(message) => ControlResponse::error(message),
        None => ControlResponse::ok(NewPaneAccepted {
            id: pane_id,
            accepted: true,
            pty_ready: ready,
        }),
    });
}

/// Spawn a pane once a session client is available (shared by the live control path and the
/// deferred launcher replay).
///
/// The arguments are one control command's fields, kept flat to match `spawn_new_pane` below and
/// the `PendingSessionAction::NewPane` variant they arrive in.
#[allow(clippy::too_many_arguments)]
pub(crate) fn new_pane_after_session(
    ctx: &mut Context<AppRoot>,
    source: Option<PaneId>,
    launch: Option<crate::pane::launch::PaneLaunch>,
    cwd: Option<String>,
    title: Option<String>,
    keep_open: bool,
    focus: bool,
    workspace: Option<usize>,
    size: Option<crate::control::PaneSize>,
) -> (PaneId, Update) {
    if !ctx.state.is_controller() {
        return (0, Update::full());
    }
    let Ok(source_workspace) = workspace_for_source(&ctx.state, source) else {
        return (0, Update::full());
    };
    spawn_new_pane(
        ctx,
        source_workspace,
        source,
        launch,
        cwd,
        title,
        keep_open,
        focus,
        workspace,
        size,
        crate::control::SplitPlacement::default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_new_pane(
    ctx: &mut Context<AppRoot>,
    source_workspace: usize,
    source: Option<PaneId>,
    launch: Option<crate::pane::launch::PaneLaunch>,
    cwd: Option<String>,
    title: Option<String>,
    keep_open: bool,
    focus: bool,
    workspace: Option<usize>,
    size: Option<crate::control::PaneSize>,
    split: crate::control::SplitPlacement,
) -> (PaneId, Update) {
    let mut identity = PaneIdentity {
        launch,
        cwd,
        keep_open,
        ..PaneIdentity::default()
    };
    if let Some(title) = title {
        identity.set_custom_title(title);
    }
    spawn_interactive_pane_with_focus(
        ctx,
        source_workspace,
        source,
        identity,
        Some(focus),
        workspace,
        size,
        split,
    )
}

/// While the scratchpad shows, nothing opens in the layout hidden behind it, and nothing takes the
/// focus from it. The destination is resolved as the spawn resolves it, so a pane a rule, a target,
/// or `--workspace` sends to another workspace opens there.
fn refuse_behind_scratch(
    state: &crate::state::State,
    source: Option<PaneId>,
    launch: &Option<crate::pane::launch::PaneLaunch>,
    focus: bool,
    workspace: Option<usize>,
) -> std::result::Result<(), ControlResponse> {
    if !state.scratch_visible {
        return Ok(());
    }
    let source_workspace = workspace_for_source(state, source).map_err(ControlResponse::error)?;
    let command = launch
        .as_ref()
        .map(crate::pane::launch::PaneLaunch::display);
    let (destination, _, placement) = crate::pane::lifecycle::interactive_spawn_target(
        state,
        source_workspace,
        source,
        command.as_deref(),
        Some(focus),
        workspace,
    );
    if destination == state.current().active_workspace {
        return Err(ControlResponse::error(match source {
            Some(source) => format!("pane {source} is hidden behind the scratchpad"),
            None => format!(
                "workspace {} is hidden behind the scratchpad",
                destination + 1
            ),
        }));
    }
    if placement.focus {
        return Err(ControlResponse::error(format!(
            "scratchpad is open; split without --focus to open the pane in workspace {}",
            destination + 1
        )));
    }
    Ok(())
}

fn workspace_for_source(
    state: &crate::state::State,
    source: Option<PaneId>,
) -> std::result::Result<usize, String> {
    match source {
        Some(id) => state
            .current()
            .workspaces
            .iter()
            .position(|ws| ws.panes.iter().any(|p| p.id == id && !p.closing))
            .ok_or_else(|| format!("source pane {id} not found")),
        None => Ok(state.current().active_workspace),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::SplitDirection;
    use crate::control::{ControlCommand, ControlEnvelope, ControlRequest};
    use crate::layout::model::SplitAxis;
    use crate::layout::tiling::DwindleTree;
    use crate::session::client::{ClientOutbound, SessionClient};
    use crate::session::protocol::ClientMessage;
    use crate::state::{Pane, State};
    use std::sync::mpsc;
    use tui_lipan::FloatRect;
    use tui_lipan::TestBackend;

    fn capture_ui_request(render: CaptureRender) -> (crate::Msg, mpsc::Receiver<ControlResponse>) {
        capture_ui_request_at(render, None)
    }

    fn capture_ui_request_at(
        render: CaptureRender,
        scale: Option<u8>,
    ) -> (crate::Msg, mpsc::Receiver<ControlResponse>) {
        capture_ui_request_with(render, scale, false)
    }

    fn capture_ui_request_with(
        render: CaptureRender,
        scale: Option<u8>,
        image_pixels: bool,
    ) -> (crate::Msg, mpsc::Receiver<ControlResponse>) {
        let (reply, response) = mpsc::channel();
        let message = crate::Msg::ControlRequest(ControlEnvelope {
            request: ControlRequest {
                command: ControlCommand::CaptureUi {
                    render,
                    scale,
                    image_pixels,
                },
                source_pane: None,
                source_session: None,
                extension: None,
                caller_context: None,
                credential: None,
            },
            reply,
            worker: None,
            caller: None,
        });
        (message, response)
    }

    fn capture_ui_reply(
        response: &mpsc::Receiver<ControlResponse>,
        render: CaptureRender,
    ) -> UiCapture {
        let response = response
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap_or_else(|error| panic!("capture-ui {render:?} should be answered: {error}"));
        assert!(response.ok, "capture-ui failed: {:?}", response.error);
        serde_json::from_value(response.data.expect("capture-ui carries data")).unwrap()
    }

    #[test]
    fn capture_ui_answers_every_request_from_the_next_painted_frame() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            backend.render();
            let drawn = backend.capture_frame();

            // Both arrive before the next paint, and nothing else asks for one.
            let (text_request, text_reply) = capture_ui_request(CaptureRender::Text);
            let (png_request, png_reply) = capture_ui_request(CaptureRender::Png);
            backend.enqueue(text_request);
            backend.enqueue(png_request);
            backend.pump().unwrap();

            let text = capture_ui_reply(&text_reply, CaptureRender::Text);
            assert_eq!((text.width, text.height), (drawn.width, drawn.height));
            assert_eq!(
                text.content,
                crate::control::CaptureContent::Text {
                    text: drawn.plain_text()
                }
            );

            let png = capture_ui_reply(&png_reply, CaptureRender::Png);
            let crate::control::CaptureContent::Png { png_base64 } = png.content else {
                panic!("expected a png capture, got {:?}", png.content);
            };
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(png_base64)
                .unwrap();
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        });
    }

    #[test]
    fn capture_ui_encodes_each_scale_in_a_batch_and_refuses_a_bad_one_at_once() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            backend.render();

            // Refused before any paint, so nothing is left waiting.
            let (request, reply) = capture_ui_request_at(CaptureRender::Text, Some(2));
            backend.update_level(request).unwrap();
            let refused = reply.try_recv().expect("answered at once");
            assert_eq!(refused.code, Some(ControlErrorCode::InvalidArgument));
            assert!(backend.state().pending_ui_capture.is_none());

            let (one, one_reply) = capture_ui_request_at(CaptureRender::Png, None);
            let (two, two_reply) = capture_ui_request_at(CaptureRender::Png, Some(2));
            backend.update_level(one).unwrap();
            backend.update_level(two).unwrap();
            backend.pump().unwrap();

            let size = |capture: UiCapture| {
                let crate::control::CaptureContent::Png { png_base64 } = capture.content else {
                    panic!("expected a png");
                };
                use base64::Engine as _;
                let png = base64::engine::general_purpose::STANDARD
                    .decode(png_base64)
                    .unwrap();
                let field = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
                (field(16), field(20))
            };
            let (w1, h1) = size(capture_ui_reply(&one_reply, CaptureRender::Png));
            let (w2, h2) = size(capture_ui_reply(&two_reply, CaptureRender::Png));
            assert_eq!((w2, h2), (w1 * 2, h1 * 2), "each scale gets its own encode");
        });
    }

    #[test]
    fn capture_ui_answers_spans_of_the_painted_frame_and_refuses_pixels_elsewhere() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            backend.render();
            let drawn = backend.capture_frame();

            let (request, reply) = capture_ui_request_with(CaptureRender::Png, None, true);
            backend.update_level(request).unwrap();
            let refused = reply.try_recv().expect("answered at once");
            assert_eq!(refused.code, Some(ControlErrorCode::InvalidArgument));
            assert!(backend.state().pending_ui_capture.is_none());

            let (spans, spans_reply) = capture_ui_request(CaptureRender::Spans);
            let (pixels, pixels_reply) = capture_ui_request_with(CaptureRender::Spans, None, true);
            backend.update_level(spans).unwrap();
            backend.update_level(pixels).unwrap();
            backend.pump().unwrap();

            let capture = capture_ui_reply(&spans_reply, CaptureRender::Spans);
            let crate::control::CaptureContent::Spans { frame } = capture.content else {
                panic!("expected spans, got {:?}", capture.content);
            };
            assert_eq!((frame.width, frame.height), (drawn.width, drawn.height));
            let text: Vec<String> = frame
                .rows
                .iter()
                .map(|row| {
                    let covered: u16 = row.iter().map(|run| run.width).sum();
                    let text: String = row.iter().map(|run| run.text.as_str()).collect();
                    text + &" ".repeat(usize::from(frame.width - covered))
                })
                .collect();
            assert_eq!(
                text,
                drawn.to_fixed_grid_lines(),
                "the runs read as the painted frame"
            );
            assert!(
                frame.rows.iter().flatten().any(|run| run.fg.is_some()),
                "the UI's resolved colors are kept"
            );
            // No image is drawn, so asking for pixels answers with the same frame.
            let with_pixels = capture_ui_reply(&pixels_reply, CaptureRender::Spans);
            let crate::control::CaptureContent::Spans { frame: again } = with_pixels.content else {
                panic!("expected spans");
            };
            assert_eq!(again, frame);
        });
    }

    #[test]
    fn capture_ui_requests_before_one_paint_share_its_encodes() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            backend.render();

            // Handled without a paint in between, as requests arriving together would be.
            let mut replies = Vec::new();
            for render in [CaptureRender::Png, CaptureRender::Png, CaptureRender::Text] {
                let (request, reply) = capture_ui_request(render);
                backend.update_level(request).unwrap();
                replies.push(reply);
            }
            let batch = backend.state().pending_ui_capture.clone().expect("a batch");
            assert_eq!(
                batch.borrow().waiters.len(),
                3,
                "one batch, and so one snapshot callback, for all three"
            );

            backend.pump().unwrap();
            let captures = [
                capture_ui_reply(&replies[0], CaptureRender::Png),
                capture_ui_reply(&replies[1], CaptureRender::Png),
                capture_ui_reply(&replies[2], CaptureRender::Text),
            ];
            assert_eq!(
                captures[0], captures[1],
                "both PNG waiters get the one encode"
            );
            assert!(matches!(
                captures[2].content,
                crate::control::CaptureContent::Text { .. }
            ));
            assert!(batch.borrow().served && batch.borrow().waiters.is_empty());

            // A request after the paint waits for a frame of its own.
            let (request, reply) = capture_ui_request(CaptureRender::Text);
            backend.dispatch(request).unwrap();
            capture_ui_reply(&reply, CaptureRender::Text);
            let next = backend.state().pending_ui_capture.clone().expect("a batch");
            assert!(!std::rc::Rc::ptr_eq(&batch, &next));
        });
    }

    #[test]
    fn stale_extension_generation_is_rejected_at_execution_time() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            let (reply, response) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::Notify {
                            message: "stale".to_string(),
                            title: None,
                            level: crate::control::NotifyLevel::Info,
                        },
                        source_pane: None,
                        source_session: None,
                        extension: Some(crate::control::ExtensionProvenance {
                            id: "tools".to_string(),
                            generation: "retired".to_string(),
                        }),
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .unwrap();

            let response = response.recv().unwrap();
            assert!(!response.ok);
            assert_eq!(
                response.error.as_deref(),
                Some("extension generation is not active")
            );
        });
    }

    #[test]
    fn unavailable_extension_commands_get_extension_specific_guidance() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            let (reply, response) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::RunAction {
                            action: "git-tools.branches".to_string(),
                        },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .unwrap();

            let response = response.recv().unwrap();
            assert_eq!(
                response.error.as_deref(),
                Some(
                    "extension command `git-tools.branches` is unavailable; run `rozi extensions list --verbose`"
                )
            );
        });
    }

    fn rect() -> FloatRect {
        FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        }
    }

    #[test]
    fn workspace_for_source_errors_on_invalid_explicit_source() {
        let state = State::new(crate::config::Config::default(), Theme::default());
        assert_eq!(
            workspace_for_source(&state, Some(999)),
            Err("source pane 999 not found".to_string())
        );
    }

    #[test]
    fn workspace_for_source_falls_back_only_without_source() {
        let mut state = State::new(crate::config::Config::default(), Theme::default());
        state.current_mut().active_workspace = 2;
        state.current_mut().workspaces[1]
            .panes
            .push(Pane::new(7, 100, rect()));
        assert_eq!(workspace_for_source(&state, None), Ok(2));
        assert_eq!(workspace_for_source(&state, Some(7)), Ok(1));
    }

    #[test]
    fn validate_workspace_index_rejects_out_of_range() {
        assert!(validate_workspace_index(0).is_some());
        assert!(validate_workspace_index(1).is_none());
        assert!(validate_workspace_index(crate::layout::model::WORKSPACE_COUNT).is_none());
        assert!(validate_workspace_index(crate::layout::model::WORKSPACE_COUNT + 1).is_some());
    }

    #[test]
    fn runtime_action_ids_include_named_commands() {
        let mut config = crate::config::Config::default();
        config.commands.push(crate::config::NamedCommand {
            default_key: None,
            id: "branches".to_string(),
            label: None,
            action: crate::config::UserCommandAction::Send("git branch\n".to_string()),
            category: "Custom".to_string(),
            env: Vec::new(),
            hidden: false,
        });
        let state = State::new(config, Theme::default());
        assert_eq!(
            action_from_runtime_id(&state, "branches"),
            Some(Action::RunNamedCommand(0))
        );
        assert_eq!(action_from_runtime_id(&state, "not-there"), None);
    }

    /// A pane of a session held in the background sets its own status there, even while another
    /// session on screen has a pane with the same id, and an off-screen caller never falls back on
    /// the focused pane, which is the session on screen's. An explicit `--target` still names a
    /// pane of the session on screen.
    #[test]
    fn a_pane_of_a_parked_session_sets_its_own_status() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            let (current_client, current_outbound) = SessionClient::test_channel();
            let (parked_client, parked_outbound) = SessionClient::test_channel();
            let parked_instance = crate::session::protocol::SessionInstanceId::for_test("parked");
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_client = Some(current_client);
                state.current_mut().session_instance = Some(
                    crate::session::protocol::SessionInstanceId::for_test("current"),
                );
                state.current_mut().workspaces[0].panes[0].pty_generation = 9;
                let mut parked = crate::state::Attachment::new();
                parked.epoch = state.runtime_epoch + 1;
                parked.session_attached = true;
                parked.session_client = Some(parked_client);
                parked.session_instance = Some(parked_instance.clone());
                let mut pane = crate::state::Pane::new(1, 100, FloatRect::default());
                pane.pty_generation = 5;
                parked.workspaces[0].panes.push(pane);
                state.background.insert(parked.epoch, parked);
            }
            let mut send_status = |target, source_pane| {
                let (reply, response) = mpsc::channel();
                backend
                    .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                        request: ControlRequest {
                            command: ControlCommand::SetStatus {
                                target,
                                status: Some("working".into()),
                                reason: None,
                            },
                            source_pane,
                            source_session: Some(parked_instance.clone()),
                            extension: None,
                            caller_context: None,
                            credential: None,
                        },
                        reply,
                        worker: None,
                        caller: None,
                    }))
                    .expect("dispatch parked status request");
                response.recv().unwrap()
            };

            let status_sent = |outbound: &mpsc::Receiver<ClientOutbound>, generation| {
                outbound.try_iter().any(|message| {
                    matches!(
                        message,
                        ClientOutbound::Control(ClientMessage::SetPaneStatus {
                            pane_id: 1,
                            local: false,
                            generation: sent,
                            status: Some(status),
                            reason: None,
                        }) if status == "working" && sent == generation
                    )
                })
            };

            // A bare status is the calling pane's own, in its own session.
            assert!(send_status(None, Some(1)).ok);
            assert!(status_sent(&parked_outbound, 5));
            assert!(
                !status_sent(&current_outbound, 9),
                "the session on screen's pane 1 is another pane"
            );
            let response = send_status(None, None);
            assert!(!response.ok, "an off-screen caller has no focused pane");
            assert!(!status_sent(&current_outbound, 9));

            // `--target` names a pane of the session on screen, wherever the caller runs.
            assert!(send_status(Some(1), Some(1)).ok);
            assert!(status_sent(&current_outbound, 9));
            assert!(!status_sent(&parked_outbound, 5));
        });
    }

    #[test]
    fn writable_follower_can_queue_status_and_read_only_client_cannot() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            let (client, outbound) = SessionClient::test_channel();
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_client = Some(client);
                state.current_mut().workspaces[0].panes[0].pty_generation = 9;
                let mut shared = crate::state::SharedSessionState::new(1);
                shared.controller = Some(2);
                state.current_mut().shared = Some(shared);
            }
            let (reply, response) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::SetStatus {
                            target: Some(1),
                            status: Some("blocked".into()),
                            reason: Some("waiting".into()),
                        },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .expect("dispatch writable status request");
            assert!(response.recv().unwrap().ok);
            assert!(outbound.try_iter().any(|message| matches!(
                    message,
                    ClientOutbound::Control(ClientMessage::SetPaneStatus {
                        pane_id: 1,
            local: false,
                        generation: 9,
                        status: Some(status),
                        reason: Some(reason),
                    }) if status == "blocked" && reason == "waiting"
                )));

            backend
                .state_mut()
                .current_mut()
                .shared
                .as_mut()
                .unwrap()
                .read_only = true;
            let (reply, response) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::SetStatus {
                            target: Some(1),
                            status: None,
                            reason: None,
                        },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .expect("dispatch read-only status request");
            let response = response.recv().unwrap();
            assert!(!response.ok);
            assert_eq!(response.error.as_deref(), Some("attached read-only"));
            assert!(outbound.try_recv().is_err());
        });
    }

    /// A backend whose mount has delivered the command link, which `hold_spawn_reply` needs to arm
    /// its deadline; without one it answers immediately and the held-reply behavior never runs.
    fn settled_backend() -> TestBackend<crate::AppRoot> {
        let mut backend = TestBackend::new(crate::AppRoot::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while backend.state().command_link.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the mount never delivered the command link"
            );
            backend.pump().expect("settle the mount");
            std::thread::yield_now();
        }
        backend
    }

    fn attach_test_session(
        backend: &mut TestBackend<crate::AppRoot>,
    ) -> mpsc::Receiver<ClientOutbound> {
        let (client, outbound) = SessionClient::test_channel();
        let state = backend.state_mut();
        state.current_mut().session_attached = true;
        state.current_mut().session_client = Some(client);
        let mut shared = crate::state::SharedSessionState::new(1);
        shared.controller = Some(1);
        state.current_mut().shared = Some(shared);
        outbound
    }

    fn new_pane_request(
        focus: bool,
    ) -> (
        ControlEnvelope,
        mpsc::Receiver<crate::control::ControlResponse>,
    ) {
        let (reply, response) = mpsc::channel();
        (
            ControlEnvelope {
                request: ControlRequest {
                    command: ControlCommand::NewPane {
                        command: None,
                        argv: None,
                        local_cwd: None,
                        cwd: None,
                        title: None,
                        keep_open: false,
                        focus,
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
                },
                reply,
                worker: None,
                caller: None,
            },
            response,
        )
    }

    #[test]
    fn new_pane_leaves_focus_put_and_answers_only_once_the_pty_is_ready() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            let focused_before = backend.state().current().focused_pane;

            let (envelope, response) = new_pane_request(false);
            backend
                .dispatch(crate::Msg::ControlRequest(envelope))
                .expect("dispatch new-pane");

            // Acceptance alone must not answer: the caller is told about readiness, not about
            // the request having been received.
            assert!(
                response.try_recv().is_err(),
                "reply was sent before the PTY reported ready"
            );
            assert_eq!(
                backend.state().current().focused_pane,
                focused_before,
                "an automation spawn moved focus"
            );

            let spawned = backend.state().current().workspaces[0]
                .panes
                .iter()
                .map(|pane| (pane.id, pane.pty_generation))
                .max_by_key(|(id, _)| *id)
                .expect("the pane was created");
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::SessionSpawnResult {
                    epoch,
                    pane_id: spawned.0,
                    local: false,
                    generation: spawned.1,
                    pid: Some(4242),
                    ok: true,
                    error: None,
                })
                .expect("dispatch spawn result");

            let response = response.try_recv().expect("reply released by spawn result");
            assert!(response.ok);
            let data = response.data.unwrap();
            assert_eq!(data["id"], spawned.0);
            assert_eq!(data["pty_ready"], true);
            assert_eq!(
                backend.state().current().focused_pane,
                focused_before,
                "focus moved when the spawn completed"
            );
        });
    }

    #[test]
    fn split_uses_local_directory_only_for_local_attachments() {
        crate::test_support::on_large_stack(|| {
            for remote in [false, true] {
                let mut backend = settled_backend();
                let _outbound = attach_test_session(&mut backend);
                if remote {
                    backend.state_mut().current_mut().remote_host = Some("test-host".into());
                }
                let (mut envelope, _response) = new_pane_request(false);
                let ControlCommand::NewPane { cwd, local_cwd, .. } = &mut envelope.request.command
                else {
                    unreachable!()
                };
                *cwd = Some("remote/relative".into());
                *local_cwd = Some("/local/caller".into());
                backend
                    .dispatch(crate::Msg::ControlRequest(envelope))
                    .unwrap();
                let pane = backend.state().current().workspaces[0]
                    .panes
                    .last()
                    .unwrap();
                assert_eq!(
                    pane.identity.cwd.as_deref(),
                    Some(if remote {
                        "remote/relative"
                    } else {
                        "/local/caller"
                    })
                );
            }
        });
    }

    #[test]
    fn new_pane_with_a_size_spawns_the_pty_and_the_parser_at_that_size() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            let outbound = attach_test_session(&mut backend);
            let (mut envelope, _response) = new_pane_request(false);
            let ControlCommand::NewPane {
                workspace, size, ..
            } = &mut envelope.request.command
            else {
                unreachable!("new_pane_request builds a NewPane");
            };
            // Off screen, so no tile ever reports a size that would replace this one.
            *workspace = Some(9);
            *size = Some(crate::control::PaneSize {
                cols: 100,
                rows: 220,
            });
            backend
                .dispatch(crate::Msg::ControlRequest(envelope))
                .expect("dispatch new-pane --size");

            let spawned = outbound
                .try_iter()
                .find_map(|message| match message {
                    ClientOutbound::Control(ClientMessage::SpawnPane { cols, rows, .. }) => {
                        Some((cols, rows))
                    }
                    _ => None,
                })
                .expect("the pane was spawned on the server");
            assert_eq!(spawned, (100, 220));
            let pane = backend.state().current().workspaces[8]
                .panes
                .last()
                .expect("the pane landed in workspace 9");
            assert_eq!((pane.terminal.cols, pane.terminal.rows), (100, 220));
        });
    }

    fn dispatch_new_pane(
        backend: &mut TestBackend<crate::AppRoot>,
        edit: impl FnOnce(&mut ControlCommand),
    ) -> mpsc::Receiver<crate::control::ControlResponse> {
        let (mut envelope, response) = new_pane_request(false);
        edit(&mut envelope.request.command);
        backend
            .dispatch(crate::Msg::ControlRequest(envelope))
            .expect("dispatch new-pane");
        response
    }

    /// A change to a `new_pane_request` command, for tests that try several.
    type CommandEdit = Box<dyn Fn(&mut ControlCommand)>;

    fn placement_fields(
        command: &mut ControlCommand,
    ) -> (&mut Option<usize>, &mut Option<PaneId>, &mut Option<f64>) {
        let ControlCommand::NewPane {
            workspace,
            target,
            split_ratio,
            ..
        } = command
        else {
            unreachable!("new_pane_request builds a NewPane");
        };
        (workspace, target, split_ratio)
    }

    fn set_direction(command: &mut ControlCommand, value: crate::control::SplitDirection) {
        let ControlCommand::NewPane { direction, .. } = command else {
            unreachable!("new_pane_request builds a NewPane");
        };
        *direction = Some(value);
    }

    fn workspace_ids(backend: &TestBackend<crate::AppRoot>, index: usize) -> Vec<PaneId> {
        backend.state().current().workspaces[index]
            .panes
            .iter()
            .map(|pane| pane.id)
            .collect()
    }

    /// Whether `tree` divides exactly `first` and `second` along `axis`, in that order.
    fn has_split(tree: &DwindleTree, axis: SplitAxis, first: PaneId, second: PaneId) -> bool {
        let DwindleTree::Split {
            axis: found,
            first: left,
            second: right,
            ..
        } = tree
        else {
            return false;
        };
        (*found == axis
            && matches!(**left, DwindleTree::Leaf(id) if id == first)
            && matches!(**right, DwindleTree::Leaf(id) if id == second))
            || has_split(left, axis, first, second)
            || has_split(right, axis, first, second)
    }

    #[test]
    fn new_pane_with_a_target_splits_that_pane_at_the_requested_share() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            let active = backend.state().current().active_workspace;
            let focused = backend.state().current().focused_pane;
            let before = workspace_ids(&backend, active);
            for _ in 0..2 {
                dispatch_new_pane(&mut backend, |_| {});
            }
            let spawned: Vec<_> = workspace_ids(&backend, active)
                .into_iter()
                .filter(|id| !before.contains(id))
                .collect();
            let [first, second] = spawned[..] else {
                panic!("two new panes in the active workspace: {spawned:?}");
            };
            assert_ne!(
                Some(first),
                focused,
                "the named pane is not the focused one"
            );

            dispatch_new_pane(&mut backend, |command| {
                let (_, target, split_ratio) = placement_fields(command);
                *target = Some(first);
                *split_ratio = Some(0.3);
            });

            let workspace = &backend.state().current().workspaces[active];
            let new = workspace.panes.last().expect("the new pane").id;
            assert!(![first, second].contains(&new) && !before.contains(&new));
            let tree = crate::layout::effective_tile_tree(workspace, None).expect("a tiling");
            assert_eq!(
                crate::layout::tiling::sibling_leaves(&tree, new),
                Some(vec![first]),
                "the named pane's tile was split, not the last one's: {tree:?}"
            );
            let share = crate::layout::tiling::leaf_share(&tree, new).expect("in a split");
            assert!((share - 0.3).abs() < 1e-6, "share {share}");
            assert_eq!(
                backend.state().current().focused_pane,
                focused,
                "naming a pane moves no focus"
            );

            // Both ways, so the tile's own shape cannot be what decided.
            for (direction, axis) in [
                (SplitDirection::Right, SplitAxis::Horizontal),
                (SplitDirection::Down, SplitAxis::Vertical),
            ] {
                dispatch_new_pane(&mut backend, |command| {
                    *placement_fields(command).1 = Some(second);
                    set_direction(command, direction);
                });
                let workspace = &backend.state().current().workspaces[active];
                let new = workspace.panes.last().expect("the new pane").id;
                let tree = crate::layout::effective_tile_tree(workspace, None).expect("a tiling");
                assert!(
                    has_split(&tree, axis, second, new),
                    "{direction:?} of {second}: {tree:?}"
                );
            }
        });
    }

    #[test]
    fn new_pane_refuses_a_placement_it_cannot_honor_and_opens_nothing() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            let active = backend.state().current().active_workspace;
            dispatch_new_pane(&mut backend, |_| {});
            let only = workspace_ids(&backend, active)[0];
            backend.state_mut().current_mut().workspaces[2].layout_kind =
                crate::layout::model::LayoutKind::Grid;

            let cases: Vec<(&str, CommandEdit, ControlErrorCode)> = vec![
                (
                    "a target with a workspace",
                    Box::new(move |command| {
                        let (workspace, target, _) = placement_fields(command);
                        (*workspace, *target) = (Some(2), Some(only));
                    }),
                    ControlErrorCode::InvalidArgument,
                ),
                (
                    "a missing target",
                    Box::new(|command| *placement_fields(command).1 = Some(999)),
                    ControlErrorCode::PaneNotFound,
                ),
                (
                    "a ratio out of range",
                    Box::new(|command| *placement_fields(command).2 = Some(0.99)),
                    ControlErrorCode::InvalidArgument,
                ),
                (
                    "a ratio where the pane would be alone",
                    Box::new(|command| {
                        let (workspace, _, split_ratio) = placement_fields(command);
                        (*workspace, *split_ratio) = (Some(5), Some(0.4));
                    }),
                    ControlErrorCode::Unsupported,
                ),
                (
                    "a direction where the pane would be alone",
                    Box::new(|command| {
                        *placement_fields(command).0 = Some(5);
                        set_direction(command, SplitDirection::Down);
                    }),
                    ControlErrorCode::Unsupported,
                ),
                (
                    "a direction outside Dwindle",
                    Box::new(|command| {
                        *placement_fields(command).0 = Some(3);
                        set_direction(command, SplitDirection::Down);
                    }),
                    ControlErrorCode::Unsupported,
                ),
                (
                    "a ratio outside Dwindle",
                    Box::new(|command| {
                        let (workspace, _, split_ratio) = placement_fields(command);
                        (*workspace, *split_ratio) = (Some(3), Some(0.4));
                    }),
                    ControlErrorCode::Unsupported,
                ),
            ];
            for (case, edit, code) in cases {
                let before: Vec<_> = (0..crate::layout::model::WORKSPACE_COUNT)
                    .map(|index| workspace_ids(&backend, index))
                    .collect();
                let response = dispatch_new_pane(&mut backend, edit)
                    .try_recv()
                    .unwrap_or_else(|_| panic!("{case} was answered at once"));
                assert!(!response.ok, "{case} was accepted");
                assert_eq!(response.code, Some(code), "{case}: {:?}", response.error);
                let after: Vec<_> = (0..crate::layout::model::WORKSPACE_COUNT)
                    .map(|index| workspace_ids(&backend, index))
                    .collect();
                assert_eq!(before, after, "{case} opened a pane");
            }
        });
    }

    #[test]
    fn a_directional_split_uses_focus_after_finishing_a_float_drag() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            let outbound = attach_test_session(&mut backend);
            let active = backend.state().current().active_workspace;
            let tiled = workspace_ids(&backend, active)[0];
            dispatch_new_pane(&mut backend, |_| {});
            let before = workspace_ids(&backend, active);
            let (floating, rect) = {
                let workspace = &mut backend.state_mut().current_mut().workspaces[active];
                let pane = workspace.panes.last_mut().expect("the second pane");
                pane.floating = true;
                let (id, rect) = (pane.id, pane.floating_rect);
                crate::layout::tiling::remove_tiled_window(workspace, id);
                (id, rect)
            };
            backend
                .dispatch(crate::Msg::BeginMove(floating, rect, 0, 0, 1, 1, true))
                .expect("grab the floating pane");
            assert!(dispatch(&mut backend, ControlCommand::Focus { target: tiled }).ok);
            assert_eq!(backend.state().focused_pane(), Some(tiled));
            assert!(backend.state().moving_pane.is_some());
            outbound.try_iter().for_each(drop);

            let response = dispatch_new_pane(&mut backend, |command| {
                set_direction(command, SplitDirection::Down);
            });
            assert_eq!(workspace_ids(&backend, active), before, "opened a pane");
            assert_eq!(
                response.try_recv().expect("refused immediately").code,
                Some(ControlErrorCode::Unsupported)
            );
            assert!(!outbound.try_iter().any(|message| matches!(
                message,
                ClientOutbound::Control(ClientMessage::SpawnPane { .. })
            )));
        });
    }

    /// Without a session the pane waits for one to be attached, and that new session starts empty,
    /// so there is nothing to split; the placement is refused rather than dropped on the way. Panes
    /// left on screen with no session and no attach under way are what make it look splittable.
    #[test]
    fn new_pane_without_a_session_refuses_a_placement_instead_of_deferring_it() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            backend.state_mut().current_mut().pending_session_attach = None;
            assert!(backend.state().needs_session_for_pty());
            let pane = workspace_ids(&backend, 0)[0];
            let edits: [CommandEdit; 3] = [
                Box::new(|command| set_direction(command, SplitDirection::Down)),
                Box::new(|command| *placement_fields(command).2 = Some(0.3)),
                Box::new(move |command| *placement_fields(command).1 = Some(pane)),
            ];
            for edit in edits {
                let response = dispatch_new_pane(&mut backend, edit)
                    .try_recv()
                    .expect("answered at once");
                assert_eq!(
                    response.code,
                    Some(ControlErrorCode::Unsupported),
                    "{:?}",
                    response.error
                );
                assert!(backend.state().pending_session_action.is_none());
                assert!(backend.state().current().pending_session_attach.is_none());
            }
        });
    }

    /// While the scratchpad shows, a pane behind it cannot be split, named or not.
    #[test]
    fn new_pane_refuses_to_split_a_pane_hidden_behind_the_scratchpad() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            let hidden = workspace_ids(&backend, 0)[0];
            backend.state_mut().scratch_visible = true;
            let before = workspace_ids(&backend, 0);

            let response = dispatch_new_pane(&mut backend, |command| {
                *placement_fields(command).1 = Some(hidden);
            })
            .try_recv()
            .expect("answered at once");

            assert!(!response.ok);
            assert_eq!(
                response.error,
                Some(format!("pane {hidden} is hidden behind the scratchpad"))
            );
            assert_eq!(workspace_ids(&backend, 0), before);
            assert!(backend.state().scratch.panes.is_empty());

            // Asked from the hidden pane for another workspace, it opens there: the hidden layout
            // is not where it goes.
            let (mut envelope, response) = new_pane_request(false);
            envelope.request.source_pane = Some(hidden);
            *placement_fields(&mut envelope.request.command).0 = Some(2);
            backend
                .dispatch(crate::Msg::ControlRequest(envelope))
                .expect("dispatch new-pane");
            if let Ok(response) = response.try_recv() {
                assert!(response.ok, "{:?}", response.error);
            }
            assert_eq!(workspace_ids(&backend, 0), before);
            assert_eq!(workspace_ids(&backend, 1).len(), 1);

            // So does a caller in that workspace, with no workspace given.
            let (mut envelope, _response) = new_pane_request(false);
            envelope.request.source_pane = Some(workspace_ids(&backend, 1)[0]);
            backend
                .dispatch(crate::Msg::ControlRequest(envelope))
                .expect("dispatch new-pane");
            assert_eq!(workspace_ids(&backend, 1).len(), 2);

            // Focusing it would switch workspaces under the scratchpad, as the workspace commands
            // refuse to.
            let (mut envelope, response) = new_pane_request(true);
            envelope.request.source_pane = Some(hidden);
            *placement_fields(&mut envelope.request.command).0 = Some(2);
            backend
                .dispatch(crate::Msg::ControlRequest(envelope))
                .expect("dispatch new-pane");
            assert!(!response.try_recv().expect("answered at once").ok);
            assert_eq!(workspace_ids(&backend, 1).len(), 2);
            assert_eq!(backend.state().current().active_workspace, 0);
        });
    }

    /// A `[[rules]]` workspace is a spawn sent elsewhere: it splits that workspace's focused pane,
    /// as opening the command there by hand would, not the end of its tiling.
    #[test]
    fn a_rule_sending_a_pane_to_another_workspace_splits_its_focused_pane() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            let caller = workspace_ids(&backend, 0)[0];
            for _ in 0..3 {
                dispatch_new_pane(&mut backend, |command| {
                    *placement_fields(command).0 = Some(3);
                });
            }
            let ids = workspace_ids(&backend, 2);
            let focused = ids[0];
            backend.state_mut().current_mut().workspaces[2].focused_pane = Some(focused);
            backend
                .state_mut()
                .config
                .rules
                .push(crate::config::RuleConfig {
                    matcher: crate::config::RuleMatcher::Substring("btop".to_string()),
                    float: false,
                    width: None,
                    height: None,
                    position: crate::config::FloatPosition::Center,
                    workspace: Some(2),
                    focus: false,
                    fullscreen: false,
                });

            let (mut envelope, _response) = new_pane_request(false);
            envelope.request.source_pane = Some(caller);
            let ControlCommand::NewPane { command, .. } = &mut envelope.request.command else {
                unreachable!("new_pane_request builds a NewPane");
            };
            *command = Some("btop".to_string());
            backend
                .dispatch(crate::Msg::ControlRequest(envelope))
                .expect("dispatch new-pane");

            let workspace = &backend.state().current().workspaces[2];
            let new = workspace.panes.last().expect("the rule placed the pane").id;
            assert!(!ids.contains(&new));
            let tree = crate::layout::effective_tile_tree(workspace, None).expect("a tiling");
            assert_eq!(
                crate::layout::tiling::sibling_leaves(&tree, new),
                Some(vec![focused]),
                "{tree:?}"
            );
        });
    }

    #[test]
    fn new_pane_with_focus_moves_focus_to_the_new_pane() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            let focused_before = backend.state().current().focused_pane;

            let (envelope, _response) = new_pane_request(true);
            backend
                .dispatch(crate::Msg::ControlRequest(envelope))
                .expect("dispatch new-pane --focus");

            let focused_after = backend.state().current().focused_pane;
            assert_ne!(focused_after, focused_before);
            assert!(focused_after.is_some());
        });
    }

    /// A blank toast would occupy the slot a real message needs, so it is refused rather than
    /// drawn empty.
    #[test]
    fn notify_refuses_an_empty_message() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            for blank in ["", "   "] {
                let (tx, rx) = std::sync::mpsc::channel();
                backend
                    .dispatch(crate::Msg::ControlRequest(
                        crate::control::ControlEnvelope {
                            request: crate::control::ControlRequest {
                                command: crate::control::ControlCommand::Notify {
                                    message: blank.to_string(),
                                    title: None,
                                    level: crate::control::NotifyLevel::Info,
                                },
                                source_pane: None,
                                source_session: None,
                                extension: None,
                                caller_context: None,
                                credential: None,
                            },
                            reply: tx,
                            worker: None,
                            caller: None,
                        },
                    ))
                    .expect("dispatch notify");
                let response = rx.try_recv().expect("answered");
                assert!(!response.ok, "an empty message was accepted");
                assert_eq!(response.error.as_deref(), Some("notify requires a message"));
            }

            let (tx, rx) = std::sync::mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(
                    crate::control::ControlEnvelope {
                        request: crate::control::ControlRequest {
                            command: crate::control::ControlCommand::Notify {
                                message: "deploy finished".into(),
                                title: None,
                                level: crate::control::NotifyLevel::Info,
                            },
                            source_pane: None,
                            source_session: None,
                            extension: None,
                            caller_context: None,
                            credential: None,
                        },
                        reply: tx,
                        worker: None,
                        caller: None,
                    },
                ))
                .expect("dispatch notify");
            assert!(rx.try_recv().expect("answered").ok);
        });
    }

    /// A script's or extension's message is its own text: backticks in it are drawn, not read as
    /// the name markup rozi's own toasts use.
    #[test]
    fn notify_shows_the_message_as_written() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            let (tx, rx) = std::sync::mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(
                    crate::control::ControlEnvelope {
                        request: crate::control::ControlRequest {
                            command: crate::control::ControlCommand::Notify {
                                message: "run `make` again".into(),
                                title: None,
                                level: crate::control::NotifyLevel::Info,
                            },
                            source_pane: None,
                            source_session: None,
                            extension: None,
                            caller_context: None,
                            credential: None,
                        },
                        reply: tx,
                        worker: None,
                        caller: None,
                    },
                ))
                .expect("dispatch notify");
            assert!(rx.try_recv().expect("answered").ok);
            backend.render();
            backend.advance(std::time::Duration::from_millis(500));
            let lines = backend.capture_frame().to_fixed_grid_lines();
            assert!(
                lines.iter().any(|line| line.contains("run `make` again")),
                "{lines:#?}"
            );
        });
    }

    #[test]
    fn a_failed_spawn_answers_the_held_new_pane_reply_with_an_error() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);

            let (envelope, response) = new_pane_request(false);
            backend
                .dispatch(crate::Msg::ControlRequest(envelope))
                .expect("dispatch new-pane");
            let spawned = backend.state().current().workspaces[0]
                .panes
                .iter()
                .map(|pane| (pane.id, pane.pty_generation))
                .max_by_key(|(id, _)| *id)
                .expect("the pane was created");
            let epoch = backend.state().runtime_epoch;

            backend
                .dispatch(crate::Msg::SessionSpawnResult {
                    epoch,
                    pane_id: spawned.0,
                    local: false,
                    generation: spawned.1,
                    pid: None,
                    ok: false,
                    error: Some("no such file".into()),
                })
                .expect("dispatch failed spawn result");

            let response = response.try_recv().expect("reply released by spawn result");
            assert!(!response.ok);
            assert_eq!(response.error.as_deref(), Some("no such file"));
        });
    }

    #[test]
    fn input_for_a_starting_pane_is_queued_and_flushed_once_the_pty_is_ready() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            let outbound = attach_test_session(&mut backend);
            {
                let pane = &mut backend.state_mut().current_mut().workspaces[0].panes[0];
                pane.pty_generation = 4;
                pane.terminal.status = ManagedTerminalStatus::Starting;
            }

            let (reply, response) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::SendText {
                            target: Some(1),
                            text: "cargo test\n".into(),
                            wait: None,
                            capture: None,
                            scale: None,
                        },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .expect("dispatch send-text at a starting pane");
            assert!(response.recv().unwrap().ok);
            assert!(
                !outbound.try_iter().any(|message| matches!(
                    message,
                    ClientOutbound::PaneInput { .. }
                        | ClientOutbound::Control(ClientMessage::MarkedInput { .. })
                )),
                "input reached the PTY before it was ready"
            );

            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::SessionSpawnResult {
                    epoch,
                    pane_id: 1,
                    local: false,
                    generation: 4,
                    pid: Some(11),
                    ok: true,
                    error: None,
                })
                .expect("dispatch spawn result");

            assert!(outbound.try_iter().any(|message| matches!(
                message,
                ClientOutbound::PaneInput {
                    pane_id: 1,
                    generation: 4,
                    ref bytes,
                    ..
                } if bytes == b"cargo test\n"
            )));
        });
    }

    #[test]
    fn input_for_a_pane_that_is_not_running_still_fails() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            backend.state_mut().current_mut().workspaces[0].panes[0]
                .terminal
                .status = ManagedTerminalStatus::Exited(0);

            let (reply, response) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::SendText {
                            target: Some(1),
                            text: "hi".into(),
                            wait: None,
                            capture: None,
                            scale: None,
                        },
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .expect("dispatch send-text at an exited pane");
            let response = response.recv().unwrap();
            assert!(!response.ok);
            assert_eq!(response.error.as_deref(), Some("pane 1 PTY is not running"));
        });
    }

    #[test]
    fn list_panes_keeps_terminal_status_and_adds_reported_status_fields() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            backend.state_mut().current_mut().session_name = Some("dev".into());
            let pane = &mut backend.state_mut().current_mut().workspaces[0].panes[0];
            pane.terminal.title = Some("build".into());
            pane.identity.custom_title = Some("ci".into());
            pane.terminal.foreground_program = Some("cargo".into());
            pane.terminal.foreground_programs = vec!["cargo".into(), "rustc".into()];
            pane.terminal.foreground_arguments = vec!["test".into()];
            pane.terminal.reported_status = Some(crate::session::protocol::PaneStatus {
                value: "working".into(),
                reason: Some("building".into()),
                set_at: 1,
            });
            pane.terminal.status = ManagedTerminalStatus::Ready;
            let (reply, response) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::ListPanes,
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .expect("dispatch list panes");
            let data = response.recv().unwrap().data.unwrap();
            assert!(data[0]["status"].is_string());
            assert_ne!(data[0]["status"], "working");
            assert_eq!(data[0]["reported_status"], "working");
            assert_eq!(data[0]["status_reason"], "building");
            assert_eq!(data[0]["session"], "dev");
            assert_eq!(data[0]["title"], "ci");
            assert_eq!(data[0]["program_title"], "build");
            assert_eq!(data[0]["foreground_program"], "cargo");
            assert_eq!(data[0]["foreground_programs"][1], "rustc");
            assert_eq!(data[0]["foreground_arguments"][0], "test");
        });
    }

    #[test]
    fn list_panes_reports_no_program_title_from_a_server_that_cannot_tell_one() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            // What an older server sent at attach for a pane named `ci` whose program set none.
            let terminal = &mut backend.state_mut().current_mut().workspaces[0].panes[0].terminal;
            terminal.title = Some("ci".into());
            terminal.title_from_program = false;
            // Losing the connection keeps the pane as it was, and what its title was.
            backend.state_mut().current_mut().mark_disconnected();
            let (reply, response) = mpsc::channel();
            backend
                .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::ListPanes,
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .expect("dispatch list panes");
            let data = response.recv().unwrap().data.unwrap();
            assert_eq!(data[0]["title"], "ci");
            assert!(data[0].get("program_title").is_none());
        });
    }

    #[test]
    fn layout_get_reports_the_shared_arrangement_and_where_this_ui_draws_it() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            backend.state_mut().current_mut().session_name = Some("dev".into());
            let ask = |backend: &mut TestBackend<crate::AppRoot>, workspace| {
                let (reply, response) = mpsc::channel();
                backend
                    .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                        request: ControlRequest {
                            command: ControlCommand::LayoutGet { workspace },
                            source_pane: None,
                            source_session: None,
                            extension: None,
                            caller_context: None,
                            credential: None,
                        },
                        reply,
                        worker: None,
                        caller: None,
                    }))
                    .expect("dispatch layout get");
                let response = response.recv().unwrap();
                assert!(response.ok, "{:?}", response.error);
                serde_json::from_value::<crate::control::LayoutReport>(
                    response.data.expect("layout data"),
                )
                .expect("a LayoutReport")
            };

            let report = ask(&mut backend, None);
            assert_eq!(report.session, "dev");
            assert_eq!(
                report.workspaces.len(),
                crate::layout::model::WORKSPACE_COUNT,
                "empty workspaces are still reported, with their layouts"
            );
            let client = report.client.expect("a UI reports its own view");
            assert_eq!(client.active_workspace, 1);
            // No shared session: this UI owns its layout outright and has no server to lag.
            assert!(client.controller);
            assert!(client.committed);
            assert_eq!(report.revision, None);
            let canvas = report.canvas.expect("a UI always has a canvas");
            let [pane] = report.workspaces[0].panes.as_slice() else {
                panic!("expected the seeded pane");
            };
            assert_eq!(client.focused_pane, Some(pane.id));
            assert_eq!(pane.order, Some(0));
            assert_eq!(
                (pane.rect.width, pane.rect.height),
                (u32::from(canvas.cols), u32::from(canvas.rows)),
                "a lone tiled pane covers the canonical canvas"
            );
            let view = pane.view_rect.expect("the active workspace is on screen");
            assert!(view.width > 0 && view.width <= u32::from(client.viewport.cols));
            assert!(view.height > 0 && view.height <= u32::from(client.viewport.rows));

            let narrowed = ask(&mut backend, Some(2));
            assert_eq!(narrowed.workspaces.len(), 1);
            assert_eq!(narrowed.workspaces[0].index, 2);
            assert!(narrowed.workspaces[0].panes.is_empty());

            // A follower describes the revision it applied and never has changes of its own.
            let mut shared = crate::state::SharedSessionState::new(1);
            shared.controller = Some(2);
            shared.layout_rev = 3;
            shared.assumed_rev = 3;
            backend.state_mut().current_mut().shared = Some(shared);
            let follower = ask(&mut backend, None);
            assert_eq!(follower.revision, Some(3));
            let client = follower.client.expect("client view");
            assert!(!client.controller);
            assert!(client.committed);

            // A controller whose commit the server has not echoed yet is ahead of `revision`.
            let shared = backend.state_mut().current_mut().shared.as_mut().unwrap();
            shared.controller = Some(1);
            shared.assumed_rev = 4;
            let pending = ask(&mut backend, None).client.expect("client view");
            assert!(pending.controller);
            assert!(!pending.committed);
        });
    }

    fn dispatch(
        backend: &mut TestBackend<crate::AppRoot>,
        command: ControlCommand,
    ) -> ControlResponse {
        let (reply, response) = mpsc::channel();
        backend
            .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                request: ControlRequest {
                    command,
                    source_pane: None,
                    source_session: None,
                    extension: None,
                    caller_context: None,
                    credential: None,
                },
                reply,
                worker: None,
                caller: None,
            }))
            .expect("dispatch control request");
        response.recv().unwrap()
    }

    /// A controller of a shared session with two tiled panes side by side, plus an observer on the
    /// outbound stream.
    fn shared_controller() -> (TestBackend<crate::AppRoot>, mpsc::Receiver<ClientOutbound>) {
        let mut backend = TestBackend::new(crate::AppRoot::default());
        backend.set_viewport(tui_lipan::Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        let (client, rx) = SessionClient::test_channel();
        {
            let state = backend.state_mut();
            state.current_mut().session_attached = true;
            state.current_mut().session_client = Some(client);
            let mut shared = crate::state::SharedSessionState::new(1);
            shared.controller = Some(1);
            shared.canonical_canvas = Some((100, 29));
            state.current_mut().shared = Some(shared);
            let workspace = state.active_workspace_mut();
            workspace.panes.clear();
            for id in 1..=2 {
                let mut pane = Pane::new(id, 100, FloatRect::default());
                pane.opening = false;
                workspace.panes.push(pane);
                crate::layout::tiling::append_tiled_window(workspace, id);
            }
            workspace.focused_pane = Some(1);
            state.current_mut().focused_pane = Some(1);
        }
        backend.render();
        (backend, rx)
    }

    #[test]
    fn spatial_picker_previews_the_original_tiles_and_respects_the_server_capability() {
        use crate::Msg;
        use crate::layout::model::LayoutKind;
        use crate::session::protocol::{Capabilities, Capability};
        crate::test_support::on_large_stack(|| {
            let (mut ui, _outbound) = shared_controller();
            let index = |kind| LayoutKind::all().iter().position(|k| *k == kind).unwrap();
            let spatial = index(LayoutKind::Spatial);
            ui.dispatch(Msg::RunAction(crate::input::Action::OpenLayoutPicker))
                .unwrap();
            ui.dispatch(Msg::LayoutPickerSelect(Some(index(LayoutKind::Monocle))))
                .unwrap();
            ui.dispatch(Msg::LayoutPickerSelect(Some(spatial))).unwrap();
            let workspace = ui.state().active_workspace_ref();
            assert_eq!(workspace.layout_kind, LayoutKind::Spatial);
            assert!(workspace.panes.iter().all(|p| p.place.unwrap().cols < 100));
            ui.dispatch(Msg::CloseLayoutPicker).unwrap();
            assert!(
                ui.state()
                    .active_workspace_ref()
                    .panes
                    .iter()
                    .all(|p| p.place.is_none())
            );

            let client = ui.state_mut().current_mut().session_client.take().unwrap();
            ui.state_mut().current_mut().session_client = Some(
                client
                    .with_capabilities(Capabilities::current().without(Capability::SpatialLayout)),
            );
            ui.dispatch(Msg::RunAction(crate::input::Action::OpenLayoutPicker))
                .unwrap();
            ui.dispatch(Msg::LayoutPickerSelect(Some(spatial))).unwrap();
            ui.dispatch(Msg::SelectLayout(spatial)).unwrap();
            assert_eq!(
                ui.state().active_workspace_ref().layout_kind,
                LayoutKind::Dwindle
            );
            ui.dispatch(Msg::CloseLayoutPicker).unwrap();
            let response = dispatch(
                &mut ui,
                ControlCommand::LayoutSet {
                    workspace: 1,
                    layout: Some(crate::control::ControlLayoutKind::Spatial),
                    master_ratio: None,
                    tidy: false,
                    if_revision: None,
                },
            );
            assert_eq!(response.code, Some(ControlErrorCode::Unsupported));
            assert!(
                response
                    .error
                    .unwrap()
                    .contains(Capability::SpatialLayout.introduced_in())
            );
        });
    }

    /// Whether each `CommitLayout` sent since the last drain was marked live.
    fn commit_liveness(rx: &mpsc::Receiver<ClientOutbound>) -> Vec<bool> {
        rx.try_iter()
            .filter_map(|message| match message {
                ClientOutbound::Control(ClientMessage::CommitLayout { live, .. }) => Some(live),
                _ => None,
            })
            .collect()
    }

    /// Hold a split drag with one step not yet committed, as a mouse still held down leaves it.
    fn mid_split_drag(backend: &mut TestBackend<crate::AppRoot>) {
        backend
            .dispatch(crate::Msg::BeginResizeSplit(1, true, 50, 10))
            .expect("grab the split");
        backend
            .dispatch(crate::Msg::ResizeSplit(1, true, 50, 10, 60.0, 10.0))
            .expect("drag before the commit goes out");
    }

    /// A control write is a discrete layout change, like an action: it ends a pointer gesture
    /// first, so the gesture's last step is live and the write is an ordinary revision.
    #[test]
    fn a_layout_write_during_a_split_drag_is_an_ordinary_commit() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, rx) = shared_controller();
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::FlushLayoutCommit { epoch })
                .expect("publish the starting layout");
            let _ = commit_liveness(&rx);
            mid_split_drag(&mut backend);

            let response = dispatch(
                &mut backend,
                ControlCommand::LayoutSet {
                    workspace: 1,
                    layout: Some(crate::control::ControlLayoutKind::Grid),
                    master_ratio: None,
                    tidy: false,
                    if_revision: None,
                },
            );
            assert!(response.ok, "{:?}", response.error);
            assert_eq!(
                commit_liveness(&rx),
                vec![true, false],
                "the gesture's last step is live; the layout write is its own ordinary revision"
            );
            assert!(
                backend.state().split_drag.is_none(),
                "the write ended the gesture"
            );
        });
    }

    /// `new-pane` adds a shared pane outside the action dispatcher, so it ends the gesture too.
    #[test]
    fn a_new_pane_during_a_split_drag_ends_the_gesture_first() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, rx) = shared_controller();
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::FlushLayoutCommit { epoch })
                .expect("publish the starting layout");
            let _ = commit_liveness(&rx);
            mid_split_drag(&mut backend);

            let panes_before = backend.state().current().workspaces[0].panes.len();
            // The reply waits for the PTY; the spawn itself is what this test is about.
            let (envelope, _response) = new_pane_request(false);
            backend
                .dispatch(crate::Msg::ControlRequest(envelope))
                .expect("dispatch new-pane");
            assert_eq!(
                backend.state().current().workspaces[0].panes.len(),
                panes_before + 1,
                "the controller spawns a shared pane"
            );
            assert!(
                backend.state().split_drag.is_none(),
                "the spawn ended the gesture"
            );
            assert_eq!(
                commit_liveness(&rx),
                vec![true],
                "only the gesture's step is live"
            );
            backend
                .dispatch(crate::Msg::FlushLayoutCommit { epoch })
                .expect("publish the spawn");
            assert_eq!(
                commit_liveness(&rx),
                Vec::<bool>::new(),
                "the spawn already published its placement atomically"
            );
        });
    }

    fn pane_set(
        target: PaneId,
        floating: Option<bool>,
        fullscreen: Option<bool>,
        rect: Option<crate::control::CellRect>,
    ) -> ControlCommand {
        ControlCommand::PaneSet {
            target,
            floating,
            fullscreen,
            minimized: None,
            rect,
            rect_fraction: None,
            split_ratio: None,
            width_ratio: None,
            place: None,
            if_revision: None,
        }
    }

    /// A UI with three tiled panes in workspace 1, and the canvas its shared rects are measured on.
    fn three_tiled_panes() -> (TestBackend<crate::AppRoot>, (u16, u16)) {
        let mut backend = TestBackend::new(crate::AppRoot::default());
        {
            let workspace = &mut backend.state_mut().current_mut().workspaces[0];
            for id in [2, 3] {
                workspace
                    .panes
                    .push(crate::state::Pane::new(id, 100, FloatRect::default()));
                crate::layout::tiling::append_tiled_window(workspace, id);
            }
            for pane in &mut workspace.panes {
                pane.pty_generation = 1;
            }
        }
        let report = dispatch(&mut backend, ControlCommand::LayoutGet { workspace: None });
        let canvas = serde_json::from_value::<crate::control::LayoutReport>(
            report.data.expect("layout data"),
        )
        .expect("a LayoutReport")
        .canvas
        .expect("canvas");
        (backend, (canvas.cols, canvas.rows))
    }

    /// A script must be able to tell which workspaces a detached desktop window shows.
    #[test]
    fn layout_get_names_the_window_that_shows_a_workspace() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, _) = three_tiled_panes();
            backend.state_mut().current_mut().workspaces[1].window = Some(9);
            let report = dispatch(&mut backend, ControlCommand::LayoutGet { workspace: None });
            let report: crate::control::LayoutReport =
                serde_json::from_value(report.data.expect("layout data")).expect("a LayoutReport");
            let windows: Vec<_> = report.workspaces.iter().map(|w| w.window).collect();
            assert_eq!(windows[..3], [None, Some(9), None]);
            let moved = dispatch(
                &mut backend,
                ControlCommand::PaneMove {
                    target: 2,
                    workspace: 2,
                    if_revision: None,
                },
            );
            assert!(
                !moved.ok,
                "the main window cannot edit a detached workspace"
            );
            assert!(backend.state().current().workspaces[1].panes.is_empty());
        });
    }

    /// Moves and swaps, like `pane set`, must commit the document a session server would write.
    #[test]
    fn a_ui_moves_and_swaps_panes_into_the_document_a_session_server_would_write() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, canvas) = three_tiled_panes();
            let focused_before = backend.state().current().focused_pane;
            type Edit = fn(&mut crate::layout::shared::SharedLayout) -> bool;
            let steps: [(ControlCommand, Edit); 4] = [
                (
                    ControlCommand::PaneSwap {
                        target: 1,
                        with: 3,
                        if_revision: None,
                    },
                    |layout| layout.swap_panes(1, 3).expect("swap"),
                ),
                (
                    ControlCommand::PaneMove {
                        target: 2,
                        workspace: 4,
                        if_revision: None,
                    },
                    |layout| layout.move_pane(2, 3).expect("move"),
                ),
                (
                    ControlCommand::PaneMove {
                        target: 3,
                        workspace: 4,
                        if_revision: None,
                    },
                    |layout| layout.move_pane(3, 3).expect("move"),
                ),
                (
                    ControlCommand::PaneMove {
                        target: 3,
                        workspace: 4,
                        if_revision: None,
                    },
                    |layout| layout.move_pane(3, 3).expect("move"),
                ),
            ];
            for (command, apply) in steps {
                let mut expected =
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas);
                let expected_change = apply(&mut expected);
                let response = dispatch(&mut backend, command.clone());
                assert!(response.ok, "{command:?}: {:?}", response.error);
                let change: crate::control::LayoutChange =
                    serde_json::from_value(response.data.expect("change")).expect("change");
                assert_eq!(change.changed, expected_change, "{command:?}");
                assert_eq!(
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas),
                    expected,
                    "{command:?}"
                );
            }
            let attachment = backend.state().current();
            assert_eq!(
                attachment.active_workspace, 0,
                "a move does not follow the pane"
            );
            if focused_before == Some(1) {
                assert_eq!(attachment.focused_pane, Some(1), "unmoved focus stays put");
            }
            assert!(
                attachment
                    .focused_pane
                    .is_none_or(|id| attachment.workspaces[0]
                        .panes
                        .iter()
                        .any(|pane| pane.id == id)),
                "focus never points at a pane that left the workspace"
            );
        });
    }

    /// `pane reveal` scrolls this UI's strip to a pane and nothing else: focus, the shared
    /// document, and its revision stay as they were.
    #[test]
    fn a_ui_reveals_a_scrollable_pane_without_moving_focus_or_the_layout() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, canvas) = three_tiled_panes();
            let reveal = |target| ControlCommand::PaneReveal { target };
            let revealed = |response: ControlResponse| {
                assert!(response.ok, "{:?}", response.error);
                serde_json::from_value::<crate::control::PaneRevealed>(
                    response.data.expect("reveal data"),
                )
                .expect("a PaneRevealed")
            };

            let response = revealed(dispatch(&mut backend, reveal(3)));
            assert!(!response.changed, "Dwindle already shows every tile");

            let response = dispatch(
                &mut backend,
                ControlCommand::LayoutSet {
                    workspace: 1,
                    layout: Some(crate::control::ControlLayoutKind::Scrollable),
                    master_ratio: None,
                    tidy: false,
                    if_revision: None,
                },
            );
            assert!(response.ok, "{:?}", response.error);
            crate::ops::focus::focus_pane(backend.state_mut(), 1);
            let document = crate::layout::shared::shared_layout_from_state(backend.state(), canvas);
            let anchor = |backend: &TestBackend<crate::AppRoot>| {
                let workspace = &backend.state().current().workspaces[0];
                crate::layout::scrollable_viewport_anchor(workspace, &workspace.tiled_ids())
            };
            assert_eq!(anchor(&backend), Some(1));

            let response = revealed(dispatch(&mut backend, reveal(3)));
            assert_eq!((response.changed, response.workspace), (true, 1));
            assert_eq!(
                anchor(&backend),
                Some(3),
                "the strip follows the revealed pane"
            );
            assert_eq!(backend.state().focused_pane(), Some(1), "focus stays put");
            assert_eq!(
                crate::layout::shared::shared_layout_from_state(backend.state(), canvas),
                document,
                "the view is local: the shared document is untouched"
            );
            assert!(
                !revealed(dispatch(&mut backend, reveal(3))).changed,
                "revealing it again moves nothing"
            );

            // A workspace off screen keeps the pane as its anchor for when it is shown.
            backend.state_mut().current_mut().active_workspace = 1;
            assert!(revealed(dispatch(&mut backend, reveal(2))).changed);
            assert_eq!(anchor(&backend), Some(2));

            assert_eq!(
                dispatch(&mut backend, reveal(99)).code,
                Some(ControlErrorCode::PaneNotFound)
            );
        });
    }

    /// Absolute sizes land in the same document from a UI as from a session server, read back
    /// through `layout get`, and are refused for layouts that do not use them.
    #[test]
    fn a_ui_sets_ratios_into_the_document_a_session_server_would_write() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, canvas) = three_tiled_panes();
            let sized = |split_ratio, width_ratio| ControlCommand::PaneSet {
                target: 3,
                floating: None,
                fullscreen: None,
                minimized: None,
                rect: None,
                rect_fraction: None,
                split_ratio,
                width_ratio,
                place: None,
                if_revision: None,
            };
            let layout_set = |layout, master_ratio| ControlCommand::LayoutSet {
                workspace: 1,
                layout,
                master_ratio,
                tidy: false,
                if_revision: None,
            };
            type Edit = fn(&mut crate::layout::shared::SharedLayout) -> bool;
            let steps: [(ControlCommand, Edit); 3] = [
                (sized(Some(0.7), None), |layout| {
                    let edit = crate::control::PaneEdit::validate(
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(0.7),
                        None,
                        None,
                    )
                    .unwrap();
                    layout.edit_pane(3, edit).unwrap()
                }),
                (
                    layout_set(Some(crate::control::ControlLayoutKind::Master), Some(0.65)),
                    |layout| {
                        layout.set_layout_kind(0, crate::layout::model::LayoutKind::Master)
                            | layout.set_master_ratio(0, 0.65)
                    },
                ),
                (
                    layout_set(Some(crate::control::ControlLayoutKind::Scrollable), None),
                    |layout| {
                        layout.set_layout_kind(0, crate::layout::model::LayoutKind::Scrollable)
                    },
                ),
            ];
            for (command, apply) in steps {
                let mut expected =
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas);
                let expected_change = apply(&mut expected);
                let response = dispatch(&mut backend, command.clone());
                assert!(response.ok, "{command:?}: {:?}", response.error);
                let change: crate::control::LayoutChange =
                    serde_json::from_value(response.data.expect("change")).expect("change");
                assert_eq!(change.changed, expected_change, "{command:?}");
                assert_eq!(
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas),
                    expected,
                    "{command:?}"
                );
            }

            let response = dispatch(&mut backend, sized(None, Some(0.4)));
            let change: crate::control::LayoutChange =
                serde_json::from_value(response.data.expect("change")).expect("change");
            let pane = change
                .workspace
                .panes
                .iter()
                .find(|pane| pane.id == 3)
                .expect("pane 3");
            assert_eq!(pane.width_ratio, Some(0.4), "read back as it was set");
            assert_eq!(pane.split_ratio, None, "no split ratio outside Dwindle");
            assert_eq!(change.workspace.master_ratio, None);

            for (command, code) in [
                (sized(Some(0.6), None), ControlErrorCode::Unsupported),
                (layout_set(None, Some(0.6)), ControlErrorCode::Unsupported),
                (sized(None, Some(0.9)), ControlErrorCode::InvalidArgument),
                (
                    ControlCommand::PaneSet {
                        target: 3,
                        floating: Some(false),
                        fullscreen: None,
                        minimized: None,
                        rect: None,
                        rect_fraction: None,
                        split_ratio: None,
                        width_ratio: Some(0.5),
                        place: None,
                        if_revision: None,
                    },
                    ControlErrorCode::InvalidArgument,
                ),
            ] {
                let before =
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas);
                let response = dispatch(&mut backend, command.clone());
                assert_eq!(response.code, Some(code), "{command:?}");
                assert_eq!(
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas),
                    before,
                    "a refused {command:?} changes nothing"
                );
            }
        });
    }

    /// The one-fullscreen-pane rule holds for explicit targets, and the UI keeps it exactly as the
    /// document edit does.
    #[test]
    fn explicit_fullscreen_keeps_one_fullscreen_pane_per_workspace_on_both_endpoints() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, canvas) = three_tiled_panes();
            let fullscreen = |target| pane_set(target, None, Some(true), None);
            type Edit = fn(&mut crate::layout::shared::SharedLayout) -> bool;
            let steps: [(ControlCommand, Edit); 4] = [
                (fullscreen(1), |layout| {
                    layout
                        .edit_pane(
                            1,
                            crate::control::PaneEdit::validate(
                                None,
                                Some(true),
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                            )
                            .unwrap(),
                        )
                        .unwrap()
                }),
                (fullscreen(2), |layout| {
                    layout
                        .edit_pane(
                            2,
                            crate::control::PaneEdit::validate(
                                None,
                                Some(true),
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                            )
                            .unwrap(),
                        )
                        .unwrap()
                }),
                (
                    ControlCommand::PaneMove {
                        target: 1,
                        workspace: 2,
                        if_revision: None,
                    },
                    |layout| layout.move_pane(1, 1).unwrap(),
                ),
                (
                    ControlCommand::PaneMove {
                        target: 2,
                        workspace: 2,
                        if_revision: None,
                    },
                    |layout| layout.move_pane(2, 1).unwrap(),
                ),
            ];
            for (command, apply) in steps {
                let mut expected =
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas);
                apply(&mut expected);
                let response = dispatch(&mut backend, command.clone());
                assert!(response.ok, "{command:?}: {:?}", response.error);
                assert_eq!(
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas),
                    expected,
                    "{command:?}"
                );
            }
            let fullscreen: Vec<(usize, PaneId)> = backend
                .state()
                .current()
                .workspaces
                .iter()
                .enumerate()
                .flat_map(|(index, workspace)| {
                    workspace
                        .panes
                        .iter()
                        .filter(|pane| pane.fullscreen)
                        .map(move |pane| (index, pane.id))
                })
                .collect();
            assert_eq!(
                fullscreen,
                vec![(1, 2)],
                "exactly one, and the arriving pane won"
            );
        });
    }

    /// A follower reports the document the server holds, not one rebuilt from its own workspaces:
    /// a sparse document must not grow the follower's local defaults.
    #[test]
    fn a_follower_reports_the_document_it_applied() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, canvas) = three_tiled_panes();
            let mut sparse =
                crate::layout::shared::shared_layout_from_state(backend.state(), canvas);
            sparse.workspaces.retain(|workspace| workspace.index == 0);
            let mut follower = crate::state::SharedSessionState::new(1);
            follower.controller = Some(2);
            follower.layout_rev = 7;
            follower.assumed_rev = 7;
            follower.last_committed_layout = Some(sparse.clone());
            backend.state_mut().current_mut().shared = Some(follower);

            let response = dispatch(&mut backend, ControlCommand::LayoutGet { workspace: None });
            let report: crate::control::LayoutReport =
                serde_json::from_value(response.data.expect("layout data")).expect("report");
            let mut shared = report.workspaces.clone();
            for workspace in &mut shared {
                for pane in &mut workspace.panes {
                    pane.view_rect = None;
                }
            }
            assert_eq!(
                shared,
                crate::control::WorkspaceLayout::from_shared(
                    &sparse,
                    None,
                    backend.state().current().session_instance.as_ref(),
                ),
                "exactly the session's document"
            );
            assert_eq!(report.revision, Some(7));
            let shared = backend.state().current().shared.as_ref().unwrap();
            assert_eq!(
                (shared.layout_rev, shared.assumed_rev),
                (7, 7),
                "reading commits nothing"
            );
        });
    }

    #[test]
    fn moving_the_focused_pane_leaves_focus_behind_and_close_needs_no_confirmation() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, _) = three_tiled_panes();
            let focused = backend
                .state()
                .current()
                .focused_pane
                .expect("a focused pane");
            let moved = dispatch(
                &mut backend,
                ControlCommand::PaneMove {
                    target: focused,
                    workspace: 5,
                    if_revision: None,
                },
            );
            assert!(moved.ok, "{:?}", moved.error);
            let attachment = backend.state().current();
            assert_eq!(attachment.active_workspace, 0, "the view does not follow");
            let now = attachment.focused_pane.expect("focus fell back");
            assert_ne!(now, focused);
            assert!(
                attachment.workspaces[0]
                    .panes
                    .iter()
                    .any(|pane| pane.id == now)
            );

            let closed = dispatch(
                &mut backend,
                ControlCommand::PaneClose {
                    target: now,
                    if_revision: None,
                },
            );
            assert!(closed.ok, "{:?}", closed.error);
            let closed: crate::control::PaneClosed =
                serde_json::from_value(closed.data.expect("closed")).expect("PaneClosed");
            assert_eq!(closed.id, now);
            let workspace = closed.workspace.expect("the workspace it left");
            assert!(workspace.panes.iter().all(|pane| pane.id != now));
            assert!(
                backend.state().pending_destructive.is_none(),
                "no second-press confirmation was armed"
            );

            let gone = dispatch(
                &mut backend,
                ControlCommand::PaneClose {
                    target: now,
                    if_revision: None,
                },
            );
            assert_eq!(gone.code, Some(ControlErrorCode::PaneNotFound));
        });
    }

    /// A UI applies `pane set` to its live workspace and a session server applies it to the shared
    /// document. The document the UI then commits has to be the one the server would have written,
    /// or the same script reshapes a session differently depending on who is attached.
    #[test]
    fn a_ui_edits_panes_into_exactly_the_document_a_session_server_would_write() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, canvas) = three_tiled_panes();

            let rect = crate::control::CellRect {
                x: 7,
                y: 3,
                width: 30,
                height: 9,
            };
            for (target, floating, fullscreen, rect) in [
                (2, Some(true), None, None),
                (2, None, None, Some(rect)),
                (3, Some(true), Some(true), None),
                (2, Some(false), None, None),
                (3, Some(false), Some(false), None),
            ] {
                let mut expected =
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas);
                let edit = crate::control::PaneEdit::validate(
                    floating, fullscreen, None, rect, None, None, None, None,
                )
                .expect("valid edit");
                let expected_change = expected.edit_pane(target, edit).expect("server edit");

                let response = dispatch(&mut backend, pane_set(target, floating, fullscreen, rect));
                assert!(response.ok, "{:?}", response.error);
                let change: crate::control::LayoutChange =
                    serde_json::from_value(response.data.expect("change")).expect("change");
                assert_eq!(change.changed, expected_change);
                assert_eq!(
                    crate::layout::shared::shared_layout_from_state(backend.state(), canvas),
                    expected,
                    "pane {target}: floating {floating:?}, fullscreen {fullscreen:?}, rect {rect:?}"
                );
            }

            // The same request twice is a no-op the second time.
            let again = dispatch(&mut backend, pane_set(3, Some(false), Some(false), None));
            let again: crate::control::LayoutChange =
                serde_json::from_value(again.data.expect("change")).expect("change");
            assert!(!again.changed);

            let set = dispatch(
                &mut backend,
                ControlCommand::LayoutSet {
                    workspace: 1,
                    layout: Some(crate::control::ControlLayoutKind::Grid),
                    master_ratio: None,
                    tidy: false,
                    if_revision: None,
                },
            );
            let set: crate::control::LayoutChange =
                serde_json::from_value(set.data.expect("change")).expect("change");
            assert!(set.changed);
            assert_eq!(
                set.workspace.layout,
                crate::control::ControlLayoutKind::Grid
            );
            assert!(
                set.workspace
                    .panes
                    .iter()
                    .all(|pane| pane.view_rect.is_some()),
                "the shown workspace reports where it is drawn"
            );
        });
    }

    #[test]
    fn a_ui_refuses_layout_writes_it_may_not_make_before_changing_anything() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            let code = |response: ControlResponse| {
                assert!(!response.ok);
                response.code
            };

            assert_eq!(
                code(dispatch(&mut backend, pane_set(99, None, Some(true), None))),
                Some(ControlErrorCode::PaneNotFound)
            );
            assert_eq!(
                code(dispatch(
                    &mut backend,
                    pane_set(
                        1,
                        None,
                        None,
                        Some(crate::control::CellRect {
                            x: 0,
                            y: 0,
                            width: 10,
                            height: 5,
                        })
                    )
                )),
                Some(ControlErrorCode::InvalidArgument),
                "a rect on a pane that stays tiled"
            );
            assert_eq!(
                code(dispatch(
                    &mut backend,
                    ControlCommand::LayoutSet {
                        workspace: 1,
                        layout: Some(crate::control::ControlLayoutKind::Rows),
                        master_ratio: None,
                        tidy: false,
                        if_revision: Some(4),
                    }
                )),
                Some(ControlErrorCode::Conflict),
                "a UI without a shared session has no revision to match"
            );

            let scratch = 1 << 31;
            backend
                .state_mut()
                .scratch
                .panes
                .push(crate::state::Pane::new(scratch, 100, FloatRect::default()));
            assert_eq!(
                code(dispatch(
                    &mut backend,
                    pane_set(scratch, None, Some(true), None)
                )),
                Some(ControlErrorCode::Unsupported)
            );

            let mut follower = crate::state::SharedSessionState::new(1);
            follower.controller = Some(2);
            backend.state_mut().current_mut().shared = Some(follower);
            assert_eq!(
                code(dispatch(&mut backend, pane_set(1, Some(true), None, None))),
                Some(ControlErrorCode::NotController)
            );
            let pane = &backend.state().current().workspaces[0].panes[0];
            assert!(!pane.floating, "a refused write changes nothing");
        });
    }

    #[test]
    fn metrics_control_is_render_neutral_and_returns_cached_shape_without_waiting() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            let (reply, response) = mpsc::channel();
            let level = backend
                .update_level(crate::Msg::ControlRequest(ControlEnvelope {
                    request: ControlRequest {
                        command: ControlCommand::Metrics,
                        source_pane: None,
                        source_session: None,
                        extension: None,
                        caller_context: None,
                        credential: None,
                    },
                    reply,
                    worker: None,
                    caller: None,
                }))
                .expect("update metrics");
            assert_eq!(level, tui_lipan::UpdateLevel::None);
            let response = response
                .recv_timeout(std::time::Duration::from_millis(100))
                .expect("metrics response is immediate");
            let data = response.data.expect("metrics data");
            assert!(response.ok);
            assert!(data["sampled_at_unix_ms"].is_number());
            assert!(data["client_inbound"].is_null());
            assert!(data["client_outbound"].is_null());
            assert!(data["piped_remote"].is_null());
            assert_eq!(
                data["orphan_output"]["capacity_bytes"],
                crate::state::ORPHAN_OUTPUT_GLOBAL_CAP as u64
            );
            assert_eq!(
                data["orphan_output"]["capacity_keys"],
                crate::state::ORPHAN_OUTPUT_KEY_CAP as u64
            );
            assert!(data["server"].is_null());
        });
    }

    fn pane_wait(text: Option<&str>, timeout_ms: u64) -> Option<crate::control::PaneWait> {
        Some(crate::control::PaneWait {
            text: text.map(str::to_string),
            settle_ms: None,
            timeout_ms,
        })
    }

    fn feed(backend: &mut TestBackend<crate::AppRoot>, bytes: &[u8]) {
        let epoch = backend.state().runtime_epoch;
        let generation = backend.state().current().workspaces[0].panes[0].pty_generation;
        backend
            .dispatch(crate::Msg::SessionOutput {
                media: None,
                metadata: crate::session::protocol::OutputMetadata::default(),
                epoch,
                pane_id: 1,
                local: false,
                generation,
                bytes: bytes.to_vec(),
            })
            .expect("dispatch pane output");
    }

    fn ask(
        backend: &mut TestBackend<crate::AppRoot>,
        command: ControlCommand,
    ) -> mpsc::Receiver<crate::control::ControlResponse> {
        let (reply, response) = mpsc::channel();
        backend
            .dispatch(crate::Msg::ControlRequest(ControlEnvelope {
                request: ControlRequest {
                    command,
                    source_pane: None,
                    source_session: None,
                    extension: None,
                    caller_context: None,
                    credential: None,
                },
                reply,
                worker: None,
                caller: None,
            }))
            .expect("dispatch control request");
        response
    }

    fn captured_text(response: &crate::control::ControlResponse) -> String {
        let capture: PaneCapture =
            serde_json::from_value(response.data.clone().expect("a capture")).unwrap();
        match capture.content {
            crate::control::CaptureContent::Text { text } => text,
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn linked_control_uses_the_source_launch_and_never_queues_on_the_host() {
        use crate::session::protocol::SessionInstanceId;
        use crate::state::{Attachment, ConnectionState, SharedSessionState};

        crate::test_support::on_deeper_stack(|| {
            let mut backend = settled_backend();
            let here = attach_test_session(&mut backend);
            let state = backend.state_mut();
            state.current_mut().session_instance = Some(SessionInstanceId::for_test("host"));
            let (client, away) = SessionClient::test_channel();
            let mut source = Attachment::new();
            source.epoch = 42;
            source.connection = ConnectionState::Connected;
            source.session_attached = true;
            source.session_client = Some(client);
            source.shared = Some(SharedSessionState::new(1));
            let instance = SessionInstanceId::for_test("source");
            source.session_instance = Some(instance.clone());
            let mut original = Pane::new(1, 100, FloatRect::default());
            original.pty_generation = 3;
            original.link_launch = Some(17);
            original.terminal.bind_session(1, 3);
            original.terminal.process_server_output(b"source prompt");
            source.workspaces[0].panes.push(original);
            state.background.insert(42, source);

            let id = u32::MAX - 1;
            let mut tile = Pane::new(id, 0, FloatRect::default());
            tile.pty_generation = 17;
            tile.opening = false;
            tile.terminal_active = true;
            let link = crate::control::LinkedPaneRef {
                session_instance: instance,
                pane_id: 1,
                generation: 3,
                launch: 17,
            };
            tile.linked = Some(link.clone());
            let workspace = &mut state.current_mut().workspaces[0];
            workspace.panes.push(tile);
            crate::layout::tiling::append_tiled_window(workspace, id);

            let list = dispatch(&mut backend, ControlCommand::ListPanes);
            let panes: crate::control::PaneListPayload =
                serde_json::from_value(list.data.unwrap()).unwrap();
            let info = panes.0.iter().find(|p| p.id == id).unwrap();
            assert!(info.reference.is_none());
            assert_eq!(info.link.as_ref(), Some(&link));
            let capture = || ControlCommand::CapturePane {
                target: Some(id),
                scrollback: None,
                render: CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            };
            assert!(captured_text(&dispatch(&mut backend, capture())).contains("source prompt"));

            let text = |wait| ControlCommand::SendText {
                target: Some(id),
                text: "hello".into(),
                wait,
                capture: None,
                scale: None,
            };
            assert!(dispatch(&mut backend, text(None)).ok);
            assert!(
                dispatch(
                    &mut backend,
                    ControlCommand::SendKeys {
                        target: Some(id),
                        keys: vec!["Enter".into()],
                        literal: false,
                        wait: None,
                        capture: None,
                        scale: None
                    }
                )
                .ok
            );
            backend
                .state_mut()
                .current_mut()
                .shared
                .as_mut()
                .unwrap()
                .controller = Some(2);
            assert_eq!(
                dispatch(&mut backend, text(None)).code,
                Some(ControlErrorCode::NotController)
            );
            backend
                .state_mut()
                .current_mut()
                .shared
                .as_mut()
                .unwrap()
                .controller = Some(1);
            let wait = ask(&mut backend, text(pane_wait(Some("prompt"), 5000)));
            assert_eq!(
                wait.try_recv().unwrap().code,
                Some(ControlErrorCode::Unsupported)
            );
            assert!(backend.state().capture_waits_are_empty());
            assert_eq!(
                dispatch(
                    &mut backend,
                    ControlCommand::SendMouse {
                        target: Some(id),
                        action: crate::control::MouseAction::Move {
                            position: crate::control::MousePoint { x: 1, y: 1 },
                            modifiers: Default::default(),
                        },
                        wait: None,
                        capture: None,
                        scale: None
                    }
                )
                .code,
                Some(ControlErrorCode::Unsupported)
            );
            backend
                .state_mut()
                .background
                .get_mut(&42)
                .unwrap()
                .shared
                .as_mut()
                .unwrap()
                .read_only = true;
            assert_eq!(
                dispatch(&mut backend, text(None)).code,
                Some(ControlErrorCode::ReadOnly)
            );
            let source = backend.state_mut().background.get_mut(&42).unwrap();
            source.shared.as_mut().unwrap().read_only = false;
            source.workspaces[0].panes[0].link_launch = Some(18);
            assert_eq!(
                dispatch(&mut backend, capture()).code,
                Some(ControlErrorCode::StaleReference)
            );
            assert_eq!(
                dispatch(&mut backend, text(None)).code,
                Some(ControlErrorCode::StaleReference)
            );
            let input = |message: &ClientOutbound| {
                matches!(
                    message,
                    ClientOutbound::PaneInput { .. }
                        | ClientOutbound::Control(
                            ClientMessage::LinkedInput { .. } | ClientMessage::MarkedInput { .. }
                        )
                )
            };
            assert_eq!(here.try_iter().filter(input).count(), 0);
            let sent = away.try_iter().filter(input).collect::<Vec<_>>();
            assert_eq!(
                sent,
                [b"hello".to_vec(), b"\r".to_vec()].map(|bytes| ClientOutbound::Control(
                    ClientMessage::LinkedInput {
                        pane_id: 1,
                        generation: 3,
                        launch: 17,
                        bytes,
                        latency_sensitive: true
                    }
                ))
            );
            assert!(backend.state().pending_control_input.is_empty());
        });
    }

    #[test]
    fn a_ui_send_wait_matches_only_output_after_the_server_marks_its_input() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            let outbound = attach_test_session(&mut backend);
            feed(&mut backend, b"$ ");

            let response = ask(
                &mut backend,
                ControlCommand::SendKeys {
                    target: Some(1),
                    keys: vec!["make".into(), "Enter".into()],
                    literal: false,
                    wait: pane_wait(Some("$ "), 5_000),
                    capture: Some(CaptureRender::Text),
                    scale: None,
                },
            );
            let sent: Vec<_> = outbound
                .try_iter()
                .filter(|message| {
                    !matches!(
                        message,
                        ClientOutbound::PresentationInterest(_)
                            | ClientOutbound::PresentationAcks(_)
                            | ClientOutbound::Control(ClientMessage::ReportPresence { .. })
                    )
                })
                .collect();
            let [
                ClientOutbound::Control(ClientMessage::MarkedInput {
                    pane_id: 1, token, ..
                }),
            ] = sent.as_slice()
            else {
                panic!("the input carries its own mark, got {sent:?}");
            };
            let token = *token;

            // The server answers the mark in the same step as writing the input, so anything
            // ahead of the answer is older than the input - not even a fresh-looking prompt
            // counts.
            feed(&mut backend, b"make\r\nold output\r\n$ ");
            assert!(response.try_recv().is_err());
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::SessionInputMarked { epoch, token })
                .expect("dispatch the mark");
            assert!(response.try_recv().is_err(), "the prompt was already there");

            feed(&mut backend, b"\r\nbuilt\r\n$ ");
            let answer = response
                .try_recv()
                .expect("the new prompt answers the wait");
            assert!(answer.ok, "{answer:?}");
            assert!(captured_text(&answer).contains("built"));
            assert!(backend.state().capture_waits_are_empty());
        });
    }

    #[test]
    fn a_ui_send_mouse_round_trips_with_post_input_wait_and_refuses_old_servers() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            let outbound = attach_test_session(&mut backend);
            feed(&mut backend, b"READY\r\n");

            let action = crate::control::MouseAction::Click {
                position: crate::control::MousePoint { x: 4, y: 2 },
                button: crate::control::MouseButton::Left,
                count: 1,
                modifiers: crate::control::MouseModifiers::default(),
            };
            let response = ask(
                &mut backend,
                ControlCommand::SendMouse {
                    target: Some(1),
                    action,
                    wait: pane_wait(Some("CLICKED"), 5_000),
                    capture: Some(CaptureRender::Text),
                    scale: None,
                },
            );
            let sent: Vec<_> = outbound
                .try_iter()
                .filter(|message| {
                    !matches!(
                        message,
                        ClientOutbound::PresentationInterest(_)
                            | ClientOutbound::PresentationAcks(_)
                            | ClientOutbound::Control(ClientMessage::ReportPresence { .. })
                    )
                })
                .collect();
            let [
                ClientOutbound::Control(ClientMessage::SendMouse {
                    request_id,
                    pane_id: 1,
                    local: false,
                    action: sent_action,
                    mark: true,
                    ..
                }),
            ] = sent.as_slice()
            else {
                panic!("UI must forward SendMouse without encoding, got {sent:?}");
            };
            assert_eq!(*sent_action, action);
            let request_id = *request_id;

            // Output arriving before SendMouseResult is pre-input and must not satisfy the wait.
            feed(&mut backend, b"CLICKED\r\n");
            assert!(response.try_recv().is_err());

            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::SessionSendMouseResult {
                    epoch,
                    request_id,
                    response: ControlResponse::empty(),
                })
                .expect("dispatch SendMouseResult");
            assert!(
                response.try_recv().is_err(),
                "pre-barrier CLICKED must not satisfy post-input wait"
            );

            feed(&mut backend, b"after-click\r\nCLICKED\r\n");
            let answer = response
                .try_recv()
                .expect("post-input CLICKED answers the wait");
            assert!(answer.ok, "{answer:?}");
            assert!(captured_text(&answer).contains("after-click"));
            assert!(backend.state().capture_waits_are_empty());

            // A send-mouse wait that times out before SendMouseResult says the session never
            // confirmed the input and omits a misleading post-input capture.
            let unconfirmed = ask(
                &mut backend,
                ControlCommand::SendMouse {
                    target: Some(1),
                    action,
                    wait: pane_wait(Some("NEVER"), 1),
                    capture: Some(CaptureRender::Text),
                    scale: None,
                },
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
            backend
                .dispatch(crate::Msg::CaptureWaitTick)
                .expect("dispatch tick");
            let timed_out = unconfirmed
                .try_recv()
                .expect("unconfirmed send-mouse times out");
            assert_eq!(timed_out.code, Some(ControlErrorCode::Timeout));
            assert!(timed_out.data.is_none(), "{timed_out:?}");
            assert!(
                timed_out
                    .error
                    .as_deref()
                    .unwrap_or("")
                    .contains("did not confirm send-mouse"),
                "{timed_out:?}"
            );
            assert!(backend.state().capture_waits_are_empty());

            // An older server without Capability::SendMouse is refused cleanly with no fallback.
            let (old_client, old_outbound) = SessionClient::test_channel();
            let old_client = old_client.with_capabilities(
                crate::session::protocol::Capabilities::current()
                    .without(crate::session::protocol::Capability::SendMouse),
            );
            backend.state_mut().current_mut().session_client = Some(old_client);
            let refused = ask(
                &mut backend,
                ControlCommand::SendMouse {
                    target: Some(1),
                    action,
                    wait: None,
                    capture: None,
                    scale: None,
                },
            )
            .try_recv()
            .expect("old-server refusal is immediate");
            assert_eq!(refused.code, Some(ControlErrorCode::Unsupported));
            assert!(
                refused
                    .error
                    .as_deref()
                    .unwrap_or("")
                    .contains("needs rozi >="),
                "{refused:?}"
            );
            let old_sent: Vec<_> = old_outbound
                .try_iter()
                .filter(|message| {
                    !matches!(
                        message,
                        ClientOutbound::PresentationInterest(_)
                            | ClientOutbound::PresentationAcks(_)
                            | ClientOutbound::Control(ClientMessage::ReportPresence { .. })
                    )
                })
                .collect();
            assert!(old_sent.is_empty(), "{old_sent:?}");
        });
    }

    #[test]
    fn a_ui_send_settle_counts_quiet_only_from_its_mark() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            let outbound = attach_test_session(&mut backend);
            feed(&mut backend, b"$ ");
            let response = ask(
                &mut backend,
                ControlCommand::SendText {
                    target: Some(1),
                    text: "go\r".into(),
                    wait: Some(crate::control::PaneWait {
                        text: None,
                        settle_ms: Some(40),
                        timeout_ms: 5_000,
                    }),
                    capture: None,
                    scale: None,
                },
            );
            let token = outbound
                .try_iter()
                .find_map(|sent| match sent {
                    ClientOutbound::Control(ClientMessage::MarkedInput { token, .. }) => {
                        Some(token)
                    }
                    _ => None,
                })
                .expect("the input carries its own mark");

            // The mark is slow to come back: longer than the whole settle period.
            std::thread::sleep(std::time::Duration::from_millis(80));
            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::SessionInputMarked { epoch, token })
                .expect("dispatch the mark");
            assert!(
                response.try_recv().is_err(),
                "nothing was watched before the mark, so none of it is quiet"
            );

            std::thread::sleep(std::time::Duration::from_millis(60));
            backend
                .dispatch(crate::Msg::CaptureWaitTick)
                .expect("dispatch tick");
            let answer = response
                .try_recv()
                .expect("the quiet after the mark answers");
            assert!(answer.ok, "{answer:?}");
        });
    }

    #[test]
    fn ui_send_waits_queued_behind_a_starting_pane_share_the_mark_on_its_first_write() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            let outbound = attach_test_session(&mut backend);
            {
                let pane = &mut backend.state_mut().current_mut().workspaces[0].panes[0];
                pane.pty_generation = 4;
                pane.terminal.status = ManagedTerminalStatus::Starting;
            }
            let send = |text: &str, wait: &str| ControlCommand::SendText {
                target: Some(1),
                text: text.into(),
                wait: pane_wait(Some(wait), 5_000),
                capture: None,
                scale: None,
            };
            let first = ask(&mut backend, send("one\r", "ONE"));
            let second = ask(&mut backend, send("two\r", "TWO"));
            assert!(
                !outbound.try_iter().any(|message| matches!(
                    message,
                    ClientOutbound::PaneInput { .. }
                        | ClientOutbound::Control(ClientMessage::MarkedInput { .. })
                )),
                "input waits for the PTY"
            );

            let epoch = backend.state().runtime_epoch;
            backend
                .dispatch(crate::Msg::SessionSpawnResult {
                    epoch,
                    pane_id: 1,
                    local: false,
                    generation: 4,
                    pid: Some(11),
                    ok: true,
                    error: None,
                })
                .expect("dispatch spawn result");
            let sent: Vec<_> = outbound
                .try_iter()
                .filter(|message| {
                    !matches!(
                        message,
                        ClientOutbound::PresentationInterest(_)
                            | ClientOutbound::PresentationAcks(_)
                            | ClientOutbound::Control(ClientMessage::ReportPresence { .. })
                    )
                })
                .collect();
            let [
                ClientOutbound::Control(ClientMessage::MarkedInput {
                    pane_id: 1,
                    generation: 4,
                    bytes,
                    token,
                    ..
                }),
            ] = sent.as_slice()
            else {
                panic!("the queue goes out as one marked write, got {sent:?}");
            };
            assert_eq!(bytes, b"one\rtwo\r");

            backend
                .dispatch(crate::Msg::SessionInputMarked {
                    epoch,
                    token: *token,
                })
                .expect("dispatch the mark");
            let generation = backend.state().current().workspaces[0].panes[0].pty_generation;
            backend
                .dispatch(crate::Msg::SessionOutput {
                    media: None,
                    metadata: crate::session::protocol::OutputMetadata::default(),
                    epoch,
                    pane_id: 1,
                    local: false,
                    generation,
                    bytes: b"ONE\r\nTWO\r\n".to_vec(),
                })
                .expect("dispatch pane output");
            assert!(first.try_recv().expect("first answered").ok);
            assert!(second.try_recv().expect("second answered").ok);
        });
    }

    #[test]
    fn a_ui_capture_wait_times_out_with_the_screen_it_had() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            feed(&mut backend, b"still working");
            let response = ask(
                &mut backend,
                ControlCommand::CapturePane {
                    target: Some(1),
                    scrollback: None,
                    render: CaptureRender::Text,
                    scale: None,
                    image_pixels: false,
                    wait: pane_wait(Some("done"), 20),
                },
            );
            assert!(response.try_recv().is_err());
            std::thread::sleep(std::time::Duration::from_millis(30));
            backend
                .dispatch(crate::Msg::CaptureWaitTick)
                .expect("dispatch tick");
            let answer = response.try_recv().expect("the deadline answers");
            assert_eq!(answer.code, Some(ControlErrorCode::Timeout));
            assert!(captured_text(&answer).contains("still working"));
        });
    }

    #[test]
    fn a_ui_wait_ends_when_its_pane_exits() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            let response = ask(
                &mut backend,
                ControlCommand::CapturePane {
                    target: Some(1),
                    scrollback: None,
                    render: CaptureRender::Text,
                    scale: None,
                    image_pixels: false,
                    wait: pane_wait(Some("done"), 5_000),
                },
            );
            feed(&mut backend, b"crashed");
            let epoch = backend.state().runtime_epoch;
            let generation = backend.state().current().workspaces[0].panes[0].pty_generation;
            backend
                .dispatch(crate::Msg::SessionExited {
                    epoch,
                    pane_id: 1,
                    local: false,
                    generation,
                    code: 1,
                })
                .expect("dispatch exit");
            let answer = response.try_recv().expect("the exit answers");
            assert_eq!(answer.code, Some(ControlErrorCode::PaneNotRunning));
            assert!(captured_text(&answer).contains("crashed"));
        });
    }

    #[test]
    fn a_ui_send_mouse_wait_does_not_capture_when_pane_exits_before_confirmation() {
        crate::test_support::on_large_stack(|| {
            let mut backend = settled_backend();
            let outbound = attach_test_session(&mut backend);
            backend.state_mut().config.pane.hold_on_exit = true;
            feed(&mut backend, b"BEFORE-EXIT\r\n");

            let action = crate::control::MouseAction::Click {
                position: crate::control::MousePoint { x: 4, y: 2 },
                button: crate::control::MouseButton::Left,
                count: 1,
                modifiers: crate::control::MouseModifiers::default(),
            };
            let response = ask(
                &mut backend,
                ControlCommand::SendMouse {
                    target: Some(1),
                    action,
                    wait: pane_wait(Some("CLICKED"), 5_000),
                    capture: Some(CaptureRender::Text),
                    scale: None,
                },
            );
            let request_id = outbound
                .try_iter()
                .find_map(|message| match message {
                    ClientOutbound::Control(ClientMessage::SendMouse { request_id, .. }) => {
                        Some(request_id)
                    }
                    _ => None,
                })
                .expect("forwarded SendMouse");

            // Pane exits before SendMouseResult: keep waiting for the authoritative server reply
            // rather than dropping the wait or returning a misleading post-input capture.
            let epoch = backend.state().runtime_epoch;
            let generation = backend.state().current().workspaces[0].panes[0].pty_generation;
            backend
                .dispatch(crate::Msg::SessionExited {
                    epoch,
                    pane_id: 1,
                    local: false,
                    generation,
                    code: 0,
                })
                .expect("dispatch exit");
            assert!(
                response.try_recv().is_err(),
                "unconfirmed send-mouse must wait for SendMouseResult instead of capturing on exit"
            );
            assert!(!backend.state().capture_waits_are_empty());

            backend
                .dispatch(crate::Msg::SessionSendMouseResult {
                    epoch,
                    request_id,
                    response: ControlResponse::error_with(
                        ControlErrorCode::PaneNotRunning,
                        "pane 1 PTY is not running",
                    ),
                })
                .expect("dispatch authoritative SendMouseResult");
            let answer = response
                .try_recv()
                .expect("authoritative SendMouseResult answers the caller");
            assert!(!answer.ok, "{answer:?}");
            assert_eq!(answer.code, Some(ControlErrorCode::PaneNotRunning));
            assert!(answer.data.is_none(), "{answer:?}");
            assert!(backend.state().capture_waits_are_empty());

            // If the pane exits and SendMouseResult never arrives, the deadline fails without
            // capture data too.
            let mut backend = settled_backend();
            attach_test_session(&mut backend);
            backend.state_mut().config.pane.hold_on_exit = true;
            feed(&mut backend, b"BEFORE-TIMEOUT\r\n");
            let unconfirmed = ask(
                &mut backend,
                ControlCommand::SendMouse {
                    target: Some(1),
                    action,
                    wait: pane_wait(Some("CLICKED"), 40),
                    capture: Some(CaptureRender::Text),
                    scale: None,
                },
            );
            let epoch = backend.state().runtime_epoch;
            let generation = backend.state().current().workspaces[0].panes[0].pty_generation;
            backend
                .dispatch(crate::Msg::SessionExited {
                    epoch,
                    pane_id: 1,
                    local: false,
                    generation,
                    code: 1,
                })
                .expect("dispatch exit");
            assert!(unconfirmed.try_recv().is_err());
            std::thread::sleep(std::time::Duration::from_millis(55));
            backend
                .dispatch(crate::Msg::CaptureWaitTick)
                .expect("dispatch tick");
            let timed_out = unconfirmed
                .try_recv()
                .expect("unconfirmed send-mouse times out without capture");
            assert_eq!(timed_out.code, Some(ControlErrorCode::Timeout));
            assert!(timed_out.data.is_none(), "{timed_out:?}");
            assert!(backend.state().capture_waits_are_empty());
        });
    }
}
