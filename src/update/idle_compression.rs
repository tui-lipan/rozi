//! The client's history compression timer: passive maintenance that never requests a frame.
//!
//! It runs only while a pane has history waiting to be compressed. Output arriving while it is
//! stopped starts it again, from [`arm_if_output_noted`].

use std::time::Instant;

use tui_lipan::prelude::*;

use crate::pane::idle_compression::POLL_INTERVAL;
use crate::{AppRoot, Msg};

pub(super) fn tick(ctx: &mut Context<AppRoot>) -> Update {
    if compress_state(&mut ctx.state) {
        ctx.state.idle_compression_timer = true;
        Update::command_only(ctx.link().command_after(POLL_INTERVAL, |link| {
            link.send(Msg::IdleCompressionTick);
        }))
    } else {
        ctx.state.idle_compression_timer = false;
        Update::none()
    }
}

/// Start the timer if it is stopped and a pane has taken output since the last check.
pub(super) fn arm_if_output_noted(ctx: &mut Context<AppRoot>) {
    if crate::pane::idle_compression::take_client_output_noted()
        && !ctx.state.idle_compression_timer
    {
        ctx.state.idle_compression_timer = true;
        ctx.link().send(Msg::IdleCompressionTick);
    }
}

/// Step compression on every pane under the shared budget. Returns whether any pane still has
/// history waiting.
fn compress_state(state: &mut crate::state::State) -> bool {
    let now = Instant::now();
    let attachments = std::iter::once(&mut state.attachment).chain(state.background.values_mut());
    let mut panes: Vec<_> = attachments
        .flat_map(|attachment| &mut attachment.workspaces)
        .flat_map(|workspace| &mut workspace.panes)
        .chain(&mut state.scratch.panes)
        .chain(state.popup.iter_mut())
        .collect();
    crate::pane::idle_compression::poll(&mut panes, &mut state.idle_compression_cursor, |pane| {
        pane.terminal.poll_idle_compression(now);
    });
    // The budget may end a poll before it reaches every pane, so ask them all.
    panes
        .iter()
        .any(|pane| pane.terminal.idle_compression_pending())
}

#[cfg(test)]
mod tests {
    use tui_lipan::TestBackend;

    use crate::Msg;

    /// An idle client must not wake for compression, and output must start the timer again.
    #[test]
    fn output_starts_the_timer_that_an_idle_client_leaves_off() {
        if !crate::pane::idle_compression::enabled() {
            return;
        }
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(crate::AppRoot::default());
            backend.dispatch(Msg::IdleCompressionTick).unwrap();
            assert!(!backend.state().idle_compression_timer);

            let epoch = backend.state().runtime_epoch;
            let pane_id = backend.state().current().focused_pane.unwrap();
            let generation = 1;
            let pane = crate::pane::lifecycle::find_pane_mut(backend.state_mut(), pane_id).unwrap();
            pane.pty_generation = generation;
            pane.terminal.bind_session(pane_id, generation);
            backend
                .dispatch(Msg::SessionOutput {
                    media: None,
                    metadata: Default::default(),
                    epoch,
                    pane_id,
                    local: false,
                    generation,
                    bytes: b"output".to_vec(),
                })
                .unwrap();
            assert!(backend.state().idle_compression_timer);
        });
    }
}
