//! Telling the session whether the person is at this client. See [`crate::session::presence`].

use std::time::{Duration, Instant};

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::msg::Msg;
use crate::session::protocol::AgentRef;
use crate::state::State;

/// The least time between two reports of activity.
const REPORT_GAP: Duration = Duration::from_secs(1);

/// The person did something here.
pub(crate) fn acted(state: &mut State) {
    if state.last_act.get().elapsed() < REPORT_GAP {
        return;
    }
    state.last_act.set(Instant::now());
    report(state, Vec::new());
}

/// The person did something in a pane that shows `waiting`: agents that wait for them or failed.
pub(crate) fn looked_at(state: &mut State, waiting: Vec<AgentRef>) {
    if waiting.is_empty() || state.current().is_read_only() {
        return acted(state);
    }
    let told =
        |(at, agents): &(Instant, Vec<AgentRef>)| at.elapsed() < REPORT_GAP && *agents == waiting;
    if state.last_look.as_ref().is_some_and(told) {
        return;
    }
    let now = Instant::now();
    state.last_act.set(now);
    state.last_look = Some((now, waiting.clone()));
    report(state, waiting);
}

/// Tells of a pointer that moves over a pane, which nothing else has to know.
pub(crate) fn on_mouse_move(ctx: &Context<AppRoot>) -> impl Fn() + 'static {
    let last_act = ctx.state.last_act.clone();
    let link = ctx.link().clone();
    move || {
        if last_act.get().elapsed() >= REPORT_GAP {
            link.send(Msg::PersonActed);
        }
    }
}

/// Reports what the session on screen does not know: a new connection knows nothing yet.
pub(crate) fn sync(state: &mut State) {
    if state.current().session_client.is_some()
        && state.current().reported_focus != Some(state.known_focus())
    {
        report(state, Vec::new());
    }
}

fn report(state: &mut State, looked_at: Vec<AgentRef>) {
    let focused = state.known_focus();
    let idle = state.last_act.get().elapsed();
    let attachment = state.current_mut();
    if let Some(client) = &attachment.session_client {
        client.report_presence(focused, idle, looked_at);
        attachment.reported_focus = Some(focused);
    }
}
