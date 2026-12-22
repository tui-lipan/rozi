//! Carry the key login offer through on the card it was accepted on. See
//! [`crate::session::remote::key_login`] for the work itself.

use std::time::Duration;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::msg::{HostMsg, Msg};
use crate::session::remote::{KeyLoginOutcome, KeyLoginPlan, KeyLoginStep, RemoteTarget};
use crate::state::KeyLoginCard;

/// How long the card says that it worked before it closes itself: time to read one line, and to
/// see the ripple run.
const SETTLE: Duration = Duration::from_millis(1800);

/// The user chose **Use key** on offer `session`: show the card the offer becomes.
pub(crate) fn start(
    ctx: &mut Context<AppRoot>,
    session: String,
    question: &str,
    plan: KeyLoginPlan,
) {
    ctx.state.key_login = Some(KeyLoginCard::new(session, question, plan));
    ctx.state.commands_dirty = true;
}

/// The card of offer `session`, unless it was put away or another took its place.
fn card<'a>(ctx: &'a mut Context<AppRoot>, session: &str) -> Option<&'a mut KeyLoginCard> {
    ctx.state
        .key_login
        .as_mut()
        .filter(|card| card.session == session)
}

pub(crate) fn advanced(ctx: &mut Context<AppRoot>, session: &str, step: KeyLoginStep) -> Update {
    let Some(card) = card(ctx, session) else {
        return Update::none();
    };
    card.step = step;
    Update::full()
}

/// The work is over. The card says so while it is on screen; a toast does otherwise.
pub(crate) fn finished(
    ctx: &mut Context<AppRoot>,
    session: &str,
    target: &RemoteTarget,
    outcome: KeyLoginOutcome,
) -> Update {
    let covered = ctx.state.askpass.is_some();
    let now = ctx.effect_phase();
    match card(ctx, session) {
        Some(card) if !covered => {
            let works = outcome == KeyLoginOutcome::Works;
            card.worked_at = works.then_some(now);
            card.outcome = Some(outcome);
            if !works {
                return Update::full();
            }
            let session = session.to_string();
            return Update::full_with_command(ctx.link().command_after(
                SETTLE,
                move |link: CommandLink<Msg>| {
                    link.send(Msg::Host(HostMsg::KeyLoginSettled { session }))
                },
            ));
        }
        Some(_) => ctx.state.key_login = None,
        None => {}
    }
    toast(ctx, target, outcome);
    Update::full()
}

/// The card has said long enough that it worked.
pub(crate) fn settled(ctx: &mut Context<AppRoot>, session: &str) -> Update {
    let worked =
        card(ctx, session).is_some_and(|card| card.outcome == Some(KeyLoginOutcome::Works));
    if worked { close(ctx) } else { Update::none() }
}

/// Put the card away. Work that is still going goes on.
pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.key_login.take().is_none() {
        return Update::none();
    }
    ctx.state.commands_dirty = true;
    // An SSH prompt over the card keeps the focus it has.
    if ctx.state.askpass.is_none() {
        crate::update::focus_beneath_ssh_prompts(ctx);
    }
    Update::full()
}

fn toast(ctx: &mut Context<AppRoot>, target: &RemoteTarget, outcome: KeyLoginOutcome) {
    use crate::pane::pty_events::{ToastBody, notify_error, notify_info, notify_warning};
    let label = target.display_label();
    let hint = outcome.hint();
    match outcome {
        KeyLoginOutcome::Works => {
            notify_info(ctx, format!("`{label}` now logs you in with your SSH key"));
        }
        KeyLoginOutcome::AsksPassphrase => {
            notify_info(
                ctx,
                ToastBody::new(format!("Your SSH key was added to `{label}`"))
                    .hint(hint.unwrap_or_default()),
            );
        }
        KeyLoginOutcome::Refused => {
            notify_warning(
                ctx,
                format!("{label} still asks for a password"),
                ToastBody::new("Your SSH key was added, but the host turned it down")
                    .hint(hint.unwrap_or_default()),
            );
        }
        KeyLoginOutcome::Unchecked(reason) => {
            notify_warning(
                ctx,
                format!("SSH key added to {label}, but not tested"),
                ToastBody::verbatim(reason),
            );
        }
        KeyLoginOutcome::Failed(reason) => {
            notify_error(
                ctx,
                format!("Could not set up key login on {label}"),
                ToastBody::verbatim(reason),
            );
        }
        KeyLoginOutcome::ChoiceNotSaved(reason) => {
            notify_warning(ctx, "Choice not saved", ToastBody::verbatim(reason));
        }
    }
}
