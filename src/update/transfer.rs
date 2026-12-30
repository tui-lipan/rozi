use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::control::LinkedPaneRef as PaneRef;
use crate::ops::transfer;

#[derive(Clone, Debug)]
pub enum Msg {
    Close,
    Sessions(PaneRef, std::result::Result<Vec<(String, usize)>, String>),
    Query(String),
    New,
    Created(PaneRef, std::result::Result<String, String>),
    Choose(String),
    Follow,
    Move(usize),
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, msg: Msg) -> Update {
    let Some(picker) = ctx.state.transfer.as_mut() else {
        return Update::none();
    };
    match msg {
        Msg::Close => return transfer::close(ctx),
        Msg::Sessions(source, result) if source == picker.source => match result {
            Ok(rows) => picker.sessions = Some(rows),
            Err(error) => {
                crate::pane::pty_events::notify_error(ctx, "Finding sessions", error);
                return transfer::close(ctx);
            }
        },
        Msg::Created(source, result) if source == picker.source && picker.creating => {
            picker.creating = false;
            match result {
                Ok(name) => picker.destination = Some(name),
                Err(error) => {
                    crate::pane::pty_events::notify_error(ctx, "Starting session", error);
                }
            }
        }
        Msg::Query(query) => picker.query = query,
        Msg::New if !picker.creating => return transfer::create(ctx),
        Msg::Choose(name) if !picker.creating && picker.destination.is_none() => {
            picker.destination = Some(name)
        }
        Msg::Follow => picker.follow = !picker.follow,
        Msg::Move(workspace) => return transfer::submit(ctx, workspace),
        _ => return Update::none(),
    }
    Update::full()
}
