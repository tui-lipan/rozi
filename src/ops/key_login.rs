//! Key login on the card it was accepted on. See [`crate::session::remote::key_login`] for the work.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::session::remote::{KeyLoginOutcome, KeyLoginPlan, KeyLoginStep, RemoteTarget};
use crate::state::{TaskCard, TaskEnd, TaskEndKind, TaskStep};

/// The user chose **Use key** on offer `session`.
pub(crate) fn card(session: String, question: &str, plan: KeyLoginPlan) -> TaskCard {
    let steps = plan
        .steps()
        .map(|step| match step {
            KeyLoginStep::Create => TaskStep {
                name: "Create the key",
                working: "Creating…",
            },
            KeyLoginStep::Authorize => TaskStep {
                name: "Add it to the host",
                working: "Adding…",
            },
            KeyLoginStep::Check => TaskStep {
                name: "Log in with it",
                working: "Checking…",
            },
        })
        .collect();
    TaskCard::new(
        session,
        "Setting up key login",
        question,
        &["Host", "Key"],
        steps,
    )
}

/// It is over. The card says so while it is on screen; a toast does otherwise.
pub(crate) fn finished(
    ctx: &mut Context<AppRoot>,
    session: &str,
    target: &RemoteTarget,
    outcome: KeyLoginOutcome,
) -> Update {
    let ending = ending(ctx, &outcome);
    if let Some(update) = super::task_card::end(ctx, session, ending) {
        return update;
    }
    toast(ctx, target, outcome);
    Update::full()
}

fn ending(ctx: &Context<AppRoot>, outcome: &KeyLoginOutcome) -> TaskEnd {
    let host = ctx.state.task_card.as_ref().map_or("", TaskCard::host);
    let (title, kind, message) = match outcome {
        KeyLoginOutcome::Works => (
            "Key login works",
            TaskEndKind::Worked {
                at: ctx.effect_phase(),
            },
            format!("{host} now logs you in with your key"),
        ),
        KeyLoginOutcome::AsksPassphrase => (
            "SSH key added",
            TaskEndKind::Noted,
            format!("{host} accepts your key from now on"),
        ),
        KeyLoginOutcome::Refused => (
            "The host turned the key down",
            TaskEndKind::Warned,
            "It was added, but the host still asks for a password".to_string(),
        ),
        KeyLoginOutcome::Unchecked(reason) => (
            "SSH key added, but not tested",
            TaskEndKind::Warned,
            reason.clone(),
        ),
        KeyLoginOutcome::Failed(reason) | KeyLoginOutcome::ChoiceNotSaved(reason) => (
            "Could not set up key login",
            TaskEndKind::Failed,
            reason.clone(),
        ),
    };
    TaskEnd {
        title,
        kind,
        message,
        // Marked up for a toast; a dialog has no code style.
        hint: outcome.hint().map(|hint| hint.replace('`', "")),
    }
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
