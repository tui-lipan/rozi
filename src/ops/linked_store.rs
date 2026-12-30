//! A set of links is private to the client until its owner publishes a named copy.
//! Keep exact references even when a session is unavailable. Neither a file nor
//! a server response may initiate an attachment or select a replacement process.

use std::{io, sync::mpsc::Sender};

use tui_lipan::prelude::{Context, Update};

use crate::AppRoot;
use crate::control::{
    ControlCommand, ControlEnvelope, ControlErrorCode, ControlResponse, LinkedAction,
    LinkedPaneRef, LinkedReport, LinkedTarget, validate_links,
};
use crate::platform::{paths, persist};
use crate::state::{AttachedReply, State};

use super::linked;

const FILE: &str = "linked-panes.json";

fn persist_io<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    {
        crate::test_support::with_persisted_state(f)
    }
    #[cfg(not(test))]
    {
        f()
    }
}

fn restore() -> io::Result<Vec<LinkedPaneRef>> {
    let Some(dir) = paths::state_dir_if_available(&paths::PlatformEnv::from_process()) else {
        return Ok(Vec::new());
    };
    let bytes = match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let links = serde_json::from_slice::<Vec<LinkedPaneRef>>(&bytes)?;
    validate_links(&links).map_err(|why| io::Error::new(io::ErrorKind::InvalidData, why))?;
    Ok(links)
}

pub(crate) fn restore_links(ctx: &mut Context<AppRoot>) {
    if ctx.state.linked.restored {
        return;
    }
    ctx.state.linked.restored = true;
    match persist_io(restore) {
        Ok(links) => ctx.state.linked.links = links,
        Err(error) => {
            crate::pane::pty_events::notify_error(
                ctx,
                "Can't restore linked panes",
                error.to_string(),
            );
        }
    }
}

pub(crate) fn remember(ctx: &mut Context<AppRoot>) {
    let result = persist_io(|| -> io::Result<()> {
        let env = paths::PlatformEnv::from_process();
        if paths::state_dir_if_available(&env).is_none() {
            return Ok(());
        }
        let dir = paths::private_state_dir(&env)?;
        persist::replace_file_itself(
            &dir.join(FILE),
            serde_json::to_vec(&ctx.state.linked.links)?,
        )
    });
    if let Err(error) = result {
        crate::pane::pty_events::notify_error(
            ctx,
            "Can't remember linked panes",
            error.to_string(),
        );
    }
}

fn report(state: &State) -> ControlResponse {
    ControlResponse::ok(LinkedReport {
        links: state.linked.links.clone(),
        visible: Some(state.has_linked_panes()),
        names: None,
    })
}

fn resolve(state: &State, target: LinkedTarget) -> Result<LinkedPaneRef, ControlResponse> {
    let link = match target {
        LinkedTarget::Reference(link) => link,
        LinkedTarget::Pane(id) => {
            let Some(instance) = &state.current().session_instance else {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::SessionNotAttached,
                    "attach to a session first",
                ));
            };
            let Some(pane) = crate::pane::lifecycle::find_pane_in_namespace(state, id, false)
            else {
                return Err(ControlResponse::error_with(
                    ControlErrorCode::PaneNotFound,
                    "pane not found in current session",
                ));
            };
            LinkedPaneRef::from_launch(instance, id, pane.pty_generation, pane.link_launch)
                .ok_or_else(|| {
                    ControlResponse::error_with(
                        ControlErrorCode::Unsupported,
                        "the session has no launch identifier for this pane",
                    )
                })?
        }
    };
    state
        .linked_screen(&link)
        .map_err(|why| ControlResponse::error_with(ControlErrorCode::StaleReference, why))?;
    Ok(link)
}

fn conflict() -> ControlResponse {
    ControlResponse::error_with(
        ControlErrorCode::Conflict,
        "the linked workspace changed or another dialog is open",
    )
}

fn replace(ctx: &mut Context<AppRoot>, links: Vec<LinkedPaneRef>) -> ControlResponse {
    if let Err(why) = validate_links(&links) {
        return ControlResponse::error_with(ControlErrorCode::InvalidArgument, why);
    }
    if !linked::can_open(&ctx.state) {
        return conflict();
    }
    linked::hide(ctx, None);
    ctx.state.linked.links = links;
    remember(ctx);
    let _ = linked::show(ctx);
    report(&ctx.state)
}

pub(super) fn control(ctx: &mut Context<AppRoot>, mut envelope: ControlEnvelope) -> Update {
    let ControlCommand::Linked { operation } = &mut envelope.request.command else {
        unreachable!();
    };
    restore_links(ctx);
    let response = match operation {
        LinkedAction::List => report(&ctx.state),
        LinkedAction::Show
        | LinkedAction::Hide
        | LinkedAction::Add { .. }
        | LinkedAction::Remove { .. }
            if !linked::can_open(&ctx.state) =>
        {
            conflict()
        }
        LinkedAction::Show => {
            let _ = linked::show(ctx);
            report(&ctx.state)
        }
        LinkedAction::Hide => {
            linked::hide(ctx, None);
            report(&ctx.state)
        }
        LinkedAction::Add { target } => match resolve(&ctx.state, target.clone()) {
            Ok(link) => match linked::add(ctx, link) {
                Ok(()) => report(&ctx.state),
                Err(why) => ControlResponse::error_with(ControlErrorCode::InvalidArgument, why),
            },
            Err(response) => response,
        },
        LinkedAction::Remove { reference } => {
            linked::hide(ctx, Some(reference));
            linked::forget(ctx, reference);
            report(&ctx.state)
        }
        LinkedAction::Unknown => ControlResponse::unsupported_command(false),
        LinkedAction::Save { .. }
        | LinkedAction::Load { .. }
        | LinkedAction::Saved
        | LinkedAction::Delete { .. } => {
            if let LinkedAction::Save { links, .. } = operation {
                links.get_or_insert_with(|| ctx.state.linked.links.clone());
            }
            let reply = if matches!(operation, LinkedAction::Load { .. }) {
                AttachedReply::LoadLinks {
                    reply: envelope.reply,
                    workspace: ctx.state.current().active_workspace,
                    before: ctx.state.linked.links.clone(),
                }
            } else {
                AttachedReply::Control(envelope.reply)
            };
            envelope.request.source_pane = None;
            envelope.request.source_session = None;
            super::attached_control::send(ctx, envelope.request, reply);
            return Update::none();
        }
    };
    let _ = envelope.reply.send(response);
    Update::full()
}

/// A slow SSH reply must not clobber edits made while it was in flight.
pub(super) fn loaded(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    reply: Sender<ControlResponse>,
    workspace: usize,
    before: Vec<LinkedPaneRef>,
    response: ControlResponse,
) -> Update {
    let result = if !response.ok {
        response
    } else if epoch != ctx.state.runtime_epoch
        || workspace != ctx.state.current().active_workspace
        || before != ctx.state.linked.links
    {
        conflict()
    } else if let Some(report) = response
        .data
        .and_then(|data| serde_json::from_value::<LinkedReport>(data).ok())
        && !report.links.is_empty()
    {
        replace(ctx, report.links)
    } else {
        ControlResponse::error_with(ControlErrorCode::InvalidResult, "invalid linked workspace")
    };
    let _ = reply.send(result);
    Update::full()
}
