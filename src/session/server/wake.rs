//! What ends the session loop's idle wait, and when the loop must look again on its own.
//!
//! PTY output, browse and media results, and the workers that answer held requests wake the loop
//! through its event queue. Client sockets wake it through a [`ReadinessWatcher`] armed with every
//! connection the next iteration would read or write. Everything else that happens on a clock
//! either contributes a deadline here or is coarse enough for [`SERVER_WOKEN_IDLE_WAIT_MAX`]:
//!
//! - pane runtime polling, title settling and sleep policy use the runtime poll deadline.
//! - program status coalescing, held prompt Enters, agent answers, agent and pane waits, agent request awaits,
//!   recording frames and limits, heartbeats: their own deadlines below.
//! - graphics pacing and media: their own wait handling in the loop.
//! - shared-endpoint handshakes, handoff holds, ephemeral lifetime, snapshots, upload expiry,
//!   agent request quiet windows, deferred foreground replays: whole seconds, within the ceiling.
//!
//! Work that advances without any wake keeps the loop polling, as it always did.

use super::*;

/// Readiness tokens for the listeners. Clients use their [`ClientId`], which starts at 1 and is
/// never reused, so neither collides.
const LISTENER_TOKEN: u64 = u64::MAX;
const SHARED_LISTENER_TOKEN: u64 = u64::MAX - 1;

impl SessionServer {
    pub(super) fn loop_wake(&self) -> LoopWake {
        LoopWake(Arc::clone(&self.events))
    }

    /// Arm `watcher` with every socket the next iteration would serve, and say how the loop may
    /// wait until then.
    pub(super) fn idle_wake(
        &self,
        watcher: Option<&ReadinessWatcher>,
        set: &mut ReadinessSet,
        listener: &IpcListener,
    ) -> IdleWake {
        let Some(watcher) = watcher else {
            return IdleWake::Polled;
        };
        set.clear();
        set.listener(LISTENER_TOKEN, listener);
        if let Some(shared) = self.shares.listener() {
            set.listener(SHARED_LISTENER_TOKEN, shared);
        }
        for client in &self.clients {
            // A closed transport is not read again; watching it would report its hang-up forever.
            if client.transport_closed {
                continue;
            }
            // After a flush, anything still queued is waiting for the socket to drain.
            set.connection(client.id, &client.stream, !client.outbox.is_empty());
        }
        if !watcher.arm(set) || self.polls_unwoken_work() {
            return IdleWake::Polled;
        }
        let now = Instant::now();
        IdleWake::Woken {
            until: self
                .next_deadline()
                .map_or(SERVER_WOKEN_IDLE_WAIT_MAX, |deadline| {
                    deadline.saturating_duration_since(now)
                }),
        }
    }

    /// Work in progress that advances without waking the loop.
    fn polls_unwoken_work(&self) -> bool {
        // A history read steps an agent's viewport and watches the redraw on a short clock.
        !self.agent_history.is_empty()
            // A browse request the worker's full queue refused is offered again each iteration.
            || self.browse_in_flight.values().any(|state| !state.submitted)
            // Attach seeds and resyncs advance in budgeted steps.
            || self
                .clients
                .iter()
                .any(|client| client.seed.is_some() || !client.resync_pending.is_empty())
            // A stopped recording is answered once its writer thread has finished the file.
            || self.recordings_finishing()
    }

    /// The earliest moment a timer needs the loop, if any timer is running.
    fn next_deadline(&self) -> Option<Instant> {
        [
            self.runtime_poll_deadline(),
            self.program_status_deadline(),
            self.held_submit_deadline(),
            self.agent_wait_deadline(),
            self.agent_answer_deadline(),
            self.capture_wait_deadline(),
            self.controller_relays.deadline(),
            self.agent_requests.await_deadline(),
            self.recording_deadline(),
            self.heartbeat_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}
