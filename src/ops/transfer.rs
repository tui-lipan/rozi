//! Pick a running session and workspace. The source server coordinates the move.
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::control::{ControlCommand, ControlRequest, ControlResponse, TransferResult};
use crate::pane::pty_events::{notify_error, notify_info};
use crate::session::discovery::{
    DiscoveredSessionStatus, discover_sessions_excluding, valid_session_name,
};
use crate::state::{AttachedReply, PendingAgentJump, TransferPicker};
use crate::update::transfer::Msg;

pub(crate) const KEY: &str = "rozi-pane-transfer";

pub(crate) fn open(ctx: &mut Context<AppRoot>) -> Update {
    let Some((id, false)) = ctx.state.focused_pane_target() else {
        return Update::none();
    };
    let Some(pane) = crate::pane::lifecycle::find_pane_in_namespace(&ctx.state, id, false)
        .filter(|pane| !pane.closing)
    else {
        return Update::none();
    };
    let Some(instance) = ctx.state.current().session_instance.clone() else {
        return Update::none();
    };
    let Some(source) = crate::control::LinkedPaneRef::from_launch(
        &instance,
        id,
        pane.pty_generation,
        pane.link_launch,
    ) else {
        notify_info(ctx, "Wait for the pane to finish starting before moving it");
        return Update::full();
    };
    let current = ctx.state.local_current_session_name().map(str::to_owned);
    ctx.state.transfer = Some(TransferPicker {
        source: source.clone(),
        sessions: None,
        query: String::new(),
        destination: None,
        follow: false,
        creating: false,
    });
    crate::ops::focus::focus_key(ctx, KEY);
    Update::full_with_command(ctx.link().command(move |link| {
        let sessions = discover_sessions_excluding(current.as_deref())
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|row| match row.status {
                        DiscoveredSessionStatus::Running { panes, .. }
                            if !row.ephemeral && valid_session_name(&row.name) =>
                        {
                            Some((row.name, panes))
                        }
                        _ => None,
                    })
                    .collect()
            })
            .map_err(|error| error.to_string());
        link.send(crate::Msg::Transfer(Msg::Sessions(source, sessions)));
    }))
}

pub(crate) fn create(ctx: &mut Context<AppRoot>) -> Update {
    let Some(picker) = ctx.state.transfer.as_mut() else {
        return Update::none();
    };
    let name = picker.query.trim().to_owned();
    if !valid_session_name(&name) {
        notify_info(ctx, "Type a new session name first");
        return Update::full();
    }
    picker.creating = true;
    let source = picker.source.clone();
    let resurrect = ctx.state.config.session.resurrect;
    Update::full_with_command(ctx.link().command(move |link| {
        // Never start fresh over a saved session. Only an explicit creation starts a server.
        let result = if crate::session::server::list_snapshot_summaries_by_recency()
            .iter()
            .any(|snapshot| snapshot.session == name)
        {
            Err(format!("Open the saved session `{name}` first"))
        } else {
            crate::session::server::start_detached_session(&name, resurrect, false, None)
                .map(|()| name)
                .map_err(|error| error.to_string())
        };
        link.send(crate::Msg::Transfer(Msg::Created(source, result)));
    }))
}

pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.transfer = None;
    crate::ops::focus::request_current_pane_focus(ctx);
    Update::full()
}

pub(crate) fn submit(ctx: &mut Context<AppRoot>, workspace: usize) -> Update {
    let Some(TransferPicker {
        source,
        destination: Some(session),
        follow,
        ..
    }) = ctx.state.transfer.take()
    else {
        return Update::none();
    };
    crate::ops::focus::request_current_pane_focus(ctx);
    if ctx.state.current().session_instance.as_ref() != Some(&source.session_instance) {
        notify_error(ctx, "Move cancelled", "The source session changed");
        return Update::full();
    }
    crate::ops::session::flush_layout_commit(ctx);
    crate::ops::attached_control::send(
        ctx,
        ControlRequest {
            command: ControlCommand::TransferPane {
                target: source.pane_id,
                reference: Some(source),
                session: session.clone(),
                workspace,
            },
            source_pane: None,
            source_session: None,
            extension: None,
            caller_context: None,
            credential: None,
        },
        AttachedReply::Transfer { session, follow },
    );
    Update::full()
}

pub(crate) fn answered(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    session: String,
    follow: bool,
    response: ControlResponse,
) -> Update {
    if !response.ok {
        notify_error(
            ctx,
            "Move failed",
            response
                .error
                .unwrap_or_else(|| "Session refused the move".into()),
        );
        return Update::full();
    }
    if follow
        && ctx.state.runtime_epoch == epoch
        && !ctx.state.has_modal_overlay()
        && let Some(result) = response
            .data
            .and_then(|data| serde_json::from_value::<TransferResult>(data).ok())
    {
        ctx.state.pending_agent_jump = Some(PendingAgentJump {
            target: None,
            session: session.clone(),
            pane: result.pane.pane_id,
            row: None,
            exact: Some(result.pane),
        });
        let update = crate::ops::session::attach_session_by_name(ctx, session, None, None, false);
        crate::ops::agents::land_on_pending_agent(ctx);
        return update;
    }
    notify_info(ctx, format!("Moved pane to `{session}`"));
    Update::full()
}
