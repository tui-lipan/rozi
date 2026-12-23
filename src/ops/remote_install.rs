//! Installing rozi on a host, on the card it was accepted on. See
//! [`crate::session::remote::ensure_remote_binary_in_ui`] for the work.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::session::remote::{InstallPlan, InstallStep, RemoteTarget};
use crate::state::{TaskCard, TaskEnd, TaskEndKind, TaskStep};

/// The user chose **Install** on offer `session`.
pub(crate) fn card(session: String, question: &str, plan: InstallPlan) -> TaskCard {
    let steps = plan
        .steps()
        .map(|step| match step {
            InstallStep::Download => TaskStep {
                name: "Download",
                working: "Downloading…",
            },
            InstallStep::Copy => TaskStep {
                name: "Copy",
                working: "Copying…",
            },
            InstallStep::Check => TaskStep {
                name: "Check that it runs",
                working: "Checking…",
            },
        })
        .collect();
    TaskCard::new(
        session,
        "Installing rozi",
        question,
        &["Host", "Destination", "Version"],
        steps,
    )
}

/// An install is over. `connect_epoch` is the connection it was for; without one, an attach or a
/// restore was waiting for it and reports its own outcome.
pub(crate) fn finished(
    ctx: &mut Context<AppRoot>,
    session: &str,
    target: &RemoteTarget,
    connect_epoch: Option<u64>,
    result: std::result::Result<(), String>,
) -> Update {
    let Some(epoch) = connect_epoch else {
        return super::task_card::dismiss(ctx, session);
    };
    let host = ctx.state.task_card.as_ref().map_or("", TaskCard::host);
    match result {
        // Out of sight, the connection it was for says enough by succeeding.
        Ok(()) => {
            let end = TaskEnd {
                title: "rozi installed",
                kind: TaskEndKind::Worked {
                    at: ctx.effect_phase(),
                },
                message: format!("{host} is ready for sessions"),
                hint: None,
            };
            super::task_card::end(ctx, session, end).unwrap_or_else(Update::full)
        }
        Err(reason) => {
            // Nobody waits for a connection that was called off, nor for what became of it.
            if !ctx.state.remote.tell_failure(epoch) {
                return super::task_card::dismiss(ctx, session);
            }
            let end = TaskEnd {
                title: "Could not install rozi",
                kind: TaskEndKind::Failed,
                // The title says the first part already.
                message: reason
                    .strip_prefix("remote install failed: ")
                    .unwrap_or(&reason)
                    .to_string(),
                hint: None,
            };
            super::task_card::end(ctx, session, end).unwrap_or_else(|| {
                crate::pane::pty_events::notify_error(
                    ctx,
                    format!("Could not install rozi on {}", target.display_label()),
                    crate::pane::pty_events::ToastBody::verbatim(reason),
                );
                Update::full()
            })
        }
    }
}
