//! Keep a dialog up while the answer it was given is carried out. See [`TaskCard`].
//!
//! The work itself runs on a thread that reports under the name of the question it came from. What
//! an end means is up to whoever started it: they word it for [`end`], and tell it another way when
//! the card is not there to.

use std::time::Duration;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::msg::{HostMsg, Msg};
use crate::state::{AskpassPrompt, TaskCard, TaskEnd};

/// How long the card says that it worked before it closes itself: time to read one line, and to
/// see the light run.
const SETTLE: Duration = Duration::from_millis(1800);

/// Show `card` in place of the question it came from.
pub(crate) fn start(ctx: &mut Context<AppRoot>, mut card: TaskCard) {
    if let Some(earlier) = ctx.state.task_card.take() {
        card.held = earlier.held;
    }
    ctx.state.task_card = Some(card);
    ctx.state.commands_dirty = true;
}

/// The card of question `session`, unless it was put away or another took its place.
fn card<'a>(ctx: &'a mut Context<AppRoot>, session: &str) -> Option<&'a mut TaskCard> {
    ctx.state
        .task_card
        .as_mut()
        .filter(|card| card.session == session)
}

pub(crate) fn advanced(ctx: &mut Context<AppRoot>, session: &str, step: usize) -> Update {
    let Some(card) = card(ctx, session) else {
        return Update::none();
    };
    card.step = step;
    card.progress = None;
    Update::full()
}

pub(crate) fn progressed(
    ctx: &mut Context<AppRoot>,
    session: &str,
    done: u64,
    total: u64,
) -> Update {
    let Some(card) = card(ctx, session) else {
        return Update::none();
    };
    card.progress = Some((done, total));
    Update::full()
}

/// The work of question `session` is over. `None` when the card is not on screen to say so.
pub(crate) fn end(ctx: &mut Context<AppRoot>, session: &str, end: TaskEnd) -> Option<Update> {
    let covered = ctx.state.askpass.is_some();
    let card = card(ctx, session)?;
    if covered {
        close(ctx);
        return None;
    }
    card.end = Some(end);
    if !card.worked() {
        return Some(Update::full());
    }
    let session = session.to_string();
    Some(Update::full_with_command(
        ctx.link()
            .command_after(SETTLE, move |link: CommandLink<Msg>| {
                link.send(Msg::Host(HostMsg::TaskSettled { session }))
            }),
    ))
}

/// The card has said long enough that it worked.
pub(crate) fn settled(ctx: &mut Context<AppRoot>, session: &str) -> Update {
    if card(ctx, session).is_some_and(|card| card.worked()) {
        close(ctx)
    } else {
        Update::none()
    }
}

/// Close a card that only has good news left, for something that is about to take the screen.
pub(crate) fn make_way(ctx: &mut Context<AppRoot>) {
    if ctx.state.task_card.as_ref().is_some_and(TaskCard::worked) {
        close(ctx);
    }
}

/// Close the card of question `session`, whose end is told elsewhere.
pub(crate) fn dismiss(ctx: &mut Context<AppRoot>, session: &str) -> Update {
    if card(ctx, session).is_some() {
        close(ctx)
    } else {
        Update::none()
    }
}

/// Put the card away. Work that is still going goes on.
pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    let Some(card) = ctx.state.task_card.take() else {
        return Update::none();
    };
    ctx.state.commands_dirty = true;
    for offer in card.held {
        let _ = crate::update::askpass_prompt(ctx, offer);
    }
    // An SSH prompt over the card, or an offer that waited for it, has the focus.
    if ctx.state.askpass.is_none() {
        crate::update::focus_beneath_ssh_prompts(ctx);
    }
    Update::full()
}

/// Keep `offer` until the card closes, or give it back when there is none.
pub(crate) fn hold(ctx: &mut Context<AppRoot>, offer: AskpassPrompt) -> Option<AskpassPrompt> {
    match ctx.state.task_card.as_mut() {
        Some(card) => {
            card.held.push_back(offer);
            None
        }
        None => Some(offer),
    }
}
