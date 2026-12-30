//! Pane runtime-state computation (cross-platform plan Phase 6/7).
//!
//! [`SessionServer::sync_pane_runtime`] is the single call site the rest of `session::server`
//! should use: it re-derives a pane's [`protocol::PaneRuntimeState`] from its current
//! `TerminalScreen` semantic state plus the [`ProcessInspector`] fallback, and - only when
//! something actually changed - stores the new value and broadcasts
//! [`ServerMessage::PaneRuntimeChanged`].

use super::*;
use crate::platform::process::{
    AgentProcessSet, ForegroundJob, ForegroundLaunch, ForegroundProcess, LazyProcessScan,
    PlatformProcessInspector, ProcessInspector, ProcessScan, ProcessTopology,
};
use std::time::{SystemTime, UNIX_EPOCH};
use tui_lipan::TerminalWorkingDirectory;

use crate::agent_detection::AgentCatalog;
use crate::session::protocol::{
    DetectedAgent, PANE_STATUS_MAX_LEN, PANE_STATUS_REASON_MAX_LEN, PaneCommandPhase,
    PaneCwdSource, PaneRuntimeState, PaneStatus,
};

const RUNTIME_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// How often the process sweep re-runs even when the foreground program and command phase are
/// unchanged, so a wrapped process that appears inside an unchanged foreground (a package runner
/// launching an agent, say) is still noticed. Walking the process table is far too expensive to do
/// on every [`RUNTIME_POLL_INTERVAL`]; see `AgentScratch::probe`.
///
/// This paces *who* the agent is, never what it is doing: [`read_agent_state`] runs every poll, so
/// a run's elapsed clock starts within [`RUNTIME_POLL_INTERVAL`] of the screen saying so.
pub(super) const AGENT_DETECT_REFRESH: Duration = Duration::from_secs(2);

/// How often a pane re-reads its project root and branch from disk. Both change without the cwd
/// moving — `git checkout` swaps the branch under a stationary shell, `git init` turns a plain
/// directory into a project — so neither can hang off the cwd-changed guard the way `display_path`
/// does. A read is an ancestor walk of `.git` probes plus one small file, cheap enough at this rate
/// that it is not worth a finer trigger.
pub(super) const GIT_REFRESH: Duration = Duration::from_secs(2);

/// How long a louder reading survives evidence that says the pane has gone quiet.
///
/// Two different things make a settled pane look like a flapping one, and neither is a state
/// change. An agent asking for attention may *blink* the fact: Grok alternates `⚠ Action Required`
/// into its terminal title and out again on a ~1.1 s cycle while it waits, which read literally is
/// not an agent that needs you and then does not - it is one agent, waiting, drawing a flashing
/// sign. And an agent that is working redraws its status line constantly, so a poll can land in the
/// gap between the erase and the rewrite and see a screen with no spinner and no interrupt hint on
/// it. Codex and Cursor both do this often enough to catch within a minute of sampling.
///
/// Either way one frame is not evidence that a run ended, and treating it as evidence is expensive:
/// the run clock restarts from zero and the "finished" pulse arms, both of which a person sees.
///
/// Long enough to bridge the dark half of a blink several times over, short enough that answering a
/// prompt still clears within a beat. The cost is one-directional by design: a run that really has
/// stopped reports it a moment late, which is worth far more than a state that oscillates.
pub(super) const STATE_SETTLE_GRACE: Duration = Duration::from_secs(2);

/// How long a held agent state survives with no confirming evidence.
///
/// Generous on purpose: this is a backstop for a pane whose agent the scraper permanently lost
/// track of, not a limit on how long a run may take. A run that actually ends is caught as soon as
/// the agent draws a prompt again, because that is positive idle evidence rather than silence.
pub(super) const AGENT_HOLD_MAX: Duration = Duration::from_secs(15 * 60);

/// How long an agent that waited for replies gets to carry on after the last one, before its
/// finish becomes news. An agent's program takes a moment to hand it what a background command
/// printed.
pub(super) const HELD_FINISH_GRACE: Duration = Duration::from_secs(10);

pub(super) fn integration_error_code(code: &str) -> crate::control::ControlErrorCode {
    match code {
        "conflict" => crate::control::ControlErrorCode::Conflict,
        "invalid-argument" => crate::control::ControlErrorCode::InvalidArgument,
        "not-permitted" => crate::control::ControlErrorCode::NotPermitted,
        "pane-not-found" => crate::control::ControlErrorCode::PaneNotFound,
        "stale-generation" => crate::control::ControlErrorCode::StaleReference,
        _ => crate::control::ControlErrorCode::RequestFailed,
    }
}

impl AgentScratch {
    /// The clock a read of this pane's screen checks usage-limit notices against.
    pub(super) fn limit_clock(&self) -> crate::agent_detection::LimitClock<'_> {
        crate::agent_detection::LimitClock::with_sighting(self.usage_limit.as_ref())
    }

    /// Remember the usage-limit notice `observed` found, and return when it lifts if it still
    /// decided this read: until then, the same screen text says the same thing. A notice the read
    /// already found lifted decided nothing, so a read of the same text stays good.
    ///
    /// Whether it decided the read comes from the observation, not a second look at the clock: the
    /// reset can pass between the two, and a blocked read cached with no deadline never lifts.
    fn note_usage_limit(
        &mut self,
        observed: &crate::agent_detection::AgentObservation,
    ) -> Option<SystemTime> {
        let notice = observed.usage_limit.as_ref();
        self.usage_limit = notice.map(|notice| notice.sighting.clone());
        let decided = observed
            .blocker
            .as_deref()
            .is_some_and(protocol::AgentBlocker::is_usage_limit);
        notice
            .filter(|_| decided)
            .and_then(|notice| notice.lifts_at)
    }

    pub(super) fn sync_references(&mut self, runtime: &PaneRuntimeState) {
        // Only the row change that made a carry hands it on; see `replace_pane_rows`.
        self.carried.clear();
        let relaunched = self.reference_launch != runtime.agent_launch;
        let blocker = runtime
            .detected_agent
            .as_ref()
            .and_then(|detected| detected.blocker.as_ref())
            .filter(|blocker| blocker.stops_startup());
        self.sync_startup_blocker(blocker, relaunched);
        if relaunched {
            // A confirmed screen launch renews only the pane-level detected occupant. Claims and
            // published rows have independent identities that survive screen process changes.
            if runtime.integration.is_none() && runtime.detected_agent.is_some() {
                self.references.remove(&None);
            }
            self.reference_launch = runtime.agent_launch;
        }
        if let Some(integration) = &runtime.integration
            && !runtime.rows.iter().any(protocol::PublishedRow::is_agent)
        {
            let claim = self.references.remove(&None);
            self.references.clear();
            if let Some(claim) = claim {
                self.references.insert(None, claim);
            }
            self.bind_claim(integration);
            return;
        }
        let occupants = protocol::agent_occupant_identities(runtime);
        if !relaunched {
            self.carry_detected(runtime, &occupants);
        }
        self.references.retain(|slot, tracked| {
            occupants.iter().any(|(candidate_slot, identity)| {
                candidate_slot == slot && *identity == tracked.identity
            })
        });
        for (slot, identity) in occupants {
            if self.references.contains_key(&slot) {
                continue;
            }
            self.next_incarnation = self.next_incarnation.saturating_add(1).max(1);
            self.references.insert(
                slot,
                TrackedAgentReference::new(identity, self.next_incarnation),
            );
        }
        // A claim beside published rows keeps its own reference, so it is the same agent - not a
        // replacement - when the rows are withdrawn and it speaks for the pane alone again.
        if let Some(integration) = &runtime.integration {
            self.bind_claim(integration);
        }
    }

    /// Stamp the startup prompt detection just noticed.
    ///
    /// The poll says the prompt is on screen now, not when it appeared. Input
    /// that already answered this same prompt, read from the screen at the
    /// keystroke, keeps an instant from before that keystroke. A relaunch is a
    /// new prompt even when the question looks the same. Seeing the prompt gone
    /// after it was noticed drops a pending answer. A sync that has not noticed
    /// the prompt yet leaves that answer for the poll which will.
    fn sync_startup_blocker(
        &mut self,
        blocker: Option<&std::sync::Arc<protocol::AgentBlocker>>,
        relaunched: bool,
    ) {
        let Some(blocker) = blocker else {
            // A sync that is not a screen read still carries the last detected
            // blocker. Dropping the pending answer there would forget a keystroke
            // that landed before the poll which notices the prompt. Once a prompt
            // has been noticed and then leaves, the keystroke does not answer the
            // next one.
            if self.startup_blocker.is_some() {
                self.pending_startup_answer = None;
                self.startup_blocker = None;
            }
            return;
        };
        let current = self.startup_blocker.as_ref().map(|(blocker, _)| blocker);
        if !relaunched && current == Some(blocker) {
            return;
        }
        let since = if relaunched {
            self.pending_startup_answer = None;
            Instant::now()
        } else {
            self.pending_startup_answer
                .take()
                .filter(|(answered, _)| answered.as_ref() == blocker.as_ref())
                .map(|(_, since)| since)
                .unwrap_or_else(Instant::now)
        };
        self.startup_blocker = Some((blocker.clone(), since));
    }

    /// Keep the incarnation of an agent a published row took over from screen detection while that
    /// agent still runs: when its row goes away and the detected agent speaks for the pane again,
    /// or when another copy of the publisher lists it under its own key. Without this the agent
    /// would get a new incarnation, and every reference to it would read as a replacement.
    fn carry_detected(
        &mut self,
        runtime: &PaneRuntimeState,
        occupants: &[(Option<protocol::RowKey>, String)],
    ) {
        let Some(detected) = runtime.detected_agent.as_ref() else {
            return;
        };
        let identity = &detected.agent.id;
        let Some(from) = self
            .references
            .iter()
            .find(|(slot, tracked)| {
                tracked.from_detected
                    && tracked.identity == *identity
                    && !occupants.contains(&((*slot).clone(), tracked.identity.clone()))
            })
            .map(|(slot, _)| slot.clone())
        else {
            return;
        };
        let mut targets = occupants.iter().filter(|(slot, candidate)| {
            candidate == identity
                && !self.references.contains_key(slot)
                && slot.as_ref().is_none_or(|key| {
                    runtime
                        .rows
                        .iter()
                        .any(|row| row.has_key(key) && row.active)
                })
        });
        let (Some((to, _)), None) = (targets.next(), targets.next()) else {
            return;
        };
        let to = to.clone();
        let Some(tracked) = self.references.remove(&from) else {
            return;
        };
        // The sessions are settled by `replace_pane_rows`, which still knows the row that left.
        self.carried.push(RowHandoff {
            incarnation: tracked.incarnation,
            from,
            to: to.clone(),
            old_session: None,
            new_session: None,
        });
        self.references.insert(to, tracked);
    }

    /// The conversation a publisher marks on screen can take over the detected process's identity,
    /// with the native session it now names. Background rows beside it are other conversations,
    /// so they never block it; several rows on screen, or none, leave nothing to follow.
    ///
    /// A claim on the pane does not block it either while it is the same agent and the same
    /// conversation: the agent's own OSC 7501 report, or a hook naming the row's session.
    fn handoff_detected_row(
        &mut self,
        runtime: &PaneRuntimeState,
        rows: &[protocol::PublishedRow],
    ) -> Option<RowHandoff> {
        if runtime.rows.iter().any(protocol::PublishedRow::is_agent)
            || self.reference_launch != runtime.agent_launch
        {
            return None;
        }
        let detected = runtime.detected_agent.as_ref()?;
        let mut active = rows.iter().filter(|row| row.is_agent() && row.active);
        let row = active.next()?;
        if active.next().is_some() {
            return None;
        }
        if let Some(integration) = &runtime.integration {
            let confirms = integration.identity.id == detected.agent.id
                && (is_program_report(integration)
                    || integration.native_session.is_some()
                        && integration.native_session.as_deref()
                            == protocol::row_reporting_session(row));
            if !confirms {
                return None;
            }
        }
        let tracked = self.references.get(&None)?;
        if tracked.identity != detected.agent.id {
            return None;
        }
        let mut tracked = self.references.remove(&None)?;
        tracked.from_detected = true;
        let handoff = RowHandoff {
            incarnation: tracked.incarnation,
            from: None,
            to: Some(row.key()),
            old_session: runtime
                .integration
                .as_ref()
                .and_then(|integration| integration.native_session.clone()),
            new_session: row.native_session.clone(),
        };
        self.references.insert(handoff.to.clone(), tracked);
        Some(handoff)
    }

    /// The last agent rows are gone while a claim on the pane - a hook, or the agent's own report -
    /// holds a reference of its own beside them, and the turn it drove on the row ran under the
    /// row's reference. The claim keeps its reference, which clients know it by, and takes over the
    /// row's open run and task freshness: a turn withdrawn while blocked can end without being seen
    /// working again, and the task label stays continuous across the handoff.
    /// Without a claim, [`Self::carry_detected`] hands the row's whole reference back instead.
    fn carry_run_to_claim(&mut self, slot: &protocol::RowKey) {
        let Some(row) = self.references.get(&Some(slot.clone())) else {
            return;
        };
        let (identity, run_open, request_task, task_updated_at_unix_ms) = (
            row.identity.clone(),
            row.run_open,
            row.request_task.clone(),
            row.task_updated_at_unix_ms,
        );
        if let Some(claim) = self.references.get_mut(&None)
            && claim.identity == identity
        {
            claim.run_open |= run_open;
            if let Some(row_task) = request_task {
                let fresher = claim.request_task.as_deref().is_none_or(|claim_task| {
                    row_task.delivered_at_unix_ms >= claim_task.delivered_at_unix_ms
                });
                if fresher {
                    claim.request_task = Some(row_task);
                    claim.task_updated_at_unix_ms = None;
                }
            } else if let Some(row_updated_at) = task_updated_at_unix_ms
                && claim
                    .request_task
                    .as_deref()
                    .is_some_and(|claim_task| row_updated_at >= claim_task.delivered_at_unix_ms)
            {
                claim.request_task = None;
                claim.task_updated_at_unix_ms = None;
            }
        }
    }

    /// Track the pane-level reference an integration claim is bound to. The claim names its own
    /// incarnation, so re-binding the same one keeps the runs it has already finished.
    fn bind_claim(&mut self, integration: &protocol::AgentIntegrationReport) {
        let incarnation = integration.reference.incarnation;
        let identity = integration.identity.id.clone();
        self.next_incarnation = self.next_incarnation.max(incarnation);
        let mut tracked = self
            .references
            .remove(&None)
            .filter(|tracked| tracked.incarnation == incarnation && tracked.identity == identity)
            .unwrap_or_else(|| TrackedAgentReference::new(identity, incarnation));
        tracked.from_detected = false;
        self.references.insert(None, tracked);
    }

    /// Each agent `runtime` holds, under the reference that names it now: what
    /// [`Self::observe`] compares the next runtime against. Taken *before* a runtime changes.
    pub(super) fn agent_states(&self, runtime: &PaneRuntimeState) -> AgentStates {
        protocol::agent_signature(runtime)
            .into_iter()
            .map(|(slot, identity, state)| AgentStateEntry {
                slot,
                identity,
                state,
            })
            .collect()
    }

    /// A request was typed into the agent `reference` names: the run it starts answers another
    /// agent, which [`protocol::AgentRecord::answered`] counts.
    pub(super) fn begin_request_run(&mut self, reference: &protocol::AgentRef) {
        if let Some(tracked) = self.tracked_mut(reference) {
            tracked.request_run = true;
            // Typed into a run that something else started, it does not take that run over.
            tracked.helper |= !tracked.run_open;
        }
    }

    pub(super) fn record_request_task(
        &mut self,
        reference: &protocol::AgentRef,
        task: protocol::AgentTask,
    ) -> bool {
        let Some(tracked) = self.tracked_mut(reference) else {
            return false;
        };
        tracked.request_task = Some(std::sync::Arc::new(task));
        tracked.task_updated_at_unix_ms = None;
        true
    }

    /// A published agent row reported a new task title, superseding any earlier delivered request.
    fn record_published_row_task(&mut self, slot: &protocol::RowKey, updated_at_unix_ms: u64) {
        if let Some(tracked) = self.references.get_mut(&Some(slot.clone())) {
            tracked.request_task = None;
            tracked.task_updated_at_unix_ms = Some(updated_at_unix_ms);
        }
    }

    /// As if the grace after the last reply were over.
    #[cfg(all(test, unix))]
    pub(super) fn forget_awaited(&mut self) {
        for tracked in self.references.values_mut() {
            tracked.awaited_until = None;
        }
    }

    /// Whether a finish of an agent here is not news yet, or would not be if it came now.
    pub(super) fn may_hold_finish(&self, now: Instant, grace: Duration) -> bool {
        self.references
            .values()
            .any(|tracked| tracked.held > 0 || tracked.expects_reply(now, grace))
    }

    /// Take over how many of its own requests each agent waits on, by incarnation, and let go of
    /// the finishes held for one that has stopped waiting for `grace` and still rests. Returns
    /// whether a record changed, and when the next finish is due.
    pub(super) fn sync_awaiting(
        &mut self,
        runtime: &PaneRuntimeState,
        awaiting: impl Fn(u64) -> u32,
        now: Instant,
        grace: Duration,
    ) -> (bool, Option<Instant>) {
        let mut changed = false;
        let mut due: Option<Instant> = None;
        for tracked in self.references.values_mut() {
            let count = awaiting(tracked.incarnation);
            if count != tracked.awaiting {
                if count == 0 {
                    tracked.awaited_until = Some(now);
                }
                tracked.awaiting = count;
                changed = true;
            }
        }
        if self.references.values().any(|tracked| tracked.held > 0) {
            for entry in self.agent_states(runtime) {
                let Some(tracked) = self.references.get_mut(&entry.slot) else {
                    continue;
                };
                // One that works again tells with its next finish, and one that failed or waits
                // for a person has its own news.
                if tracked.held == 0 || tracked.run_open || !entry.state.is_quiescent() {
                    continue;
                }
                if !tracked.expects_reply(now, grace) {
                    tracked.held = 0;
                    // To a person it finished now. This also wakes clients that sleep until an
                    // agent changes, and keeps them quiet for as long as after any other finish.
                    let finished = crate::runtime_metrics::unix_time_millis();
                    tracked.state_changed_at = finished.max(tracked.state_changed_at + 1);
                    self.summary_changed_at = finished.max(self.summary_changed_at + 1);
                    changed = true;
                } else if tracked.awaiting == 0
                    && let Some(at) = tracked.awaited_until
                {
                    due = Some(due.map_or(at + grace, |due| due.min(at + grace)));
                }
            }
        }
        (changed, due)
    }

    /// The request's turn is over. A run it started has been counted by now; if it started none,
    /// the agent's next run is not an answer.
    pub(super) fn end_request_run(&mut self, reference: &protocol::AgentRef) {
        if let Some(tracked) = self.tracked_mut(reference)
            && !tracked.run_open
        {
            tracked.request_run = false;
        }
    }

    /// When the state of the agent `reference` names last changed, or 0 once it is gone.
    pub(super) fn state_changed_at(&self, reference: &protocol::AgentRef) -> u64 {
        self.references
            .get(&reference.slot)
            .filter(|tracked| tracked.incarnation == reference.incarnation)
            .map_or(0, |tracked| tracked.state_changed_at)
    }

    /// The agent `reference` names was given an answer, so what it asks from now on is new, even
    /// when it got there too fast to be seen working.
    pub(super) fn note_answered(&mut self, reference: &protocol::AgentRef) {
        if let Some(tracked) = self.tracked_mut(reference) {
            tracked.state_changed_at =
                crate::runtime_metrics::unix_time_millis().max(tracked.state_changed_at + 1);
        }
    }

    /// The tracker of the agent `reference` names: under its own slot, else wherever the agent's
    /// incarnation went.
    fn tracked_mut(
        &mut self,
        reference: &protocol::AgentRef,
    ) -> Option<&mut TrackedAgentReference> {
        let slot = if self
            .references
            .get(&reference.slot)
            .is_some_and(|tracked| tracked.incarnation == reference.incarnation)
        {
            reference.slot.clone()
        } else {
            self.references
                .iter()
                .find(|(_, tracked)| tracked.incarnation == reference.incarnation)
                .map(|(slot, _)| slot.clone())?
        };
        self.references.get_mut(&slot)
    }

    /// Adopt `runtime`'s agents after a change: renew references, count each run that ended, and
    /// move the summary's change time when any agent's state moved.
    ///
    /// A run starts when an agent is working - outside a launch, see [`super::AgentLaunch`] - and
    /// ends when it is next idle or done under the same reference, whether or not it stopped for approval on the way. That is the one definition
    /// every client reads, through [`protocol::AgentRecord::completions`]. A run can end from
    /// blocked: an approved tool can finish inside [`STATE_SETTLE_GRACE`], so `working` is never
    /// reported again before the agent stops. A dialog with no work before it is not a run, a
    /// failed run ends without counting as finished, and an agent replaced by a new incarnation
    /// did not finish anything - its successor starts from zero.
    pub(super) fn observe(&mut self, before: AgentStates, runtime: &PaneRuntimeState) {
        self.sync_references(runtime);
        let after = self.agent_states(runtime);
        let counting = !self.launch_gates(runtime);
        for entry in &after {
            let Some(tracked) = self
                .references
                .get_mut(&entry.slot)
                .filter(|tracked| tracked.identity == entry.identity)
            else {
                continue;
            };
            if !before.contains(entry) {
                tracked.state_changed_at = crate::runtime_metrics::unix_time_millis();
            }
            match entry.state {
                // A launch is only ambiguous for what the pane's own screen or report says. A
                // published conversation's state is the publisher's word about a real turn.
                protocol::AgentState::Working => {
                    let opens = !tracked.run_open && (counting || entry.slot.is_some());
                    if opens {
                        tracked.run_open = true;
                        tracked.helper = tracked.request_run;
                    }
                }
                protocol::AgentState::Blocked => {}
                state => {
                    if tracked.run_open && state.is_quiescent() {
                        tracked.completions = tracked.completions.saturating_add(1);
                        if tracked.request_run {
                            tracked.answered = tracked.answered.saturating_add(1);
                        } else if tracked.expects_reply(Instant::now(), HELD_FINISH_GRACE) {
                            tracked.held = tracked.held.saturating_add(1);
                        } else {
                            tracked.held = 0;
                        }
                    }
                    if tracked.run_open {
                        tracked.request_run = false;
                    }
                    tracked.run_open = false;
                }
            }
        }
        if before != after {
            self.summary_changed_at = crate::runtime_metrics::unix_time_millis();
        }
    }

    pub(super) fn clear_runtime_identity(&mut self) {
        self.references.clear();
    }

    /// Whether a launch keeps the pane's own work from counting as a run. Published agent rows
    /// speak for the pane while they last, so a launch is suspended under them - not ended, since
    /// the rows can be withdrawn while the agent is still loading.
    pub(super) fn launch_gates(&self, runtime: &PaneRuntimeState) -> bool {
        self.launch.is_some() && !runtime.rows.iter().any(protocol::PublishedRow::is_agent)
    }

    /// A run has started on its own evidence, so the launch is over: work from here is a run, even
    /// work that was already on screen as the launch's loading.
    pub(super) fn start_run(&mut self) {
        self.launch = None;
        self.startup_prompt = None;
    }

    fn ensure_reference(
        &mut self,
        pane: protocol::PaneRef,
        slot: Option<protocol::RowKey>,
        identity: &str,
    ) -> protocol::AgentRef {
        let replace = self
            .references
            .get(&slot)
            .is_none_or(|tracked| tracked.identity != identity);
        if replace {
            self.next_incarnation = self.next_incarnation.saturating_add(1).max(1);
            self.references.insert(
                slot.clone(),
                TrackedAgentReference::new(identity.to_string(), self.next_incarnation),
            );
        }
        let tracked = &self.references[&slot];
        protocol::AgentRef {
            pane,
            slot,
            incarnation: tracked.incarnation,
        }
    }

    pub(super) fn retire_integration(&mut self, integration: String) {
        self.retired_integrations.insert(integration);
    }

    /// Forget every row report: the pane's program is gone, and the rows with it.
    pub(super) fn clear_row_reports(&mut self) {
        self.row_reports.clear();
        self.standby_rows.clear();
    }

    pub(super) fn reset_detection(&mut self) {
        let references = std::mem::take(&mut self.references);
        let next_incarnation = self.next_incarnation;
        let reference_launch = self.reference_launch;
        let retired_integrations = std::mem::take(&mut self.retired_integrations);
        let launches = self.launches;
        let program_fence = self.program_fence;
        let retained_resume = self.retained_resume.take();
        let row_resume = std::mem::take(&mut self.row_resume);
        // A row report belongs to another process than the one detection follows, so a change in
        // what the pane runs says nothing about it.
        let row_reports = std::mem::take(&mut self.row_reports);
        let standby_rows = std::mem::take(&mut self.standby_rows);
        let publisher_epochs = std::mem::take(&mut self.publisher_epochs);
        *self = Self {
            references,
            next_incarnation,
            reference_launch,
            retired_integrations,
            launches,
            program_fence,
            retained_resume,
            row_resume,
            row_reports,
            standby_rows,
            publisher_epochs,
            ..Self::default()
        };
    }

    #[cfg(test)]
    pub(super) fn references(&self, pane: protocol::PaneRef) -> Vec<protocol::AgentRef> {
        self.records(pane)
            .into_iter()
            .map(|record| record.reference)
            .collect()
    }

    /// Give each agent this pane tracks without a handle the next one for its kind, the oldest
    /// incarnation first. The first of `restored`'s kind gets `restored` instead: the handle a
    /// resumed conversation's agent had before the session restarted. Returns whether it gave out
    /// any handle.
    pub(super) fn assign_handles(
        &mut self,
        handles: &mut super::AgentHandles,
        restored: &mut Option<String>,
    ) -> bool {
        let mut unnamed: Vec<_> = self
            .references
            .values_mut()
            .filter(|tracked| tracked.handle.is_none())
            .collect();
        unnamed.sort_by_key(|tracked| tracked.incarnation);
        let assigned = !unnamed.is_empty();
        for tracked in unnamed {
            let kind = protocol::agent_handle_kind(&tracked.identity);
            let own = restored.take_if(|handle| {
                protocol::split_agent_handle(handle).is_some_and(|(of, _)| of == kind)
            });
            tracked.handle = Some(own.unwrap_or_else(|| handles.next(&tracked.identity)));
        }
        assigned
    }

    /// Mark noticed runs of `reference` as looked at, up to `runs` when given, otherwise all.
    /// Monotonic and capped at the current noticed count. Returns `(seen, noticed, changed)`.
    pub(super) fn mark_seen(
        &mut self,
        reference: &protocol::AgentRef,
        runs: Option<u64>,
    ) -> Option<(u64, u64, bool)> {
        let tracked = self.tracked_mut(reference)?;
        let noticed = tracked.completions.saturating_sub(tracked.answered);
        let target = runs.map_or(noticed, |limit| limit.min(noticed));
        let changed = target > tracked.seen;
        tracked.seen = tracked.seen.max(target);
        // Someone read a held finish before it became news, so it never will.
        let held = tracked.held.min(noticed.saturating_sub(tracked.seen));
        let changed = changed || held != tracked.held;
        tracked.held = held;
        Some((tracked.seen, noticed, changed))
    }

    /// Every agent reference this pane tracks, with the runs each has finished.
    pub(super) fn records(&self, pane: protocol::PaneRef) -> Vec<protocol::AgentRecord> {
        let mut records = self
            .references
            .iter()
            .map(|(slot, tracked)| protocol::AgentRecord {
                reference: protocol::AgentRef {
                    pane: pane.clone(),
                    slot: slot.clone(),
                    incarnation: tracked.incarnation,
                },
                completions: tracked.completions,
                answered: tracked.answered,
                seen: Some(tracked.seen),
                held: tracked.held,
                awaiting: tracked.awaiting,
                helper: tracked.helper,
                follow_ups: None,
                request_task: tracked.request_task.clone(),
                task_updated_at_unix_ms: tracked.task_updated_at_unix_ms,
                handle: tracked.handle.clone(),
            })
            .collect::<Vec<_>>();
        records.sort_by(|left, right| left.reference.slot.cmp(&right.reference.slot));
        records
    }
}

/// Whether the pane shows that a retained conversation is no longer running in it: the shell is
/// back at its prompt, or a different agent is there now. The same evidence that retires a hook
/// integration's claim.
fn conversation_ended(retained: &RetainedResume, runtime: &PaneRuntimeState) -> bool {
    matches!(
        runtime.command_phase,
        PaneCommandPhase::Prompt | PaneCommandPhase::Input | PaneCommandPhase::Completed { .. }
    ) || runtime
        .detected_agent
        .as_ref()
        .is_some_and(|detected| detected.agent.id != retained.agent)
}

fn integration_has_strong_replacement_evidence(
    integration: &protocol::AgentIntegrationReport,
    runtime: &PaneRuntimeState,
) -> bool {
    if matches!(
        runtime.command_phase,
        PaneCommandPhase::Prompt | PaneCommandPhase::Input | PaneCommandPhase::Completed { .. }
    ) {
        return true;
    }
    runtime
        .detected_agent
        .as_ref()
        .is_some_and(|detected| detected.agent.id != integration.identity.id)
}

/// The detected agent's reference moving to the published row `slot`, and the ids its conversation
/// goes by before and after.
#[derive(Debug)]
pub(super) struct RowHandoff {
    incarnation: u64,
    /// Where the reference was, and where it goes: `None` is the pane's detected agent.
    from: Option<protocol::RowKey>,
    to: Option<protocol::RowKey>,
    old_session: Option<String>,
    new_session: Option<String>,
}

/// One agent as [`AgentScratch::agent_states`] saw it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct AgentStateEntry {
    slot: Option<protocol::RowKey>,
    identity: String,
    state: protocol::AgentState,
}

pub(super) type AgentStates = Vec<AgentStateEntry>;

type IntegrationPayload = (protocol::AgentState, Option<String>, Option<String>);
type IntegrationResult<T> = std::result::Result<T, (&'static str, String)>;

pub(super) struct AgentIntegrationUpdate {
    pub response: Option<crate::control::AgentResponsePayload>,
    pub agent: Option<String>,
    pub integration: String,
    pub state: Option<protocol::AgentState>,
    pub reason: Option<String>,
    pub native_session: Option<String>,
    pub unless_quiet: Option<protocol::AgentState>,
    /// With `unless_quiet`: the agent has confirmed the turn ended, in that state.
    pub ended: bool,
    pub seq: u64,
}

/// A hook report from a process other than the pane's own agent, speaking for one published row.
///
/// A client that runs several conversations can hand one to another process - Claude Code sends a
/// conversation to the background under a new session id - and that process's hooks inherit the
/// pane. They cannot own the pane, which still runs the client, but they are the freshest word on
/// the row whose reporting session they name, so the server folds them into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RowReport {
    native_session: String,
    state: protocol::AgentState,
    reason: Option<String>,
    seq: u64,
}

/// The integration token of the report the session server builds from the pane's agent's own
/// OSC 7501 status. No hook can claim it, so a hook report always takes the pane over from it.
pub(super) const PROGRAM_STATUS_INTEGRATION: &str = "rozi:program-status";

pub(super) fn is_program_report(report: &protocol::AgentIntegrationReport) -> bool {
    report.integration == PROGRAM_STATUS_INTEGRATION
}

/// The integration report a hook holds the pane with: never the one built from OSC 7501, which
/// gives way to any hook.
fn hook_owner(runtime: &PaneRuntimeState) -> Option<&protocol::AgentIntegrationReport> {
    runtime
        .integration
        .as_deref()
        .filter(|report| !is_program_report(report))
}

/// Which OSC 7501 reports belong to the agent running in a pane now.
///
/// A terminal keeps an agent's `done`, `error`, and `idle` records after it exits, so the next
/// agent launched in the pane starts out with them on screen. Report order only goes up, so the
/// reports up to the newest one seen before a launch are the earlier agent's.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProgramFence {
    /// The agent launch the fence was last moved for.
    launch: u64,
    /// Reports up to this order came from an agent launched before.
    floor: u64,
    /// The newest report order seen.
    seen: u64,
}

impl ProgramFence {
    fn observe(&mut self, launch: u64, snapshot: &tui_lipan::ProgramStatusSnapshot) {
        if launch != self.launch {
            self.floor = self.seen;
            self.launch = launch;
        }
        self.seen = snapshot
            .records
            .iter()
            .map(|record| record.updated)
            .fold(self.seen, u64::max);
    }
}

/// Whether the turn is over behind Claude's `working` report `urgent`, with only a background
/// shell still running.
///
/// Claude says so in the report's message, or shows it under its prompt. The prompt says it only
/// while it is empty, so a turn once seen over stays over until Claude reports again or its screen
/// shows a turn running. Typing the next prompt is neither.
fn claude_turn_is_over(
    pane: &mut ServerPane,
    reports: &tui_lipan::ProgramStatusSnapshot,
    urgent: &tui_lipan::ProgramStatusRecord,
) -> bool {
    use crate::agent_detection::ClaudeTurn;

    // The shells have records of their own. The one without an ID speaks for the conversation.
    let floor = pane.agent.program_fence.floor;
    let report = reports
        .records
        .iter()
        .find(|record| record.id.is_empty() && record.updated > floor)
        .unwrap_or(urgent);
    let screen = pane.screen_without_change().render_snapshot();
    let title = pane.effective_title().unwrap_or_default();
    let over = match crate::agent_detection::claude_turn_on_screen(&screen, &title) {
        ClaudeTurn::Running => false,
        ClaudeTurn::Finished => true,
        ClaudeTurn::Unknown => {
            pane.agent.finished_claude_report == Some(report.updated)
                || report
                    .msg
                    .as_deref()
                    .is_some_and(crate::agent_detection::claude_waits_on_background_shells)
        }
    };
    pane.agent.finished_claude_report = over.then_some(report.updated);
    over && crate::agent_detection::AgentCatalog::shared_builtin()
        .by_id("claude")
        .is_none_or(|definition| {
            crate::agent_detection::screen_block_snapshot(
                definition,
                &screen,
                &title,
                pane.agent.limit_clock(),
            )
            .is_none()
        })
}

/// What the pane's detected agent says about itself over OSC 7501, as the pane's integration
/// report.
///
/// The agent's own word is the most precise one there is, so it speaks for the pane exactly like
/// a hook report: it drives the agent row on screen when the pane publishes rows. A pane with
/// agent rows but none on screen has no conversation to attach it to, so it reports nothing.
fn program_report(
    pane: &mut ServerPane,
    pane_ref: protocol::PaneRef,
    detected: Option<&DetectedAgent>,
) -> Option<Box<protocol::AgentIntegrationReport>> {
    let detected = detected?;
    let snapshot = pane.screen().program_status_snapshot();
    let fence = pane.agent.program_fence;
    let record =
        crate::agent_detection::agent_program_status(&snapshot, &detected.agent.id, fence.floor)?;
    let native_session = if pane
        .runtime
        .rows
        .iter()
        .any(protocol::PublishedRow::is_agent)
    {
        let row = pane
            .agent
            .row_resume
            .active_agent_row(&pane.runtime.rows, &pane.agent.publisher_epochs)?;
        Some(agent_reporting_session(row)?.to_string())
    } else {
        None
    };
    let claude_finished = record.state == tui_lipan::ProgramStatusState::Working
        && detected.agent.id == "claude"
        && detected.blocker.is_none()
        && claude_turn_is_over(pane, &snapshot, record);
    let state = match record.state {
        tui_lipan::ProgramStatusState::Idle => protocol::AgentState::Idle,
        tui_lipan::ProgramStatusState::Working if claude_finished => protocol::AgentState::Done,
        tui_lipan::ProgramStatusState::Working => protocol::AgentState::Working,
        tui_lipan::ProgramStatusState::Blocked => protocol::AgentState::Blocked,
        tui_lipan::ProgramStatusState::Done => protocol::AgentState::Done,
        tui_lipan::ProgramStatusState::Error => protocol::AgentState::Error,
    };
    // What it waits for, or why it failed. While it works, the message only says what it is doing
    // right now, which the record itself already shows.
    let reason = matches!(
        state,
        protocol::AgentState::Blocked | protocol::AgentState::Error
    )
    .then_some(record.msg.as_deref())
    .flatten()
    .and_then(|msg| clean_text(msg, PANE_STATUS_REASON_MAX_LEN));
    // A launch the pane-level reference has not caught up with is another process: a new
    // incarnation, whatever its name. Detection renews the reference itself only while nothing
    // reports for the pane, and from here on this report does.
    let relaunched = pane.agent.reference_launch != pane.agent.launches;
    let previous = pane
        .runtime
        .integration
        .as_deref()
        .filter(|report| {
            !relaunched && is_program_report(report) && report.identity.id == detected.agent.id
        })
        .cloned();
    if relaunched {
        pane.agent.references.remove(&None);
    }
    let reference = previous.as_ref().map_or_else(
        || {
            pane.agent
                .ensure_reference(pane_ref, None, &detected.agent.id)
        },
        |previous| previous.reference.clone(),
    );
    let unchanged = previous.as_ref().filter(|previous| {
        previous.state == state
            && previous.reason == reason
            && previous.native_session == native_session
    });
    Some(Box::new(protocol::AgentIntegrationReport {
        integration: PROGRAM_STATUS_INTEGRATION.to_string(),
        identity: detected.agent.as_ref().clone(),
        reference,
        state,
        reason,
        native_session,
        unless_quiet: None,
        seq: match (unchanged, previous.as_ref()) {
            (Some(unchanged), _) => unchanged.seq,
            (None, Some(previous)) => previous.seq.wrapping_add(1),
            (None, None) => 1,
        },
        reported_at_unix_ms: unchanged
            .map_or_else(crate::runtime_metrics::unix_time_millis, |unchanged| {
                unchanged.reported_at_unix_ms
            }),
    }))
}

fn validate_integration_token(integration: &str) -> IntegrationResult<()> {
    if integration == PROGRAM_STATUS_INTEGRATION {
        return Err((
            "invalid-argument",
            format!("integration token `{PROGRAM_STATUS_INTEGRATION}` is reserved"),
        ));
    }
    if integration.is_empty()
        || integration.len() > 256
        || integration.chars().any(char::is_control)
    {
        return Err((
            "invalid-argument",
            "integration token must be 1-256 characters without control characters".to_string(),
        ));
    }
    Ok(())
}

/// Whether `integration` reports for a published row rather than for the pane itself.
///
/// It does when it already holds a row report, or when another integration owns the pane and this
/// one names the reporting session of one of the pane's rows that the owner does not. Anything else
/// takes the pane-owner path, which keeps refusing a second owner.
fn routes_to_row(
    pane: &ServerPane,
    integration: &str,
    report: Option<&IntegrationPayload>,
    seq: u64,
) -> IntegrationResult<bool> {
    // The report built from OSC 7501 counts here: a hook naming the conversation it speaks for
    // takes the pane over from it, and one naming another row still reports for that row.
    let owner = pane.runtime.integration.as_deref();
    if owner.is_some_and(|owner| owner.integration == integration) {
        return Ok(false);
    }
    if let Some(previous) = pane.agent.row_reports.get(integration) {
        if seq <= previous.seq {
            return Err((
                "conflict",
                format!("agent report sequence {seq} is not newer than the current sequence"),
            ));
        }
        if let Some((_, _, session)) = report
            && session.as_deref() != Some(previous.native_session.as_str())
        {
            return Err((
                "conflict",
                format!(
                    "integration reports for conversation `{}`; release it before reporting another",
                    previous.native_session
                ),
            ));
        }
        return Ok(true);
    }
    let (Some(owner), Some((_, _, Some(session)))) = (owner, report) else {
        return Ok(false);
    };
    if owner.native_session.as_deref() == Some(session.as_str())
        || pane.agent.retired_integrations.contains(integration)
        || !pane
            .runtime
            .rows
            .iter()
            .any(|row| agent_reporting_session(row) == Some(session.as_str()))
    {
        return Ok(false);
    }
    validate_integration_token(integration)?;
    validate_native_session(Some(session))?;
    if let Some((holder, _)) = pane
        .agent
        .row_reports
        .iter()
        .find(|(_, held)| held.native_session == *session)
    {
        return Err((
            "conflict",
            format!(
                "integration `{holder}` still reports for conversation `{session}`; release it first"
            ),
        ));
    }
    Ok(true)
}

/// The session a row report has to name to speak for `row`. Only an agent row has one: an activity
/// reports its own state and never takes on an agent's hooks, whatever it names.
fn agent_reporting_session(row: &protocol::PublishedRow) -> Option<&str> {
    row.is_agent()
        .then(|| protocol::row_reporting_session(row))
        .flatten()
}

/// Retire every row report no agent row names any more, with its token.
///
/// A row report lives only while some row - of any publisher - still names its conversation. A
/// token left behind once the last one went, by a new snapshot or by its window leaving, would keep
/// reporting for nothing, and would fold its stale state into the next row to name that
/// conversation.
fn retire_orphaned_row_reports(pane: &mut ServerPane) {
    let rows = &pane.runtime.rows;
    let orphaned = pane
        .agent
        .row_reports
        .iter()
        .filter(|(_, report)| {
            !rows
                .iter()
                .any(|row| agent_reporting_session(row) == Some(report.native_session.as_str()))
        })
        .map(|(token, _)| token.clone())
        .collect::<Vec<_>>();
    for token in orphaned {
        pane.agent.row_reports.remove(&token);
        pane.agent.retire_integration(token);
    }
}

/// Give each agent row the state of the row report naming its reporting session, if one does.
pub(super) fn fold_row_reports(
    rows: &mut [protocol::PublishedRow],
    reports: &HashMap<String, RowReport>,
) {
    for row in rows {
        let Some(session) = agent_reporting_session(row) else {
            continue;
        };
        if let Some(report) = reports
            .values()
            .find(|report| report.native_session == session)
        {
            row.status = report.state.as_str().to_string();
            row.reason = report.reason.clone();
            row.reported = true;
        }
    }
}

fn validate_integration_update(
    pane: &ServerPane,
    integration: &str,
    report: Option<&IntegrationPayload>,
    seq: u64,
    pane_id: PaneId,
) -> IntegrationResult<()> {
    validate_integration_token(integration)?;
    if pane.agent.retired_integrations.contains(integration) {
        return Err((
            "conflict",
            "integration token belongs to a retired agent incarnation".to_string(),
        ));
    }
    validate_native_session(report.and_then(|(_, _, native_session)| native_session.as_deref()))?;
    match hook_owner(&pane.runtime) {
        Some(previous) if previous.integration != integration => Err((
            "conflict",
            format!(
                "integration `{}` still owns pane {pane_id}; release it before claiming a new incarnation",
                previous.integration
            ),
        )),
        Some(previous) if seq <= previous.seq => Err((
            "conflict",
            format!("agent report sequence {seq} is not newer than the current sequence"),
        )),
        None if report.is_none() => Err((
            "conflict",
            "integration is not the current owner of this pane".to_string(),
        )),
        _ => Ok(()),
    }
}

/// Whether `value` is an acceptable native session reference: an opaque identifier, kept exactly as
/// given, so it is validated rather than cleaned. The one rule for a hook report and a published row,
/// which are matched to each other by exact equality.
fn native_session_is_valid(value: &str) -> bool {
    protocol::native_session_is_valid(value)
}

fn validate_native_session(native_session: Option<&str>) -> IntegrationResult<()> {
    if native_session.is_some_and(|value| !native_session_is_valid(value)) {
        Err((
            "invalid-argument",
            "native session reference must be 1-4096 characters without control characters"
                .to_string(),
        ))
    } else {
        Ok(())
    }
}

/// A fallback only makes sense for a run said to be going, and has to say it stopped.
fn validate_unless_quiet(
    state: Option<protocol::AgentState>,
    unless_quiet: Option<protocol::AgentState>,
    ended: bool,
) -> IntegrationResult<()> {
    if ended && unless_quiet.is_none() {
        return Err((
            "invalid-argument",
            "--ended only applies with --unless-quiet".to_string(),
        ));
    }
    let Some(fallback) = unless_quiet else {
        return Ok(());
    };
    if state != Some(protocol::AgentState::Working) {
        return Err((
            "invalid-argument",
            "--unless-quiet only applies to --state working".to_string(),
        ));
    }
    if !fallback.is_stopped() {
        return Err((
            "invalid-argument",
            "--unless-quiet must be idle, done, or error".to_string(),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_integration_report(
    session_instance: protocol::SessionInstanceId,
    pane_id: PaneId,
    generation: u64,
    pane: &mut ServerPane,
    agent: Option<&str>,
    integration: String,
    state: protocol::AgentState,
    reason: Option<String>,
    native_session: Option<String>,
    unless_quiet: Option<protocol::AgentState>,
    ended: bool,
    seq: u64,
    previous: Option<&protocol::AgentIntegrationReport>,
) -> IntegrationResult<protocol::AgentIntegrationReport> {
    let agent = agent.ok_or_else(|| {
        (
            "invalid-argument",
            "agent report requires an agent identity".to_string(),
        )
    })?;
    let identity = pane
        .runtime
        .detected_agent
        .as_ref()
        .filter(|detected| detected.agent.id == agent)
        .map(|detected| detected.agent.as_ref().clone())
        .ok_or_else(|| {
            (
                "conflict",
                format!("agent `{agent}` is not the currently detected agent in pane {pane_id}"),
            )
        })?;
    let reference = previous.map_or_else(
        || {
            pane.agent.ensure_reference(
                protocol::PaneRef {
                    session_instance,
                    pane_id,
                    generation,
                },
                None,
                &identity.id,
            )
        },
        |previous| previous.reference.clone(),
    );
    let reason = reason
        .as_deref()
        .and_then(|reason| clean_text(reason, PANE_STATUS_REASON_MAX_LEN));
    // The reason describes the state it would fall to, not the working it says for now.
    let (reason, unless_quiet) = match unless_quiet {
        Some(state) => (
            None,
            Some(protocol::QuietFallback {
                state,
                reason,
                ended,
            }),
        ),
        None => (reason, None),
    };
    // Confirming a turn's end starts no new turn, so the screen's grace still runs from the
    // report that said it might have ended.
    let reported_at_unix_ms = previous
        .filter(|previous| {
            ended && previous.integration == integration && previous.unless_quiet.is_some()
        })
        .map_or_else(crate::runtime_metrics::unix_time_millis, |previous| {
            previous.reported_at_unix_ms
        });
    Ok(protocol::AgentIntegrationReport {
        integration,
        identity,
        reference,
        state,
        reason,
        native_session,
        unless_quiet,
        seq,
        reported_at_unix_ms,
    })
}

impl SessionServer {
    pub(super) fn agent_records(
        &self,
        owner: Option<ClientId>,
        pane_id: PaneId,
    ) -> Vec<protocol::AgentRecord> {
        let Some(pane) = self.pane(owner, pane_id) else {
            return Vec::new();
        };
        let mut records = pane.agent.records(protocol::PaneRef {
            session_instance: self.instance_id.clone(),
            pane_id,
            generation: pane.generation,
        });
        for record in &mut records {
            let tracked = &pane.agent.references[&record.reference.slot];
            record.follow_ups = self
                .settings
                .agents
                .by_id(&tracked.identity)
                .map(|agent| agent.follow_ups);
        }
        records
    }

    /// Mark finished runs of `reference` as looked at, returning the resulting `(seen, noticed)`
    /// counts and a [`ServerMessage::PaneRuntimeChanged`] broadcast whenever `seen` advanced.
    pub(super) fn mark_agent_seen(
        &mut self,
        reference: &protocol::AgentRef,
        runs: Option<u64>,
    ) -> Option<(u64, u64, Option<ServerMessage>)> {
        if reference.pane.session_instance != self.instance_id {
            return None;
        }
        let pane_id = reference.pane.pane_id;
        let (generation, seen, noticed, state) = {
            let pane = self.panes.get_mut(&pane_id)?;
            if pane.exited.is_some() || pane.generation != reference.pane.generation {
                return None;
            }
            let (seen, noticed, changed) = pane.agent.mark_seen(reference, runs)?;
            if changed {
                pane.runtime.sequence = pane.runtime.sequence.wrapping_add(1);
            }
            (
                pane.generation,
                seen,
                noticed,
                changed.then(|| pane.runtime.clone()),
            )
        };
        let message = state
            .map(|state| self.finish_pane_runtime_change(None, pane_id, generation, state, None));
        Some((seen, noticed, message))
    }

    /// Build a [`ServerMessage::PaneRuntimeChanged`] after a pane's runtime state has changed,
    /// recording any resulting session events (`pane-status-changed`, `agent-state-changed`,
    /// `foreground-changed`) against `baseline`.
    pub(super) fn finish_pane_runtime_change(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        state: PaneRuntimeState,
        baseline: Option<events::PaneRuntimeBaseline>,
    ) -> ServerMessage {
        let pane = match owner {
            Some(owner) => self.local_panes.get_mut(&(owner, pane_id)),
            None => self.panes.get_mut(&pane_id),
        };
        // The snapshot keeps the handle counters, so a handle given out must reach it.
        if let Some(pane) = pane {
            let mut restored = pane
                .agent_resume
                .as_ref()
                .and_then(|resume| resume.handle.clone());
            if pane
                .agent
                .assign_handles(&mut self.agent_handles, &mut restored)
            {
                if let Some(resume) = pane.agent_resume.as_mut() {
                    resume.handle = restored;
                }
                self.mark_dirty();
            }
        }
        let agents = self.agent_records(owner, pane_id);
        // A pane being spawned has not been announced, and `pane-spawned` already carries what its
        // first runtime state would report. Nothing about a pane may reach a subscriber before it,
        // or after its exit: clients still showing a dead pane hear the change below.
        let silent = self.spawning_pane == Some(pane_id)
            || owner.is_none()
                && self
                    .panes
                    .get(&pane_id)
                    .is_some_and(|pane| pane.event_watch.exit_recorded);
        if let Some(baseline) = baseline.filter(|_| !silent) {
            for (kind, fields) in baseline.into_events(&state, &agents) {
                self.record_session_event(kind, fields);
            }
        }
        ServerMessage::PaneRuntimeChanged {
            pane_id,
            local: wire_local(owner),
            generation,
            agents,
            state,
        }
    }

    pub(super) fn set_pane_status(
        &mut self,
        client_id: ClientId,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        status: Option<String>,
        reason: Option<String>,
    ) -> std::result::Result<Option<ServerMessage>, (&'static str, String)> {
        if !self.client_attached(client_id) {
            return Err(("attach-required", "client is not attached".to_string()));
        }
        if self.client_read_only(client_id) {
            return Err(("read-only", "read-only client".to_string()));
        }
        self.apply_pane_status(
            local.then_some(client_id),
            pane_id,
            generation,
            status,
            reason,
        )
    }

    /// Record a pane's reported status, with no claim about who asked.
    ///
    /// Split out of [`Self::set_pane_status`] so the headless control path
    /// ([`SessionServer::handle_session_control`](super::headless)) can report the same status
    /// without inventing a client to authorize. Everything after the caller check is identical, and
    /// sanitization lives here so neither entry point can skip it.
    pub(super) fn apply_pane_status(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        status: Option<String>,
        reason: Option<String>,
    ) -> std::result::Result<Option<ServerMessage>, (&'static str, String)> {
        let session_instance = self.instance_id.clone();
        let Some(pane) = self.pane_mut(owner, pane_id) else {
            return Err(("pane-not-found", format!("pane {pane_id} not found")));
        };
        if pane.generation != generation {
            return Err((
                "stale-generation",
                format!("pane {pane_id} generation does not match"),
            ));
        }
        if pane.exited.is_some() {
            return Err(("pane-exited", format!("pane {pane_id} has exited")));
        }

        let value = status
            .map(|value| {
                tui_lipan::utils::sanitize_display_text(&value)
                    .trim()
                    .to_string()
            })
            .map(|value| value.chars().take(PANE_STATUS_MAX_LEN).collect::<String>())
            .filter(|value| !value.is_empty());
        let reason = value.as_ref().and_then(|_| {
            reason
                .map(|reason| {
                    tui_lipan::utils::sanitize_display_text(&reason)
                        .trim()
                        .to_string()
                })
                .map(|reason| {
                    reason
                        .chars()
                        .take(PANE_STATUS_REASON_MAX_LEN)
                        .collect::<String>()
                })
                .filter(|reason| !reason.is_empty())
        });

        let unchanged = match (&pane.runtime.status, &value) {
            (None, None) => true,
            (Some(current), Some(value)) => current.value == *value && current.reason == reason,
            _ => false,
        };
        if unchanged {
            return Ok(None);
        }

        let baseline = owner
            .is_none()
            .then(|| events::PaneRuntimeBaseline::capture(&session_instance, pane_id, pane));
        let previous_runtime = pane.runtime.clone();
        let before = pane.agent.agent_states(&pane.runtime);
        let set_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        pane.runtime.status = value.map(|value| PaneStatus {
            value,
            reason,
            set_at,
        });
        pane.runtime.work_started_at = next_work_started_at(
            &previous_runtime,
            pane.runtime.status.as_ref(),
            pane.runtime.detected_agent.as_ref(),
            pane.runtime.integration.as_deref(),
            !pane.agent.launch_gates(&pane.runtime),
        );
        pane.agent.observe(before, &pane.runtime);
        pane.runtime.sequence = pane.runtime.sequence.wrapping_add(1);
        let state = pane.runtime.clone();
        let message = self.finish_pane_runtime_change(owner, pane_id, generation, state, baseline);
        self.resolve_agent_waits();
        Ok(Some(message))
    }

    /// Replace one publisher's rows in a pane, leaving every other publisher's rows alone. An
    /// empty list withdraws them; once no agent publisher has rows, screen detection speaks for
    /// the pane again.
    ///
    /// Guards match [`Self::set_pane_status`] exactly: this is the same authority - a program
    /// speaking for its own pane - reporting more than one thing at a time.
    pub(super) fn report_pane_rows(
        &mut self,
        client_id: ClientId,
        pane_id: PaneId,
        generation: u64,
        local: bool,
        publisher: PanePublisher,
        rows: Vec<protocol::PublishedRow>,
    ) -> std::result::Result<Option<ServerMessage>, (&'static str, String)> {
        if !self.client_attached(client_id) {
            return Err(("attach-required", "client is not attached".to_string()));
        }
        if self.client_read_only(client_id) {
            return Err(("read-only", "read-only client".to_string()));
        }
        if !publisher_id_is_valid(&publisher.id) {
            return Err((
                "invalid-argument",
                "publisher id must be 1-160 characters without control characters or `/`"
                    .to_string(),
            ));
        }
        // The identity is the client's own; qualified by the client, it never meets another
        // client's publisher of the same name. See [`protocol::qualified_publisher`].
        let publisher = PanePublisher {
            epoch: publisher.epoch,
            responses: publisher.responses,
            id: protocol::qualified_publisher(client_id, &publisher.id),
            kind: publisher.kind,
        };
        self.apply_pane_rows(
            client_id,
            local.then_some(client_id),
            pane_id,
            generation,
            publisher,
            rows,
        )
    }

    /// Replace one publisher's rows in a pane, for a publisher already qualified by the namespace
    /// it publishes in: an attached client's id, or [`protocol::SESSION_PUBLISHER_NAMESPACE`] for a
    /// stream the server holds itself. `owner` addresses a client's own local pane.
    pub(super) fn apply_pane_rows(
        &mut self,
        namespace: ClientId,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        publisher: PanePublisher,
        rows: Vec<protocol::PublishedRow>,
    ) -> std::result::Result<Option<ServerMessage>, (&'static str, String)> {
        super::responses::validate_published(&publisher, &rows)?;
        let session_instance = self.instance_id.clone();
        let Some(pane) = self.pane_mut(owner, pane_id) else {
            return Err(("pane-not-found", format!("pane {pane_id} not found")));
        };
        if pane.generation != generation {
            return Err((
                "stale-generation",
                format!("pane {pane_id} generation does not match"),
            ));
        }
        if pane.exited.is_some() {
            return Err(("pane-exited", format!("pane {pane_id} has exited")));
        }
        // Each attached client runs its own copy of an extension, and every copy lists the same
        // conversations. One speaks for the pane; the rest wait their turn.
        if publisher.kind == protocol::PublisherKind::Agent {
            if !rows.is_empty() && another_client_speaks(&pane.runtime.rows, &publisher.id) {
                record_standby_update(pane, publisher, rows);
                pane.agent.row_resume.prune_stale(
                    &pane.runtime.rows,
                    &pane.agent.standby_rows,
                    &pane.agent.publisher_epochs,
                    pane.agent.identity.as_deref(),
                );
                return Ok(None);
            }
            if pane.agent.standby_rows.remove(&publisher.id).is_some() {
                pane.agent.row_resume.prune_stale(
                    &pane.runtime.rows,
                    &pane.agent.standby_rows,
                    &pane.agent.publisher_epochs,
                    pane.agent.identity.as_deref(),
                );
            }
        }
        // The UI refuses a publisher beyond the limit when its stream opens; this only stops a
        // client that did not.
        let others = pane
            .runtime
            .rows
            .iter()
            .filter(|row| {
                row.publisher != publisher.id
                    && protocol::publisher_owner(&row.publisher)
                        .is_some_and(|(owner, _)| owner == namespace)
            })
            .map(|row| row.publisher.as_str())
            .collect::<HashSet<_>>()
            .len();
        if !rows.is_empty() && others >= protocol::MAX_PANE_PUBLISHERS {
            return Err((
                "conflict",
                format!(
                    "pane {pane_id} already has {} publishers",
                    protocol::MAX_PANE_PUBLISHERS
                ),
            ));
        }
        // Rows and a live integration report coexist: one client can run several conversations,
        // and the report speaks for the agent row whose `native_session` it names. See
        // [`protocol::effective_agent_runtimes`].
        let now = unix_now_secs();
        // A pane whose shell reports another host's cwd is running its publisher there too, so
        // its rows name a filesystem this server cannot read.
        let local = pane.runtime.cwd_host.is_none();
        let previous: Vec<protocol::PublishedRow> = protocol::rows_with_integration(&pane.runtime)
            .into_iter()
            .filter(|row| row.publisher == publisher.id)
            .collect();
        let previous = if previous.is_empty() {
            pane.agent
                .withdrawn_rows
                .remove(&publisher.id)
                .unwrap_or_default()
        } else {
            previous
        };
        let mut rows = sanitize_rows(rows, &previous, now, local, &publisher);
        fold_row_reports(&mut rows, &pane.agent.row_reports);
        restamp_row_clocks(
            &mut rows,
            &previous,
            pane.runtime.integration.as_deref(),
            now,
        );
        let mut promoted = None;
        if rows.is_empty() {
            let (standby_rows, standby_publisher) =
                promote_standby_rows(pane, &publisher.id, &previous, now, local);
            rows = standby_rows;
            promoted = standby_publisher;
            if rows.is_empty() && !previous.is_empty() {
                pane.agent
                    .withdrawn_rows
                    .insert(publisher.id.clone(), previous);
            }
        }
        let next = splice_publisher_rows(&pane.runtime.rows, &publisher.id, rows);
        let is_agent_publisher = publisher.kind == protocol::PublisherKind::Agent;
        if next == pane.runtime.rows {
            if is_agent_publisher {
                let resume_before = super::resurrect::resume_target(pane);
                if pane
                    .runtime
                    .rows
                    .iter()
                    .any(|row| row.is_agent() && row.publisher == publisher.id)
                {
                    pane.agent
                        .publisher_epochs
                        .insert(publisher.id.clone(), publisher.epoch);
                    pane.agent.row_resume.prune_stale(
                        &pane.runtime.rows,
                        &pane.agent.standby_rows,
                        &pane.agent.publisher_epochs,
                        pane.agent.identity.as_deref(),
                    );
                }
                if super::resurrect::resume_target(pane) != resume_before {
                    self.mark_dirty();
                }
            }
            self.store_published_responses(owner, pane_id, &publisher);
            if let Some(promoted) = &promoted {
                self.store_published_responses(owner, pane_id, promoted);
            }
            self.resolve_agent_waits();
            return Ok(None);
        }
        let baseline = owner
            .is_none()
            .then(|| events::PaneRuntimeBaseline::capture(&session_instance, pane_id, pane));
        let resume_before = super::resurrect::resume_target(pane);
        if is_agent_publisher {
            if let Some(promoted) = &promoted {
                pane.agent
                    .publisher_epochs
                    .insert(promoted.id.clone(), promoted.epoch);
            } else if next
                .iter()
                .any(|row| row.is_agent() && row.publisher == publisher.id)
            {
                pane.agent
                    .publisher_epochs
                    .insert(publisher.id.clone(), publisher.epoch);
            }
        }
        let mut handoffs: Vec<_> = pane
            .agent
            .handoff_detected_row(&pane.runtime, &next)
            .into_iter()
            .collect();
        handoffs.extend(replace_pane_rows(pane, next));
        retire_orphaned_row_reports(pane);
        let resume_changed = super::resurrect::resume_target(pane) != resume_before;
        let state = pane.runtime.clone();
        for handoff in handoffs {
            self.hand_off_agent(pane_id, generation, handoff);
        }
        let message = self.finish_pane_runtime_change(owner, pane_id, generation, state, baseline);
        // The snapshot names the conversation a restore reopens. A publisher switching it is a
        // change the snapshot has to catch even if the pane prints nothing afterwards; an activity
        // update, or a row change that leaves the conversation as it was, is not.
        if resume_changed {
            self.mark_dirty();
        }
        self.store_published_responses(owner, pane_id, &publisher);
        if let Some(promoted) = &promoted {
            self.store_published_responses(owner, pane_id, promoted);
        }
        self.resolve_agent_waits();
        Ok(Some(message))
    }

    /// Move everything aimed at an agent - requests, waits, history reads, and responses - to the
    /// reference it goes by after `handoff`.
    fn hand_off_agent(&mut self, pane_id: PaneId, generation: u64, handoff: RowHandoff) {
        let old = protocol::AgentRef {
            pane: protocol::PaneRef {
                session_instance: self.instance_id.clone(),
                pane_id,
                generation,
            },
            slot: handoff.from,
            incarnation: handoff.incarnation,
        };
        let handoff = super::responses::AgentHandoff {
            new: protocol::AgentRef {
                slot: handoff.to,
                ..old.clone()
            },
            old,
            old_session: handoff.old_session,
            new_session: handoff.new_session,
        };
        self.agent_requests.handoff(&handoff);
        self.handoff_agent_waits(&handoff);
        self.handoff_agent_history(&handoff);
        self.agent_responses.handoff(&handoff);
    }

    /// Withdraw every row a departing client published into a shared pane, and say so to the
    /// clients that remain.
    ///
    /// A publish stream lives in its UI client, so a client that left - detached, crashed, or
    /// dropped by the network - took its streams with it, and the empty snapshot each would have
    /// sent on closing never arrives. Its own local panes go with it anyway.
    pub(super) fn withdraw_client_rows(&mut self, client: ClientId) -> Vec<ServerMessage> {
        let session_instance = self.instance_id.clone();
        let mut changed_panes = Vec::new();
        let mut handoffs = Vec::new();
        let mut resume_changed = false;
        let now = unix_now_secs();
        let mut pane_ids: Vec<PaneId> = self.panes.keys().copied().collect();
        pane_ids.sort_unstable();
        for pane_id in pane_ids {
            let Some(pane) = self.panes.get_mut(&pane_id) else {
                continue;
            };
            let departs = |publisher: &str| {
                protocol::publisher_owner(publisher).is_some_and(|(owner, _)| owner == client)
            };
            pane.agent
                .standby_rows
                .retain(|publisher, _| !departs(publisher));
            pane.agent.row_resume.prune_stale(
                &pane.runtime.rows,
                &pane.agent.standby_rows,
                &pane.agent.publisher_epochs,
                pane.agent.identity.as_deref(),
            );
            let mut next: Vec<_> = pane
                .runtime
                .rows
                .iter()
                .filter(|row| !departs(&row.publisher))
                .cloned()
                .collect();
            if next.len() == pane.runtime.rows.len() {
                continue;
            }
            let baseline = events::PaneRuntimeBaseline::capture(&session_instance, pane_id, pane);
            let withdrawn: Vec<_> = protocol::rows_with_integration(&pane.runtime)
                .into_iter()
                .filter(|row| departs(&row.publisher))
                .collect();
            let local = pane.runtime.cwd_host.is_none();
            let mut publishers: Vec<&str> =
                withdrawn.iter().map(|row| row.publisher.as_str()).collect();
            publishers.dedup();
            let mut promoted_publishers = Vec::new();
            for publisher in publishers {
                let previous: Vec<_> = withdrawn
                    .iter()
                    .filter(|row| row.publisher == publisher)
                    .cloned()
                    .collect();
                let (rows, promoted) = promote_standby_rows(pane, publisher, &previous, now, local);
                next.extend(rows);
                if let Some(promoted) = promoted {
                    promoted_publishers.push(promoted);
                }
            }
            // The agent and its conversation are still running; only the window that listed
            // them left. Keep what a snapshot would have resumed from those rows - unless another
            // window's agent publisher still speaks for the pane, which supersedes it whether or
            // not its own rows name a conversation.
            let target_before = super::resurrect::resume_target(pane);
            let before = super::resurrect::live_agent_resume(pane);
            for promoted in &promoted_publishers {
                pane.agent
                    .publisher_epochs
                    .insert(promoted.id.clone(), promoted.epoch);
            }
            let others_speak = next.iter().any(protocol::PublishedRow::is_agent);
            let pane_handoffs = replace_pane_rows(pane, next);
            handoffs.extend(
                pane_handoffs
                    .into_iter()
                    .map(|handoff| (pane_id, pane.generation, handoff)),
            );
            retire_orphaned_row_reports(pane);
            if let Some(before) = before
                && !others_speak
                && super::resurrect::live_agent_resume(pane).as_ref() != Some(&before)
            {
                pane.agent.retained_resume = Some(before);
            }
            resume_changed |= super::resurrect::resume_target(pane) != target_before;
            changed_panes.push((
                pane_id,
                pane.generation,
                pane.runtime.clone(),
                baseline,
                promoted_publishers,
            ));
        }
        for (pane_id, generation, handoff) in handoffs {
            self.hand_off_agent(pane_id, generation, handoff);
        }
        let mut messages = Vec::with_capacity(changed_panes.len());
        for (pane_id, generation, state, baseline, promoted_publishers) in changed_panes {
            messages.push(self.finish_pane_runtime_change(
                None,
                pane_id,
                generation,
                state,
                Some(baseline),
            ));
            for promoted in &promoted_publishers {
                self.store_published_responses(None, pane_id, promoted);
            }
        }
        if resume_changed {
            self.mark_dirty();
        }
        if !messages.is_empty() {
            self.resolve_agent_waits();
        }
        messages
    }

    /// Record the conversation `agent` is in for a pane, without claiming the pane's state:
    /// screen detection keeps reading it.
    ///
    /// Kept as the pane's retained conversation, so it lasts as one learned from rows does: until
    /// live agent rows speak for the pane, or the pane visibly leaves the agent. A newer hook
    /// report still outranks it, and it outranks an older one.
    pub(super) fn apply_agent_session(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        agent: &str,
        native_session: String,
        hook_peer: Option<u32>,
    ) -> IntegrationResult<()> {
        let Some(pane) = self.pane_mut(owner, pane_id) else {
            return Err(("pane-not-found", format!("pane {pane_id} not found")));
        };
        if pane.generation != generation {
            return Err((
                "stale-generation",
                format!("pane {pane_id} generation does not match"),
            ));
        }
        validate_native_session(Some(&native_session))?;
        let mut scan = LazyProcessScan::default();
        if hook_peer.is_some() {
            // A wrapper can keep the same foreground group across agent launches. Reconcile
            // the replacement before recording its hook, while keeping the previous process
            // identity available for the comparison.
            pane.agent.detected_at = None;
            self.sync_pane_runtime_inner(owner, pane_id, generation, true, &mut scan);
        }
        let agents = self.settings.agents.clone();
        let pane = self
            .pane_mut(owner, pane_id)
            .expect("the pane is still present");
        // Only the agent the pane runs can name its conversation: the reference becomes an
        // argument to that agent's resume command.
        if pane.agent.identity.as_deref() != Some(agent) {
            return Err((
                "conflict",
                format!("pane {pane_id} is not running `{agent}`"),
            ));
        }
        if let Some(peer) = hook_peer
            && !hook_belongs_to_agent(pane, peer, &agents, scan.get())
        {
            return Err((
                "not-permitted",
                "the startup hook does not belong to this pane's foreground agent".into(),
            ));
        }
        let before = super::resurrect::resume_target(pane);
        pane.agent.retained_resume = Some(RetainedResume {
            agent: agent.to_string(),
            session: native_session,
            reported_at: crate::runtime_metrics::unix_time_millis(),
            reported: hook_peer.is_some(),
        });
        if super::resurrect::resume_target(pane) != before {
            self.mark_dirty();
        }
        Ok(())
    }

    /// Keep the reply an agent's hook ended its turn with, once [`Self::apply_agent_session`] took
    /// its word for the conversation. In a pane that lists conversations it belongs to the row of
    /// the one the hook runs in, and to no other.
    pub(super) fn store_hook_response(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        native_session: &str,
        response: crate::control::AgentResponsePayload,
    ) -> IntegrationResult<()> {
        super::responses::validate_payload(&response)?;
        let Some(pane) = self.pane(owner, pane_id) else {
            return Err(("pane-not-found", format!("pane {pane_id} not found")));
        };
        let reference = self
            .agent_runtimes_for(pane_id, pane)
            .into_iter()
            .map(|runtime| runtime.reference)
            .find(|reference| match &reference.slot {
                Some(slot) => {
                    pane.runtime
                        .rows
                        .iter()
                        .find(|row| row.has_key(slot))
                        .and_then(agent_reporting_session)
                        == Some(native_session)
                }
                None => true,
            });
        let Some(reference) = reference else {
            return Err((
                "conflict",
                format!("pane {pane_id} does not list this conversation"),
            ));
        };
        let native_session = self
            .response_native_session(&reference)
            .or_else(|| Some(native_session.to_string()));
        self.agent_responses
            .insert(reference, native_session, response);
        self.resolve_agent_waits();
        Ok(())
    }

    pub(super) fn apply_agent_integration(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        update: AgentIntegrationUpdate,
    ) -> std::result::Result<Option<ServerMessage>, (&'static str, String)> {
        let session_instance = self.instance_id.clone();
        let Some(pane) = self.pane_mut(owner, pane_id) else {
            return Err(("pane-not-found", format!("pane {pane_id} not found")));
        };
        if pane.generation != generation {
            return Err((
                "stale-generation",
                format!("pane {pane_id} generation does not match"),
            ));
        }
        let AgentIntegrationUpdate {
            response,
            agent,
            integration,
            state,
            reason,
            native_session,
            unless_quiet,
            ended,
            seq,
        } = update;
        if let Some(response) = response.as_ref() {
            super::responses::validate_payload(response)?;
            if state.is_none() {
                return Err((
                    "invalid-argument",
                    "a released report cannot include a response".into(),
                ));
            }
        }
        let response_session = native_session.clone();
        validate_unless_quiet(state, unless_quiet, ended)?;
        let report = state.map(|state| (state, reason, native_session));
        let previous_runtime = pane.runtime.clone();
        let previous = previous_runtime.integration.clone();
        let to_row = routes_to_row(pane, &integration, report.as_ref(), seq)?;
        if !to_row {
            validate_integration_update(pane, &integration, report.as_ref(), seq, pane_id)?;
        }
        let baseline = owner
            .is_none()
            .then(|| events::PaneRuntimeBaseline::capture(&session_instance, pane_id, pane));
        let before = pane.agent.agent_states(&previous_runtime);

        if to_row {
            match report {
                Some((state, reason, Some(native_session))) => {
                    pane.agent.row_reports.insert(
                        integration,
                        RowReport {
                            native_session,
                            // No screen speaks for a row, so only the agent's confirmation that
                            // the turn ended can end it: another hook may still send it on.
                            state: match unless_quiet {
                                Some(fallback) if ended => fallback,
                                _ => state,
                            },
                            reason: reason
                                .as_deref()
                                .and_then(|reason| clean_text(reason, PANE_STATUS_REASON_MAX_LEN)),
                            seq,
                        },
                    );
                }
                // A release, or a report that stopped naming its conversation: either way this
                // process no longer speaks for the row, which keeps its last state until the
                // publisher next says otherwise. Retired like an owner's token, so a delayed hook
                // from the same process can never come back - least of all as the pane's owner.
                _ => {
                    pane.agent.row_reports.remove(&integration);
                    pane.agent.retire_integration(integration);
                }
            }
            fold_row_reports(&mut pane.runtime.rows, &pane.agent.row_reports);
            end_launch_under_a_working_row(pane);
        } else if let Some((state, reason, native_session)) = report {
            let starts_run = state == protocol::AgentState::Working;
            pane.runtime.integration = Some(Box::new(build_integration_report(
                session_instance,
                pane_id,
                generation,
                pane,
                agent.as_deref(),
                integration,
                state,
                reason,
                native_session,
                unless_quiet,
                ended,
                seq,
                previous.as_deref(),
            )?));
            // A hook reports work when the agent is given some, which a loading screen is not.
            if starts_run {
                pane.agent.start_run();
            }
            // Settled now, not at the next poll: a confirmation with no screen to wait for, or a
            // dialog already up, says what the pane reads as straight away.
            let detected = pane.runtime.detected_agent.clone();
            pane.runtime.integration = settle_quiet_report(
                pane.runtime.integration.take(),
                screen_reading(&pane.runtime, detected.as_ref()),
                crate::runtime_metrics::unix_time_millis(),
            );
            // Published rows stay. A program listing several conversations keeps listing them
            // while hooks report on one; the publisher's stream, not this claim, owns their
            // lifetime, and withdraws them when it closes.
        } else {
            pane.agent.retire_integration(integration);
            // The agent's own word speaks for the pane again from this same change, so nothing
            // observes the pane in between with only its screen to go on.
            let pane_ref = protocol::PaneRef {
                session_instance,
                pane_id,
                generation,
            };
            let detected = pane.runtime.detected_agent.clone();
            pane.runtime.integration = None;
            pane.runtime.integration = program_report(pane, pane_ref, detected.as_ref());
        }
        // The row the report speaks for runs on the report's clock.
        restamp_row_clocks(
            &mut pane.runtime.rows,
            &protocol::rows_with_integration(&previous_runtime),
            pane.runtime.integration.as_deref(),
            unix_now_secs(),
        );
        pane.runtime.work_started_at = next_work_started_at(
            &previous_runtime,
            pane.runtime.status.as_ref(),
            pane.runtime.detected_agent.as_ref(),
            pane.runtime.integration.as_deref(),
            !pane.agent.launch_gates(&pane.runtime),
        );
        pane.agent.observe(before, &pane.runtime);
        pane.runtime.sequence = pane.runtime.sequence.wrapping_add(1);
        let state = pane.runtime.clone();
        let message = self.finish_pane_runtime_change(owner, pane_id, generation, state, baseline);
        if let Some(response) = response {
            // Sequence validation and incarnation observation above must both succeed first.
            if let Some(pane) = self.pane(owner, pane_id) {
                let reference = self
                    .agent_runtimes_for(pane_id, pane)
                    .into_iter()
                    .find(|runtime| {
                        if !to_row {
                            return runtime.reference.slot.is_none()
                                || protocol::occupant_native_session(
                                    &pane.runtime.rows,
                                    pane.runtime.integration.as_deref(),
                                    runtime.reference.slot.as_ref(),
                                ) == response_session;
                        }
                        runtime
                            .reference
                            .slot
                            .as_ref()
                            .and_then(|slot| pane.runtime.rows.iter().find(|row| row.has_key(slot)))
                            .and_then(agent_reporting_session)
                            == response_session.as_deref()
                    })
                    .map(|runtime| runtime.reference);
                if let Some(reference) = reference {
                    let native_session = self.response_native_session(&reference);
                    self.agent_responses
                        .insert(reference, native_session, response);
                }
            }
        }
        self.resolve_agent_waits();
        self.mark_dirty();
        Ok(Some(message))
    }

    /// Re-read agent definitions from this server's config and re-detect every pane against them.
    /// Re-read the launch policy a headless spawn obeys: `[[rules]]`, and the resolved
    /// interactive-shell and command-runner argv.
    ///
    /// Most of [`ServerSettings`](super::ServerSettings) is deliberately a startup snapshot - a
    /// log directory or a heartbeat timeout that changed under a running server would describe
    /// panes it already opened. Spawn policy is not like that: it describes the *next* pane, and
    /// a client applies the edited rules to its own spawns the moment config reloads. A server
    /// still placing panes by a rule the user deleted days ago would put the two endpoints back
    /// out of step, which is exactly what `pane::spawn_policy` exists to prevent.
    ///
    /// Read at the point of use rather than on a reload message, because the session this matters
    /// most for has no client to send one: a detached server nobody has attached to in a week
    /// would otherwise never hear that config changed.
    pub(super) fn reload_spawn_policy(&mut self) {
        let loaded = crate::config::load_config();
        crate::config::log_config_warnings(&loaded.warnings);
        if loaded.rejected {
            return;
        }
        let (shell, command_shell) = crate::platform::command::resolve_launch_argv(
            loaded.config.shell.as_deref(),
            loaded.config.command_shell.as_deref(),
            &crate::platform::command::ShellEnv::from_process(),
            loaded.config.login_shell,
        );
        self.settings.scrollback = loaded.config.scrollback;
        self.settings.split_width_multiplier = loaded.config.layout.split_width_multiplier;
        self.settings.shell_integration = loaded.config.shell_integration.mode;
        self.settings.login_shell = loaded.config.login_shell;
        self.apply_spawn_policy(loaded.config.rules, shell, command_shell);
    }

    /// The owner's interactive shell with shell integration applied, and the environment that
    /// integration needs, for a pane no client of the owner prepared: one restored from a
    /// snapshot, one a guest opened, or one a headless split started. Without integration, prompt readiness never arrives and
    /// every command waits for the fallback.
    pub(super) fn owner_interactive_shell(&self) -> (Vec<String>, Vec<(String, String)>) {
        let (shell, integration_env) =
            crate::platform::shell_integration::resolve_interactive_shell(
                Some(&self.settings.shell),
                &crate::platform::command::ShellEnv::from_process(),
                // `settings.shell` was resolved with `login_shell` already.
                crate::platform::command::LoginShell::Never,
                self.settings.shell_integration,
                &crate::platform::shell_integration::InjectionEnv::from_process(),
            );
        (shell.as_argv(), integration_env)
    }

    /// Re-read `[recording]` for the recording about to start, for the reason
    /// [`Self::reload_spawn_policy`] re-reads spawn policy: a detached server's startup config can
    /// be days old.
    pub(super) fn reload_recording_defaults(&mut self) {
        let loaded = crate::config::load_config();
        crate::config::log_config_warnings(&loaded.warnings);
        if !loaded.rejected {
            self.settings.recording = loaded.config.recording;
        }
    }

    /// Re-read `[remote]` peer trust (`identity` and `peers`) before validating a cross-machine
    /// asker address, so a long-lived session picks up newly configured peers without restarting.
    pub(super) fn reload_remote_peers(&mut self) {
        let loaded = crate::config::load_config();
        crate::config::log_config_warnings(&loaded.warnings);
        if !loaded.rejected {
            self.settings.remote_identity = loaded.config.remote.identity;
            self.settings.remote_peers = loaded.config.remote.peers;
        }
    }

    /// Adopt resolved spawn policy.
    ///
    /// Split from the config read for the same reason
    /// [`Self::apply_agent_definitions`] is: reading config under test would write into the
    /// process-wide scratch root every other test shares.
    pub(super) fn apply_spawn_policy(
        &mut self,
        rules: Vec<crate::config::RuleConfig>,
        shell: Vec<String>,
        command_shell: Vec<String>,
    ) {
        self.settings.rules = rules;
        self.settings.shell = shell;
        self.settings.command_shell = command_shell;
    }

    pub(super) fn reload_agent_definitions(&mut self) {
        let loaded = crate::config::load_config();
        crate::config::log_config_warnings(&loaded.warnings);
        if loaded.rejected {
            return;
        }
        self.apply_agent_definitions(super::agent_catalog(loaded.config.agents));
    }

    /// Adopt a resolved agent catalog and re-detect every live pane against it.
    ///
    /// Split from the config read so the swap can be driven directly: reading config under test
    /// would mean writing into the process-wide scratch root every other test shares.
    ///
    /// A no-op when the catalog is unchanged, which is what an ordinary config reload (a theme
    /// edit, a keybinding) amounts to. When it did change, every pane's detection scratch is
    /// dropped: the cached answer, the sweep-skipping probe, and the held state all describe panes
    /// read through the *previous* definitions, and a pane whose agent an edit just renamed or
    /// stopped recognizing would otherwise keep its stale identity until its foreground program
    /// happened to change. Re-detection broadcasts, so every attached client converges on the same
    /// identity and state rather than each reading its own config.
    pub(super) fn apply_agent_definitions(
        &mut self,
        agents: std::sync::Arc<crate::agent_detection::AgentCatalog>,
    ) {
        if agents == self.settings.agents {
            return;
        }
        let previous = std::mem::replace(&mut self.settings.agents, agents);
        let tracks_snapshot_agents = self.settings.resurrect
            && self.settings.resurrect_agents != crate::config::RestoreMode::Never;
        // Captured before resetting detection, so a catalog reload that stops recognizing an
        // agent still dirties a clean snapshot carrying a row-derived resume target.
        let mut previous_resumes = Vec::new();
        for (&id, pane) in &mut self.panes {
            if tracks_snapshot_agents {
                previous_resumes.push((id, super::resurrect::resume_target(pane)));
            }
            // Keep the old runtime and references as the baseline. Observation reconciles
            // occupants that actually changed and keeps surviving agents' run histories.
            let changed_at = pane.agent.summary_changed_at;
            pane.agent.reset_detection();
            pane.agent.summary_changed_at = changed_at;
            // Whatever is named next was running before this reload; holding back its work as a
            // launch would end a run in flight.
            pane.agent.adopting = true;
        }
        let mut scan = LazyProcessScan::default();
        let support =
            |catalog: &AgentCatalog, id: &str| catalog.by_id(id).map(|agent| agent.follow_ups);
        let panes: Vec<_> = self
            .panes
            .iter()
            .map(|(&id, pane)| (id, pane.generation, pane.runtime.sequence))
            .collect();
        for (id, generation, sequence) in panes {
            self.sync_pane_runtime_inner(None, id, generation, true, &mut scan);
            // A runtime change already sent the new records. A definition-only change
            // needs its own sequence so attached clients accept the update.
            let pane = self.panes.get_mut(&id).unwrap();
            if pane.runtime.sequence == sequence
                && pane.agent.references.values().any(|tracked| {
                    support(&previous, &tracked.identity)
                        != support(&self.settings.agents, &tracked.identity)
                })
            {
                pane.runtime.sequence = sequence.wrapping_add(1);
                let state = pane.runtime.clone();
                let message = self.finish_pane_runtime_change(None, id, generation, state, None);
                self.broadcast_control(&message);
            }
        }
        if previous_resumes.into_iter().any(|(id, before)| {
            self.panes
                .get(&id)
                .is_some_and(|pane| super::resurrect::resume_target(pane) != before)
        }) {
            self.mark_dirty();
        }
    }

    /// When [`Self::poll_pane_runtime`] next has panes to look at.
    pub(super) fn runtime_poll_deadline(&self) -> Option<Instant> {
        (!self.panes.is_empty() || !self.local_panes.is_empty())
            .then(|| self.last_runtime_poll + RUNTIME_POLL_INTERVAL)
    }

    pub(super) fn poll_pane_runtime(&mut self) {
        self.flush_program_status();
        let completed = self.pending_process_scan.as_ref().and_then(|pending| {
            match pending.try_recv() {
                Ok(scan) => Some(scan),
                Err(mpsc::TryRecvError::Empty) => None,
                // A failed spawn or worker falls back to the synchronous path.
                Err(mpsc::TryRecvError::Disconnected) => Some(LazyProcessScan::default()),
            }
        });
        if completed.is_some() {
            self.pending_process_scan = None;
        }
        let due = self.last_runtime_poll.elapsed() >= RUNTIME_POLL_INTERVAL;
        if due {
            self.last_runtime_poll = Instant::now();
            self.flush_pane_titles();
        } else if completed.is_none() {
            return;
        }
        // Only the process table crosses threads. Recheck the live panes, their foreground
        // groups and candidate PIDs on the server when the table arrives.
        let mut scan = completed.unwrap_or_else(LazyProcessScan::for_poll);
        let needs_poll = |pane: &ServerPane| {
            pane.pty.is_some()
                && (due
                    || pane
                        .agent
                        .probe
                        .as_ref()
                        .is_some_and(|probe| process_probe_is_stale(pane, probe)))
        };
        let panes: Vec<_> = self
            .panes
            .iter()
            .filter(|(_, pane)| needs_poll(pane))
            .map(|(&id, pane)| (id, pane.generation))
            .collect();
        for (id, generation) in panes {
            self.sync_pane_runtime_inner(None, id, generation, true, &mut scan);
        }
        let local_panes: Vec<_> = self
            .local_panes
            .iter()
            .filter(|(_, pane)| needs_poll(pane))
            .map(|(&(owner, id), pane)| (owner, id, pane.generation))
            .collect();
        for (owner, id, generation) in local_panes {
            self.sync_pane_runtime_inner(Some(owner), id, generation, true, &mut scan);
        }
        if self.pending_process_scan.is_none()
            && let Some(mut work) = scan.requested()
        {
            let (send, receive) = mpsc::channel();
            self.pending_process_scan = Some(receive);
            let wake = self.loop_wake();
            let _ = std::thread::Builder::new()
                .name("rozi-process-scan".into())
                .spawn(move || {
                    work.get();
                    if send.send(work).is_ok() {
                        wake.wake();
                    }
                });
        }
        self.reconcile_sleep_policy();
    }

    /// Record `pane-title-changed` for every shared pane whose title has held still long enough,
    /// coalescing the intermediate values a program animates through.
    pub(super) fn flush_pane_titles(&mut self) {
        if self.panes.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut settled = Vec::new();
        for (&pane_id, pane) in &mut self.panes {
            if let Some((previous, title)) = pane.event_watch.title.settle(now) {
                settled.push((pane_id, previous, title));
            }
        }
        for (pane_id, previous, title) in settled {
            self.record_pane_title_changed(pane_id, previous, title);
        }
    }

    /// Note input a person wrote into a session pane. The screen is read only
    /// when this agent can still be at a startup prompt. People type into a
    /// running agent at keystroke rate, and that read is the whole detection
    /// pass.
    pub(super) fn note_human_pane_input(&mut self, pane_id: PaneId) {
        let input_at = Instant::now();
        self.agent_requests.note_pane_input(pane_id);
        if self
            .panes
            .get(&pane_id)
            .is_none_or(|pane| !may_show_startup_prompt(pane))
        {
            return;
        }
        let agents = self.settings.agents.clone();
        if let Some(pane) = self.panes.get_mut(&pane_id) {
            note_startup_prompt_input(pane, &agents, input_at);
        }
    }

    /// Recompute `pane_id`'s runtime state and broadcast a
    /// [`ServerMessage::PaneRuntimeChanged`] if it changed. `generation` must match the pane's
    /// current generation - a stale caller (e.g. a queued event racing a respawn) is a silent
    /// no-op, matching every other per-pane event handler in this module.
    pub(super) fn sync_pane_runtime(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
    ) {
        self.sync_pane_runtime_inner(
            owner,
            pane_id,
            generation,
            false,
            &mut LazyProcessScan::default(),
        );
    }

    pub(super) fn sync_pane_runtime_inner(
        &mut self,
        owner: Option<ClientId>,
        pane_id: PaneId,
        generation: u64,
        detect_agent: bool,
        scan: &mut LazyProcessScan,
    ) {
        // Cloned before the pane borrow: detection reads the session's whole agent catalog, which
        // lives on the server rather than the pane.
        let agents = self.settings.agents.clone();
        let session_instance = self.instance_id.clone();
        let tracks_snapshot = owner.is_none() && self.settings.resurrect;
        let tracks_snapshot_foreground = tracks_snapshot
            && self.settings.resurrect_foreground != crate::config::RestoreMode::Never;
        let tracks_snapshot_agents =
            tracks_snapshot && self.settings.resurrect_agents != crate::config::RestoreMode::Never;
        let history_leased = owner.is_none() && self.agent_history.contains_key(&pane_id);
        let Some(pane) = self.pane_mut(owner, pane_id) else {
            return;
        };
        if pane.generation != generation {
            return;
        }
        // Captured before `compute_pane_runtime`, because a process sweep can invalidate
        // `row_resume` or clear `retained_resume` even when `pane.runtime` stays equal.
        let saved_resume = tracks_snapshot_agents.then(|| super::resurrect::resume_target(pane));
        pane.agent.history_frozen = history_leased;
        let inspector = PlatformProcessInspector::default();
        let pane_ref = protocol::PaneRef {
            session_instance: session_instance.clone(),
            pane_id,
            generation,
        };
        let mut next = compute_pane_runtime(
            pane,
            Some(pane_ref),
            &inspector,
            detect_agent.then(|| agents.as_ref()),
            scan,
        );
        // A report built from the agent's own status follows the agent by itself.
        let integration_replaced = hook_owner(&next).is_some_and(|integration| {
            integration_has_strong_replacement_evidence(integration, &next)
        });
        if integration_replaced && let Some(integration) = next.integration.take() {
            pane.agent.retire_integration(integration.integration);
            let mut previous = pane.runtime.clone();
            previous.work_started_at = None;
            next.work_started_at = next_work_started_at(
                &previous,
                next.status.as_ref(),
                next.detected_agent.as_ref(),
                None,
                !pane.agent.launch_gates(&next),
            );
        }
        // A snapshot must stop offering a conversation the pane has visibly left.
        let resume_ended = pane
            .agent
            .retained_resume
            .as_ref()
            .is_some_and(|retained| conversation_ended(retained, &next));
        if resume_ended {
            pane.agent.retained_resume = None;
        }
        if next == pane.runtime {
            let snapshot_resume_changed =
                saved_resume.is_some_and(|saved| saved != super::resurrect::resume_target(pane));
            if resume_ended || snapshot_resume_changed {
                self.mark_dirty();
            }
            return;
        }
        let baseline = owner
            .is_none()
            .then(|| events::PaneRuntimeBaseline::capture(&session_instance, pane_id, pane));
        let before = pane.agent.agent_states(&pane.runtime);
        let snapshot_foreground_changed = tracks_snapshot_foreground
            && pane.launch.is_none()
            && resurrection_foreground_changed(&pane.runtime, &next);
        // Every snapshotted pane saves the directory it restores into, whatever it runs and
        // whether its command is recorded, and process inspection can move it with nothing
        // printed. Compared as saved, so a change the snapshot would not write dirties nothing.
        let saved_cwd = tracks_snapshot.then(|| pane.spawnable_cwd());
        pane.agent.observe(before, &next);
        pane.runtime = next.clone();
        let snapshot_cwd_changed = saved_cwd.is_some_and(|saved| saved != pane.spawnable_cwd());
        let snapshot_resume_changed =
            saved_resume.is_some_and(|saved| saved != super::resurrect::resume_target(pane));
        let message = self.finish_pane_runtime_change(owner, pane_id, generation, next, baseline);
        if let Some(owner) = owner {
            self.enqueue(owner, Target::Client(owner), message);
        } else {
            self.broadcast_control(&message);
        }
        if snapshot_foreground_changed
            || snapshot_cwd_changed
            || snapshot_resume_changed
            || integration_replaced
            || resume_ended
        {
            // PTY output normally dirties a snapshot first, but the process inspector can learn
            // the command, its argv, or the agent identity under already-published rows after that
            // output has already been persisted. Keep the metadata change dirty so a later detach
            // or shutdown cannot retain the earlier, incomplete snapshot.
            self.mark_dirty();
        }
        self.resolve_agent_waits();
    }
}

struct PathRuntime {
    cwd: Option<String>,
    cwd_host: Option<String>,
    display_path: Option<String>,
    project_root: Option<String>,
    git_branch: Option<String>,
    repository: Option<String>,
    cwd_source: PaneCwdSource,
}

/// The Git project holding a server-local `cwd`: its root, the primary checkout when that root is
/// a linked worktree, and the branch it has checked out. Reads a handful of small files, so it is
/// cheap enough to run on every poll that asks.
fn local_project(cwd: &str) -> Option<protocol::RowProject> {
    let root = crate::platform::paths::discover_project_root(cwd)?;
    Some(protocol::RowProject {
        repository: crate::platform::paths::primary_checkout(&root),
        branch: crate::platform::paths::head_branch(&root),
        root,
    })
}

fn derive_path_runtime(
    pane: &mut ServerPane,
    reported: Option<&TerminalWorkingDirectory>,
    inspector: &impl ProcessInspector,
) -> PathRuntime {
    let (cwd, cwd_host, cwd_source) = resolve_cwd(pane, reported, inspector);
    let cwd_changed = !cwd_unchanged(&cwd, &pane.runtime.cwd) || cwd_host != pane.runtime.cwd_host;
    let display_path_missing = cwd.is_some() && pane.runtime.display_path.is_none();
    let display_path = if cwd_changed || display_path_missing {
        match (cwd.as_deref(), cwd_host.as_deref()) {
            (Some(cwd), None) => Some(crate::platform::paths::display_cwd(cwd)),
            // The session server cannot inspect a nested remote host's filesystem or home.
            (Some(cwd), Some(_)) => Some(cwd.to_string()),
            (None, _) => None,
        }
    } else {
        pane.runtime.display_path.clone()
    };

    // A nested remote cwd belongs to a filesystem whose Git state this server cannot inspect.
    let git_stale = pane
        .last_git_read
        .is_none_or(|at| at.elapsed() >= GIT_REFRESH);
    let (project_root, git_branch, repository) = if cwd_changed || git_stale {
        pane.last_git_read = Some(Instant::now());
        match (cwd.as_deref(), cwd_host.as_deref()) {
            (Some(cwd), None) => match local_project(cwd) {
                Some(project) => (Some(project.root), project.branch, project.repository),
                None => (None, None, None),
            },
            _ => (None, None, None),
        }
    } else {
        (
            pane.runtime.project_root.clone(),
            pane.runtime.git_branch.clone(),
            pane.runtime.repository.clone(),
        )
    };

    PathRuntime {
        cwd,
        cwd_host,
        display_path,
        project_root,
        git_branch,
        repository,
        cwd_source,
    }
}

/// Refresh expensive process-based identity only when its probe is stale. Screen state is read on
/// every poll so agent transitions and run clocks do not wait for the identity refresh interval.
pub(super) fn derive_detected_agent(
    pane: &mut ServerPane,
    agents: Option<&AgentCatalog>,
    foreground_program: Option<&str>,
    agent_processes: Option<&AgentProcessSet>,
    process_refreshed: bool,
) -> Option<DetectedAgent> {
    // The sweep that notices a process leaving runs once, and a publisher's rows outlive that
    // process by up to a poll of its own. So what the pane runs is followed under rows too, or a
    // withdrawn row would hand the pane back to an agent that is long gone.
    if process_refreshed && let Some(agents) = agents {
        refresh_agent_identity(pane, agents, foreground_program, agent_processes);
    }
    // An agent publisher's rows describe all its sessions, while screen detection sees only the
    // session in view. Activity rows say nothing about the pane's agent, so they leave it alone.
    // Rows still own the state, while the live screen continues to supply blocker metadata for the
    // active conversation on screen.
    let agent_rows = crate::session::protocol::agent_rows_with_integration(&pane.runtime);
    if !agent_rows.is_empty() {
        pane.agent.hold = None;
        pane.agent.read = None;
        let blocker = read_screen_blocker(pane, agents);
        let aggregate = crate::session::protocol::aggregate_row_state(&agent_rows);
        // Resolve the agent from the process sweep's current identity rather than reusing
        // `runtime.detected_agent`: rows can arrive before the first sweep runs (for example, in
        // a detached session), and an agent can exit or change while stale rows still linger.
        let agent = match agents {
            Some(agents) => pane
                .agent
                .identity
                .as_deref()
                .and_then(|id| agents.by_id(id))
                .map(|definition| definition.identity.clone()),
            None => pane
                .runtime
                .detected_agent
                .as_ref()
                .map(|previous| previous.agent.clone()),
        };
        return agent.zip(aggregate).map(|(agent, state)| DetectedAgent {
            blocker,
            agent,
            state,
        });
    }
    pane.agent.blocker_read = None;
    let Some(agents) = agents else {
        return pane.runtime.detected_agent.clone();
    };
    read_agent_state(pane, agents)
}

/// Note which agent a fresh process sweep names in the pane, and whether that is a new launch.
fn refresh_agent_identity(
    pane: &mut ServerPane,
    agents: &AgentCatalog,
    foreground_program: Option<&str>,
    agent_processes: Option<&AgentProcessSet>,
) {
    let adopting = std::mem::take(&mut pane.agent.adopting);
    let named = identify_pane_agent(pane, agents, foreground_program, agent_processes);
    let identity = named
        .as_ref()
        .map(|named| named.definition.id().to_string());
    let relaunched = named.as_ref().is_some_and(|named| named.relaunched);
    let prompted = named.as_ref().is_some_and(|named| named.prompted);
    let launched = identity != pane.agent.identity || relaunched;
    if launched {
        pane.agent.withdrawn_rows.clear();
        // A replaced agent process is a new conversation until something names it, even when the
        // shell's prompt never showed in between. An agent reload re-adopts the same process.
        if !adopting && (relaunched || pane.agent.identity.is_some()) {
            pane.agent.retained_resume = None;
        }
        update_row_resume_on_launch(pane, identity.as_deref(), relaunched);
        let launch = identity.is_some() && !adopting;
        // A prompt on the command line is a run from the start, loading screen and all.
        pane.agent.launch = (launch && !prompted).then(super::AgentLaunch::default);
        // Any launch, prompted or not, can still open on a trust or sign-in dialog before it
        // settles.
        pane.agent.startup_prompt = launch.then(super::AgentLaunch::default);
        if launch {
            pane.agent.launches = pane.agent.launches.wrapping_add(1);
        }
        if !adopting {
            pane.agent.pending_startup_answer = None;
        }
        // What the screen said about the previous program does not describe this one. Held
        // over, its `working` would outlast the new loading screen and then end as a run.
        pane.agent.read = None;
        pane.agent.blocker_read = None;
        // A new agent's notice is its own: an identical reset text, such as a countdown, must not
        // inherit the moment the previous one was first seen.
        pane.agent.usage_limit = None;
        pane.agent.hold = None;
        pane.agent.settled = None;
        pane.agent.identity = identity;
    }
    // The process a launch was first seen as stays the anchor while it lives: the sweep may
    // name one of its namesake children instead, and that child exiting is not a restart.
    // A name-only record gives way to the first real process seen, which is better evidence.
    let anchored = !launched && pane.agent.process.as_ref().is_some_and(|p| p.pid != 0);
    if !anchored {
        pane.agent.process = named.map(|named| named.process);
    }
}

/// Bind unclaimed pre-sweep agent rows to the first agent discovered in the pane, or mark
/// lingering agent-row publishers stale once an agent exits, relaunches, or changes.
fn update_row_resume_on_launch(
    pane: &mut ServerPane,
    next_identity: Option<&str>,
    relaunched: bool,
) {
    let mut publishers: HashMap<String, u64> = pane
        .runtime
        .rows
        .iter()
        .filter(|row| row.is_agent())
        .map(|row| {
            let epoch = pane
                .agent
                .publisher_epochs
                .get(&row.publisher)
                .copied()
                .unwrap_or(0);
            (row.publisher.clone(), epoch)
        })
        .collect();
    for (id, standby) in &pane.agent.standby_rows {
        publishers.entry(id.clone()).or_insert(standby.epoch);
    }
    if publishers.is_empty() {
        pane.agent.row_resume = super::RowResumeOwner::Unbound;
        return;
    }
    let invalidated = relaunched
        || pane.agent.identity.is_some()
        || matches!(
            &pane.agent.row_resume,
            super::RowResumeOwner::Bound(bound) if next_identity != Some(bound.as_str())
        );
    if invalidated {
        pane.agent.row_resume.mark_stale(publishers);
        return;
    }
    if matches!(pane.agent.row_resume, super::RowResumeOwner::Unbound)
        && let Some(id) = next_identity
    {
        pane.agent.row_resume = super::RowResumeOwner::Bound(id.to_string());
    }
}

fn runtime_state_changed(candidate: &PaneRuntimeState, current: &PaneRuntimeState) -> bool {
    candidate.link_launch != current.link_launch
        || !cwd_unchanged(&candidate.cwd, &current.cwd)
        || candidate.cwd_host != current.cwd_host
        || candidate.display_path != current.display_path
        || candidate.project_root != current.project_root
        || candidate.git_branch != current.git_branch
        || candidate.repository != current.repository
        || candidate.cwd_source != current.cwd_source
        || candidate.command_phase != current.command_phase
        || candidate.foreground_program != current.foreground_program
        || candidate.foreground_shell != current.foreground_shell
        || candidate.foreground_programs != current.foreground_programs
        || candidate.foreground_executable != current.foreground_executable
        || candidate.foreground_arguments != current.foreground_arguments
        || candidate.foreground_pid != current.foreground_pid
        || candidate.last_exit_status != current.last_exit_status
        || candidate.status != current.status
        || candidate.detected_agent != current.detected_agent
        || candidate.agent_launch != current.agent_launch
        || candidate.work_started_at != current.work_started_at
        || candidate.integration != current.integration
        || candidate.drag_and_drop != current.drag_and_drop
        || candidate.command != current.command
}

/// Whether runtime metadata used to reconstruct an observed foreground command changed.
///
/// This is intentionally narrower than [`runtime_state_changed`]. Agent status, Git state, and
/// display paths are useful to clients but do not change resurrection metadata.
fn resurrection_foreground_changed(
    current: &PaneRuntimeState,
    candidate: &PaneRuntimeState,
) -> bool {
    current.cwd_host != candidate.cwd_host
        || current.command_phase != candidate.command_phase
        || current.foreground_program != candidate.foreground_program
        || current.foreground_executable != candidate.foreground_executable
        || current.foreground_arguments != candidate.foreground_arguments
}

/// [`compute_pane_runtime`] for a pane with no reference, whose agent's own status is left alone.
#[cfg(test)]
fn compute_runtime_state(
    pane: &mut ServerPane,
    inspector: &impl ProcessInspector,
    agents: Option<&AgentCatalog>,
    scan: &mut LazyProcessScan,
) -> PaneRuntimeState {
    compute_pane_runtime(pane, None, inspector, agents, scan)
}

/// Build the candidate [`PaneRuntimeState`] for `pane`, bumping `sequence` past its previous value
/// only when some other field actually differs (a no-op recompute must not burn a sequence number,
/// or every idle heartbeat tick would look like a change to clients). With `pane_ref`, the agent's
/// own OSC 7501 status speaks for the pane while no hook does; see [`program_report`].
fn compute_pane_runtime(
    pane: &mut ServerPane,
    pane_ref: Option<protocol::PaneRef>,
    inspector: &impl ProcessInspector,
    agents: Option<&AgentCatalog>,
    scan: &mut LazyProcessScan,
) -> PaneRuntimeState {
    let semantic = pane.screen().semantic_state();
    let command_phase = witnessed_command_phase(
        pane,
        inspector,
        PaneCommandPhase::from(semantic.command_phase),
    );
    let last_exit_status = match command_phase {
        PaneCommandPhase::Completed { exit_status } => {
            exit_status.or(pane.runtime.last_exit_status)
        }
        _ => pane.runtime.last_exit_status,
    };
    // A shell without OSC 133 integration never reports a per-command exit status; once the whole
    // pane exits, its own exit code is at least as informative a fallback as leaving this `None`.
    let last_exit_status = last_exit_status.or(pane.exited);
    let path = derive_path_runtime(pane, semantic.cwd.as_ref(), inspector);
    let ProcessEvidence {
        foreground_job,
        agent_processes,
        refreshed: process_refreshed,
    } = foreground_job_evidence(
        pane,
        inspector,
        command_phase,
        semantic.executable.as_deref(),
        agents.is_some(),
        scan,
    );
    let agent_processes = with_escaped_agents(
        agent_processes,
        pane.runtime_marker.as_deref(),
        semantic.executable.as_deref(),
        agents,
        inspector,
        scan,
    );
    let foreground =
        derive_foreground_evidence(semantic.executable.as_deref(), foreground_job.as_ref());
    // How the foreground program was invoked - where it lives when its name cannot find it, and
    // the arguments it was given. Read afresh every poll while something is running, because the
    // program name is not enough to tell two runs apart: `sleep 1 && sleep 444` never changes it,
    // and a cached answer would describe the run that already finished. A pane sitting at its
    // prompt is not running anything worth replaying, so it reads nothing at all.
    let (foreground_executable, foreground_arguments) = match command_phase {
        PaneCommandPhase::Executing | PaneCommandPhase::Unknown => foreground_launch(
            pane,
            foreground.program.as_deref(),
            foreground.launch.as_ref(),
        ),
        PaneCommandPhase::Prompt | PaneCommandPhase::Input | PaneCommandPhase::Completed { .. } => {
            (None, Vec::new())
        }
    };
    let foreground_pid = matches!(
        command_phase,
        PaneCommandPhase::Executing | PaneCommandPhase::Unknown
    )
    .then(|| foreground_job.as_ref().map(|job| job.process_group_id))
    .flatten();
    let detected_agent = derive_detected_agent(
        pane,
        agents,
        foreground.program.as_deref(),
        agent_processes.as_ref(),
        process_refreshed,
    );
    if pane_ref.is_some() {
        let snapshot = pane.screen().program_status_snapshot();
        let launch = pane.agent.launches;
        pane.agent.program_fence.observe(launch, &snapshot);
    }
    let integration = match pane_ref {
        Some(pane_ref) if hook_owner(&pane.runtime).is_none() => {
            program_report(pane, pane_ref, detected_agent.as_ref())
        }
        _ => settle_quiet_report(
            pane.runtime.integration.clone(),
            screen_reading(&pane.runtime, detected_agent.as_ref()),
            crate::runtime_metrics::unix_time_millis(),
        ),
    };

    // Rows' states say nothing about what the pane's own launch is loading.
    if !pane
        .runtime
        .rows
        .iter()
        .any(protocol::PublishedRow::is_agent)
    {
        let semantic_state = crate::session::protocol::effective_semantic_agent_state(
            integration.as_deref(),
            pane.runtime.status.as_ref(),
            detected_agent.as_ref(),
        );
        advance_launch(&mut pane.agent.launch, semantic_state);
        advance_startup_prompt(&mut pane.agent.startup_prompt, semantic_state);
    }
    let work_started_at = next_work_started_at(
        &pane.runtime,
        pane.runtime.status.as_ref(),
        detected_agent.as_ref(),
        integration.as_deref(),
        !pane.agent.launch_gates(&pane.runtime),
    );
    let foreground_shell = foreground
        .program
        .as_deref()
        .is_some_and(|program| is_pane_shell(pane, program));
    // Generation belongs to the layout. A link needs the identity of this particular
    // process, allocated by the server and unchanged by subsequent runtime polls.
    static NEXT_LAUNCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let link_launch = pane.runtime.link_launch.or_else(|| {
        pane.pty
            .as_ref()
            .map(|_| NEXT_LAUNCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    });
    let mut candidate = PaneRuntimeState {
        link_launch,
        cwd: path.cwd,
        cwd_host: path.cwd_host,
        display_path: path.display_path,
        project_root: path.project_root,
        git_branch: path.git_branch,
        repository: path.repository,
        cwd_source: path.cwd_source,
        command_phase,
        foreground_pid,
        foreground_program: foreground.program,
        foreground_shell,
        foreground_programs: foreground.programs.into_boxed_slice(),
        foreground_executable,
        foreground_arguments,
        last_exit_status,
        status: pane.runtime.status.clone(),
        detected_agent,
        agent_launch: pane.agent.launches,
        work_started_at,
        // Owned by `report_pane_rows`, which is the only writer; a recompute carries them.
        rows: pane.runtime.rows.clone(),
        integration,
        // Owned by the recorder; a recompute carries it.
        recording: pane.runtime.recording,
        drag_and_drop: pane.screen().drag_and_drop_registration().into(),
        command: None,
        sequence: pane.runtime.sequence,
    };
    candidate.command = super::command::sync(pane, &candidate);
    let changed = runtime_state_changed(&candidate, &pane.runtime);
    PaneRuntimeState {
        sequence: if changed {
            pane.runtime.sequence.wrapping_add(1)
        } else {
            pane.runtime.sequence
        },
        ..candidate
    }
}

/// The command phase the pane's shell integration marks, unless the terminal belongs to a program
/// other than a shell.
///
/// Only a shell sits at a prompt, but any program can write the marks. Devin CLI writes a whole
/// command's worth around each of its turns, so its pane read as back at a prompt with no program
/// running: the agent vanished at the end of every turn, and with it the request it had just
/// answered. While the marks claim a prompt or a finished command, the process group the kernel
/// holds in the foreground decides; one led by anything but a shell is still executing.
///
/// The group is read every poll, its leader only when the group or the marked phase changes. The
/// group alone cannot key it: `exec` turns a shell into another program under the same process and
/// group, so a command starting, or any new mark, looks at the leader again. Without a foreground
/// group to read, as on Windows, the marks stand.
pub(super) fn witnessed_command_phase(
    pane: &mut ServerPane,
    inspector: &impl ProcessInspector,
    phase: PaneCommandPhase,
) -> PaneCommandPhase {
    if matches!(
        phase,
        PaneCommandPhase::Executing | PaneCommandPhase::Unknown
    ) {
        pane.agent.prompt_witness = None;
        return phase;
    }
    let Some(pty) = pane.pty.as_ref() else {
        return phase;
    };
    let Some(group) = foreground_group(pty) else {
        return phase;
    };
    let shell = match pane.agent.prompt_witness {
        Some((witnessed, marked, shell)) if witnessed == group && marked == phase => shell,
        _ => {
            let shell = inspector
                .foreground_process(pty)
                .is_none_or(|leader| is_pane_shell(pane, &leader.name));
            pane.agent.prompt_witness = Some((group, phase, shell));
            shell
        }
    };
    if shell {
        phase
    } else {
        PaneCommandPhase::Executing
    }
}

#[cfg(unix)]
fn foreground_group(pty: &super::ServerPty) -> Option<i32> {
    pty.foreground_process_group_id()
}

#[cfg(not(unix))]
fn foreground_group(_pty: &super::ServerPty) -> Option<i32> {
    None
}

/// Whether `program` is a shell in `pane`: a common shell, or the one this
/// server launched the pane with, which only this host can name.
fn is_pane_shell(pane: &ServerPane, program: &str) -> bool {
    let program = normalized_program_name(program);
    crate::pane::launch::is_common_shell(&program)
        || pane
            .shell
            .first()
            .is_some_and(|shell| normalized_program_name(shell) == program)
}

struct ForegroundEvidence {
    program: Option<String>,
    programs: Vec<String>,
    launch: Option<ForegroundLaunch>,
}

/// What one poll learned about a pane's processes.
struct ProcessEvidence {
    /// The foreground process group, for navigation and launch metadata.
    foreground_job: Option<ForegroundJob>,
    /// The processes the pane's agent may be among, read only when `refreshed`.
    agent_processes: Option<AgentProcessSet>,
    /// This poll swept the processes afresh, so agent identity is due a refresh too.
    refreshed: bool,
}

/// Refresh the complete foreground process group on command changes and at the slower process
/// cadence, reusing it between polls. The group walk is shared by navigation and agent detection;
/// a platform without foreground groups reads the agent's processes from the same scan instead.
fn foreground_job_evidence(
    pane: &mut ServerPane,
    inspector: &impl ProcessInspector,
    command_phase: PaneCommandPhase,
    shell_program: Option<&str>,
    allow_refresh: bool,
    scan: &mut LazyProcessScan,
) -> ProcessEvidence {
    let evidence = |foreground_job, agent_processes, refreshed| ProcessEvidence {
        foreground_job,
        agent_processes,
        refreshed,
    };
    let active = matches!(
        command_phase,
        PaneCommandPhase::Executing | PaneCommandPhase::Unknown
    );
    let leader = active
        .then(|| {
            pane.pty
                .as_ref()
                .and_then(|pty| inspect_foreground_leader(pty, inspector))
        })
        .flatten();
    let leader_program = derive_foreground_evidence(shell_program, leader.as_ref()).program;
    let probe = AgentProbe {
        foreground_program: leader_program,
        command_phase,
    };
    let changed = pane.agent.probe.as_ref().is_none_or(|last| *last != probe);
    if changed {
        pane.agent.foreground_job = None;
        pane.agent.hold = None;
    }
    if !allow_refresh {
        return evidence(leader, None, false);
    }
    if !active {
        remember_process_probe(pane, probe, None);
        return evidence(None, None, changed);
    }
    // A changed program or phase still gets immediate, complete evidence.
    if !process_probe_is_stale(pane, &probe) || scan.defer_refresh(changed) {
        return evidence(pane.agent.foreground_job.clone().or(leader), None, false);
    }

    let observed = pane
        .pty
        .as_ref()
        .and_then(|pty| inspector.foreground_job_in(pty, scan.get()))
        .or(leader);
    let agent_processes = match pane.pty.as_ref() {
        Some(pty) => inspector.agent_processes_in(pty, scan.get(), observed.as_ref()),
        None => observed.as_ref().map(AgentProcessSet::from_foreground_job),
    };
    remember_process_probe(pane, probe, observed.clone());
    evidence(observed, agent_processes, true)
}

/// `set` with the agents started from its pane that left the pane's process tree, found by the
/// pane's `marker`.
///
/// Git for Windows' bash can start a program outside its own tree, such as an npm shim run from a
/// forked shell that then exits. Each escaped process that is the outermost of its own tree is
/// attached under the pane's root, so naming the agent weighs it like any other descendant: two
/// unrelated agents are as ambiguous whether they escaped or not.
///
/// An agent in the tree does not settle it, because it may be a background job while the program
/// in use escaped. Only the shell reporting that very agent does, and then the lookup, which reads
/// other processes, is skipped. It is also skipped for anything but a descendant tree, and for a
/// pane spawned without a marker.
fn with_escaped_agents(
    set: Option<AgentProcessSet>,
    marker: Option<&str>,
    shell_program: Option<&str>,
    agents: Option<&AgentCatalog>,
    inspector: &impl ProcessInspector,
    scan: &mut LazyProcessScan,
) -> Option<AgentProcessSet> {
    let mut set = set?;
    let (Some(marker), Some(agents)) = (marker, agents) else {
        return Some(set);
    };
    let corroborated = shell_program
        .and_then(|program| agents.by_name(program))
        .is_some_and(|reported| {
            set.processes.iter().any(|observed| {
                crate::agent_detection::process_is_agent(agents, &observed.process, reported.id())
            })
        });
    if set.topology != ProcessTopology::DescendantTree || corroborated {
        return Some(set);
    }
    let escaped = inspector.marked_processes_in(
        scan.get(),
        &set,
        marker,
        &|image| crate::agent_detection::may_be_agent_image(agents, image),
        &|process| crate::agent_detection::is_agent_process(agents, process),
    );
    // A lookup cut short leaves the pane's agent unknown, just as a tree cut short does.
    let Some(escaped) = escaped else {
        set.complete = false;
        return Some(set);
    };
    for mut observed in escaped {
        if set.contains(observed.process.pid, observed.process.started) {
            continue;
        }
        observed.parent_pid.get_or_insert(set.root_pid);
        set.processes.push(observed);
    }
    Some(set)
}

fn process_probe_is_stale(pane: &ServerPane, probe: &AgentProbe) -> bool {
    pane.agent.probe.as_ref() != Some(probe)
        || pane
            .agent
            .detected_at
            .is_none_or(|at| at.elapsed() >= AGENT_DETECT_REFRESH)
}

fn remember_process_probe(
    pane: &mut ServerPane,
    probe: AgentProbe,
    foreground_job: Option<ForegroundJob>,
) {
    pane.agent.probe = Some(probe);
    pane.agent.detected_at = Some(Instant::now());
    pane.agent.foreground_job = foreground_job;
}

fn inspect_foreground_leader(
    pty: &super::ServerPty,
    inspector: &impl ProcessInspector,
) -> Option<ForegroundJob> {
    let process = inspector.foreground_process(pty)?;
    Some(ForegroundJob {
        process_group_id: process.pid,
        processes: vec![process],
    })
}

/// Keep logical command identity, sampled process identities, and replay evidence distinct.
///
/// A shell-reported script name remains logical identity when it matches an inspected member's
/// executable or argv. Otherwise a platform with argv evidence can replace an alias/function name
/// with the foreground group leader. `programs` always retains every observed group member so
/// split-aware routing does not depend on choosing one "real" input process from a pipeline.
fn derive_foreground_evidence(
    shell_program: Option<&str>,
    job: Option<&ForegroundJob>,
) -> ForegroundEvidence {
    let selected = select_foreground_process(shell_program, job);
    let program = selected
        .as_ref()
        .map(|(program, _)| program.clone())
        .or_else(|| shell_program.map(normalized_program_name));
    let launch = selected.map(|(_, process)| launch_from_process(process));
    let programs = collect_foreground_programs(job, program.as_deref());
    ForegroundEvidence {
        program,
        programs,
        launch,
    }
}

fn select_foreground_process<'a>(
    shell_program: Option<&str>,
    job: Option<&'a ForegroundJob>,
) -> Option<(String, &'a ForegroundProcess)> {
    let job = job?;
    if let Some(shell_program) = shell_program
        && let Some(process) = job
            .processes
            .iter()
            .find(|process| process_matches_program(process, shell_program))
    {
        return Some((normalized_program_name(shell_program), process));
    }
    if shell_program.is_some() && job.processes.iter().all(|process| process.argv.is_empty()) {
        return None;
    }
    primary_foreground_process(job).map(|process| (process_name(process), process))
}

fn primary_foreground_process(job: &ForegroundJob) -> Option<&ForegroundProcess> {
    job.processes
        .iter()
        .find(|process| process.pid == job.process_group_id)
        .or_else(|| job.processes.first())
}

fn process_matches_program(process: &ForegroundProcess, program: &str) -> bool {
    program_position(program, &launch_from_process(process)).is_some()
}

fn launch_from_process(process: &ForegroundProcess) -> ForegroundLaunch {
    ForegroundLaunch {
        executable: process.executable.as_deref().map(std::path::PathBuf::from),
        argv: process.argv.clone(),
    }
}

fn process_name(process: &ForegroundProcess) -> String {
    process
        .executable
        .as_deref()
        .and_then(path_program_name)
        .or_else(|| {
            process
                .argv
                .first()
                .and_then(|value| path_program_name(value))
        })
        .map(normalized_program_name)
        .unwrap_or_else(|| normalized_program_name(&process.name))
}

fn path_program_name(path: &str) -> Option<&str> {
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
}

fn collect_foreground_programs(
    job: Option<&ForegroundJob>,
    logical_program: Option<&str>,
) -> Vec<String> {
    let mut programs = Vec::new();
    for process in job.into_iter().flat_map(|job| &job.processes) {
        push_program(&mut programs, &process.name);
        if let Some(name) = process.executable.as_deref().and_then(path_program_name) {
            push_program(&mut programs, name);
        }
        if let Some(name) = process
            .argv
            .first()
            .and_then(|value| path_program_name(value))
        {
            push_program(&mut programs, name);
        }
    }
    if let Some(program) = logical_program {
        push_program(&mut programs, program);
    }
    programs
}

fn push_program(programs: &mut Vec<String>, program: &str) {
    let program = normalized_program_name(program);
    if !program.is_empty() && !programs.iter().any(|item| item == &program) {
        programs.push(program);
    }
}

fn normalized_program_name(program: &str) -> String {
    crate::platform::command::normalized_program_name(program)
}

/// How to launch the foreground program again: where it lives, and what it was given.
///
/// The path is empty for the ordinary pane, because a program on `PATH` is reachable by name and a
/// name is what profiles should store - pinning `/usr/bin/nvim` into every capture would make
/// profiles machine-specific for no gain. Arguments are reported whenever they can be read, since
/// a name never carries them: `claude` and `claude --dangerously-skip-permissions` are the same
/// executable and very different panes.
///
/// Shell integration reports the command word the shell started while the inspector reports
/// whatever holds the terminal now. Arguments are retained for the program itself or a recognized
/// interpreter invocation with a script boundary. Unrecognized launchers lose their arguments.
fn foreground_launch(
    pane: &mut ServerPane,
    foreground_program: Option<&str>,
    inspected_launch: Option<&ForegroundLaunch>,
) -> (Option<String>, Vec<String>) {
    let empty = (None, Vec::new());
    let (Some(program), Some(launch)) = (foreground_program, inspected_launch) else {
        return empty;
    };
    let Some(position) = program_position(program, launch) else {
        return empty;
    };
    let borrowed = position == 0 && runs_under_borrowed_name(pane, program, launch);
    // Past the program word, the executable behind the process is the interpreter rather than the
    // program - `/usr/bin/python3`, not the script the user ran - so the argument naming the
    // program is the path worth keeping. A borrowed `argv[0]` is that same argument, moved to the
    // front.
    let executable = match position {
        0 if !borrowed => launch.executable.clone(),
        position => Some(std::path::PathBuf::from(&launch.argv[position])),
    };
    let executable = executable
        .filter(|path| path.is_absolute())
        .filter(|_| !program_is_on_path(&mut pane.program_on_path, program))
        .map(|path| path.to_string_lossy().into_owned());
    // Recognized interpreter invocations expose a script boundary. Apply the ordinary replay
    // validation to its argument tail too; unsupported wrappers restore by name alone.
    let arguments = if borrowed {
        launch
            .executable
            .as_deref()
            .and_then(|exe| crate::platform::command::wrapper_script_position(exe, &launch.argv))
            .map(|script| replayable_arguments(&launch.argv[script..]))
            .unwrap_or_default()
    } else {
        replayable_arguments(&launch.argv[position..])
    };
    (executable, arguments)
}

/// Whether a process names the program only through an `argv[0]` it was handed, not by being it.
///
/// `exec -a "$0" node --use-system-ca index.js "$@"` - how Cursor's `agent` launcher, and plenty of
/// shims like it, start their interpreter - leaves a process whose `argv[0]` is the wrapper while
/// its executable is `node`. [`program_position`] rightly finds the program at the front, but the
/// process is not that program. A link to the executable (`vi` running `vim`) is, and keeps its
/// arguments; the file system tells the two apart. The answer is remembered like
/// [`program_is_on_path`]'s, since resolving the name stats every `PATH` entry.
fn runs_under_borrowed_name(
    pane: &mut ServerPane,
    program: &str,
    launch: &ForegroundLaunch,
) -> bool {
    let (Some(executable), Some(name)) = (launch.executable.as_deref(), launch.argv.first()) else {
        return false;
    };
    if same_program(program, executable) {
        return false;
    }
    if let Some((_, _, borrowed)) =
        pane.borrowed_program_name
            .as_ref()
            .filter(|(cached_name, cached_executable, _)| {
                cached_name == name && cached_executable == executable
            })
    {
        return *borrowed;
    }
    let borrowed = !crate::platform::command::program_launches(name, executable);
    pane.borrowed_program_name = Some((name.clone(), executable.to_path_buf(), borrowed));
    borrowed
}

/// Where in a process's `argv` the program the pane reports running appears, and therefore where
/// its arguments begin.
///
/// Usually position zero: the process *is* that program. An interpreted one is not - a
/// `#!/usr/bin/env python3` script runs as `python3 /path/to/script --flags`, so the terminal is
/// held by `python3` while the shell reports the script's own name. Every npm- and pip-installed
/// command-line tool has this shape, and reading their arguments off `argv[1..]` would capture the
/// interpreter's view (`/path/to/script --flags`) rather than the user's (`--flags`).
///
/// Searching for the reported name is what keeps this honest rather than clever: a wrapper that
/// never mentions the program - a shell function, a `sudo`-style launcher whose own name is what
/// the shell reported - simply does not match, and nothing is captured.
fn program_position(program: &str, launch: &ForegroundLaunch) -> Option<usize> {
    if launch
        .executable
        .as_deref()
        .is_some_and(|path| same_program(program, path))
    {
        return Some(0);
    }
    launch
        .argv
        .iter()
        .position(|argument| same_program(program, std::path::Path::new(argument)))
}

/// Whether `program` resolves on this server's `PATH`, remembering the last answer.
///
/// The lookup stats every `PATH` entry - and stats all of them for the miss, which is the case
/// that matters here - so at the poll rate it is the one part of reading a pane's invocation worth
/// not repeating. Unlike the invocation itself the answer cannot go stale between two runs of the
/// same name: it is a property of the name.
fn program_is_on_path(cached: &mut Option<(String, bool)>, program: &str) -> bool {
    if let Some((_, resolves)) = cached.as_ref().filter(|(name, _)| name == program) {
        return *resolves;
    }
    let resolves = crate::platform::command::program_exists(program);
    *cached = Some((program.to_string(), resolves));
    resolves
}

/// A process's arguments, minus `argv[0]`, when every one of them can survive being typed back at
/// a shell prompt.
///
/// A restored command is replayed by typing it, so an argument containing a control character -
/// a newline above all - would not come back as one argument but as a truncated command followed
/// by whatever the rest of the bytes happen to mean. There is no partial answer worth giving: a
/// program restored with some of its flags is a different program, so an unquotable argument
/// discards the whole vector and the pane restores as the bare program it already was.
fn replayable_arguments(argv: &[String]) -> Vec<String> {
    let arguments = argv.get(1..).unwrap_or_default();
    if arguments
        .iter()
        .any(|argument| argument.chars().any(char::is_control))
    {
        return Vec::new();
    }
    arguments.to_vec()
}

/// Whether an inspected executable path is the program the pane reports running.
fn same_program(program: &str, path: &std::path::Path) -> bool {
    use crate::platform::command::normalized_program_name;

    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| normalized_program_name(name) == normalized_program_name(program))
}

/// Keep one run's wall-clock start across blocked and resumed states. The server owns this value so
/// a client can detach and reattach without turning a still-live run into a new one.
///
/// An agent's work only runs the clock outside its launch (`counting`); see [`super::AgentLaunch`].
fn next_work_started_at(
    previous: &PaneRuntimeState,
    next_status: Option<&PaneStatus>,
    next_detected: Option<&DetectedAgent>,
    next_integration: Option<&protocol::AgentIntegrationReport>,
    counting: bool,
) -> Option<u64> {
    if next_integration.is_none()
        && next_detected.is_none()
        && !previous.rows.iter().any(protocol::PublishedRow::is_agent)
    {
        return next_activity_run_start(
            previous.status.as_ref().map(|s| s.value.as_str()),
            previous.work_started_at,
            next_status.map(|s| s.value.as_str()),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        );
    }
    if !counting {
        return None;
    }
    let previous_status = crate::session::protocol::effective_semantic_agent_state(
        previous.integration.as_deref(),
        previous.status.as_ref(),
        previous.detected_agent.as_ref(),
    );
    let next_status = crate::session::protocol::effective_semantic_agent_state(
        next_integration,
        next_status,
        next_detected,
    );
    next_run_start(
        previous_status.map(protocol::AgentState::as_str),
        previous.work_started_at,
        next_status.map(protocol::AgentState::as_str),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
}

/// The run start for one subject - a pane or one of its slots - given where it was and where it is.
///
/// Stopping, successfully or not, ends the run; anything else continues an existing one rather
/// than restarting it, so a block and later resume read as one run. Pure in `now` so per-slot
/// behavior is testable.
fn next_run_start(
    previous_status: Option<&str>,
    previous_started_at: Option<u64>,
    next_status: Option<&str>,
    now: u64,
) -> Option<u64> {
    if next_status.is_none() || crate::session::protocol::status_ends_run(next_status) {
        return None;
    }
    if previous_started_at.is_some() && !crate::session::protocol::status_ends_run(previous_status)
    {
        return previous_started_at;
    }
    Some(now)
}

fn next_activity_run_start(
    previous: Option<&str>,
    started: Option<u64>,
    next: Option<&str>,
    now: u64,
) -> Option<u64> {
    if next.is_none_or(|s| protocol::ActivityState::from_status(s).is_terminal()) {
        return None;
    }
    if started.is_some()
        && previous.is_some_and(|s| !protocol::ActivityState::from_status(s).is_terminal())
    {
        return started;
    }
    Some(now)
}

/// How many rows one publisher may publish into a pane. A tab bar is a human-sized list; a
/// publisher sending thousands is malfunctioning, and every row costs a sidebar row.
use super::protocol::MAX_PANE_ROWS;

/// Who is replacing rows in [`SessionServer::report_pane_rows`], as the UI client identified the
/// stream: its stable id within the pane and the kind it declared.
pub(super) struct PanePublisher {
    pub epoch: u64,
    pub responses: Vec<crate::control::PublishedAgentResponse>,
    pub id: String,
    pub kind: protocol::PublisherKind,
}

/// A waiting agent publisher's latest rows and the semantic responses that arrived for them while
/// another client's copy spoke for the pane. Promoted together when that copy leaves or withdraws.
#[derive(Debug)]
pub(super) struct StandbyPublisher {
    pub rows: Vec<protocol::PublishedRow>,
    pub epoch: u64,
    pub responses: Vec<crate::control::PublishedAgentResponse>,
}

fn publisher_id_is_valid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 160 && !id.chars().any(|ch| ch.is_control() || ch == '/')
}

/// The conversation on screen is in a turn by its publisher's word, so the pane's launch has given
/// way to a real run - one the pane carries on with if the rows are withdrawn mid-turn. Any other
/// conversation working, in the background or active for a later publisher, says nothing about
/// what the pane's own launch is loading.
fn end_launch_under_a_working_row(pane: &mut ServerPane) {
    let working = protocol::active_agent_row(&pane.runtime.rows).is_some_and(|row| {
        protocol::aggregate_row_state(std::slice::from_ref(row))
            == Some(protocol::DetectedAgentState::Working)
    });
    if working {
        pane.agent.start_run();
    }
}

/// Publish `rows` into `pane` the way an agent publisher's update does: the detected agent's
/// reference moves to the row taking it over, then the rows are replaced.
#[cfg(test)]
pub(super) fn publish_rows_for_test(pane: &mut ServerPane, rows: Vec<protocol::PublishedRow>) {
    let _ = pane.agent.handoff_detected_row(&pane.runtime, &rows);
    let _ = replace_pane_rows(pane, rows);
}

/// Install a pane's new row list and everything that follows from it.
///
/// The agent summary's change time moves only when the pane's agents changed: an activity
/// publisher updating its own rows says nothing new about the agent beside it.
/// Replace `pane`'s rows, and return where the pane's detected agent moved between them, for
/// [`SessionServer::hand_off_agent`] to take its requests, waits, and responses along.
pub(super) fn replace_pane_rows(
    pane: &mut ServerPane,
    next: Vec<protocol::PublishedRow>,
) -> Vec<RowHandoff> {
    let had_agent_rows = pane
        .runtime
        .rows
        .iter()
        .any(protocol::PublishedRow::is_agent);
    let before = pane.agent.agent_states(&pane.runtime);
    let previous = std::mem::replace(&mut pane.runtime.rows, next);
    // The last agent rows went while a claim held the pane's reference beside them; see
    // `AgentScratch::carry_run_to_claim`. The claim speaks for the row only when it names the
    // row's conversation: even the agent's own report is bound to the conversation on screen at
    // the last poll, which rows switched since then have left behind.
    if had_agent_rows
        && !pane
            .runtime
            .rows
            .iter()
            .any(protocol::PublishedRow::is_agent)
        && let Some(row) = protocol::active_agent_row(&previous)
        && pane.runtime.integration.as_deref().is_some_and(|claim| {
            claim.native_session.is_some()
                && claim.native_session.as_deref() == protocol::row_reporting_session(row)
        })
    {
        pane.agent.carry_run_to_claim(&row.key());
    }
    pane.agent.response_sequences.retain(|reference, _| {
        reference
            .slot
            .as_ref()
            .is_some_and(|slot| pane.runtime.rows.iter().any(|row| row.has_key(slot)))
    });
    // An agent publisher that enumerates its own sessions is better informed than the scraper,
    // which can only see the one it draws. Drop anything the scraper was holding for this pane.
    // An activity publisher says nothing about the pane's agent, so detection carries on.
    let has_agent_rows = pane
        .runtime
        .rows
        .iter()
        .any(protocol::PublishedRow::is_agent);
    if had_agent_rows || has_agent_rows {
        pane.agent.hold = None;
    }
    // Live agent rows speak for the pane's conversations again.
    if has_agent_rows {
        pane.agent.retained_resume = None;
    }
    pane.agent.publisher_epochs.retain(|publisher, _| {
        pane.runtime
            .rows
            .iter()
            .any(|row| row.is_agent() && row.publisher == *publisher)
    });
    let agent_rows_changed = previous.iter().filter(|row| row.is_agent()).ne(pane
        .runtime
        .rows
        .iter()
        .filter(|row| row.is_agent()));
    if agent_rows_changed {
        match &pane.agent.row_resume {
            super::RowResumeOwner::Stale(_) => {
                pane.agent.row_resume.prune_stale(
                    &pane.runtime.rows,
                    &pane.agent.standby_rows,
                    &pane.agent.publisher_epochs,
                    pane.agent.identity.as_deref(),
                );
            }
            _ => {
                pane.agent.row_resume = if has_agent_rows {
                    pane.agent
                        .identity
                        .clone()
                        .map_or(super::RowResumeOwner::Unbound, super::RowResumeOwner::Bound)
                } else {
                    super::RowResumeOwner::Unbound
                };
            }
        }
    }
    end_launch_under_a_working_row(pane);
    pane.agent.observe(before, &pane.runtime);
    pane.runtime.sequence = pane.runtime.sequence.wrapping_add(1);
    let row_session = |rows: &[protocol::PublishedRow], key: &Option<protocol::RowKey>| {
        key.as_ref().and_then(|key| {
            rows.iter()
                .find(|row| row.has_key(key))
                .and_then(|row| row.native_session.clone())
        })
    };
    let mut carried = std::mem::take(&mut pane.agent.carried);
    let updated_at = crate::runtime_metrics::unix_time_millis();
    let detected = pane.runtime.detected_agent.as_ref();
    let mut superseded = Vec::new();
    for row in pane.runtime.rows.iter().filter(|row| row.is_agent()) {
        let key = row.key();
        let previous_row = previous.iter().find(|old| old.has_key(&key)).or_else(|| {
            carried.iter().find_map(|handoff| {
                (handoff.to.as_ref() == Some(&key))
                    .then_some(handoff.from.as_ref())
                    .flatten()
                    .and_then(|from| previous.iter().find(|old| old.has_key(from)))
            })
        });
        let Some(previous_row) = previous_row else {
            continue;
        };
        let old_task = protocol::published_row_task(previous_row, detected);
        let new_task = protocol::published_row_task(row, detected);
        if new_task.is_some() && new_task != old_task {
            superseded.push(key);
        }
    }
    for key in superseded {
        pane.agent.record_published_row_task(&key, updated_at);
    }
    for handoff in &mut carried {
        handoff.new_session = row_session(&pane.runtime.rows, &handoff.to);
        // Another copy's row may show another conversation, so a request keeps the one it was
        // asked in and only one that knew none learns this one. With no row left, nothing says
        // which conversation the agent shows: a request on the departed row's stops insisting.
        handoff.old_session = match handoff.to {
            Some(_) => handoff.new_session.clone(),
            None => row_session(&previous, &handoff.from),
        };
    }
    carried
}

/// `current` with `publisher`'s rows replaced by `rows`.
///
/// The publisher keeps its place: its new rows go where its first old row was, and a publisher
/// with no rows yet goes last. Publishers therefore stay in the order they first published, which
/// is the order the pane-level active row is chosen in.
/// Whether another client's copy of `publisher` already lists this pane's agents.
fn another_client_speaks(rows: &[protocol::PublishedRow], publisher: &str) -> bool {
    let name = protocol::publisher_owner(publisher).map(|(_, name)| name);
    rows.iter().any(|row| {
        row.is_agent()
            && row.publisher != publisher
            && protocol::publisher_owner(&row.publisher).map(|(_, name)| name) == name
    })
}

/// The rows of the client's copy that takes over from `withdrawn`, the publisher that spoke for
/// the pane, whose `previous` rows they continue: a run does not restart because the client
/// listing it left.
/// Record an update from an agent publisher waiting behind another client's copy.
///
/// Responses are merged across updates within the same stream epoch for as long as their row
/// remains canonical with the same cleaned status and native session, and bounded to one update's
/// response budget (evicting the oldest first), so a response sent before a later rows-only update
/// is still promoted when the speaking client leaves without crossing conversations or growing
/// without bound.
fn record_standby_update(
    pane: &mut ServerPane,
    publisher: PanePublisher,
    rows: Vec<protocol::PublishedRow>,
) {
    let canonical = protocol::canonical_published_row_ids(&rows);
    let mut responses = match pane.agent.standby_rows.remove(&publisher.id) {
        Some(previous) if previous.epoch == publisher.epoch => previous
            .responses
            .into_iter()
            .filter(|kept| {
                if !canonical.contains(&kept.id) {
                    return false;
                }
                let Some(old_scope) = previous
                    .rows
                    .iter()
                    .find(|row| row.id == kept.id)
                    .and_then(protocol::canonical_row_response_scope)
                else {
                    return false;
                };
                let Some(new_scope) = rows
                    .iter()
                    .find(|row| row.id == kept.id)
                    .and_then(protocol::canonical_row_response_scope)
                else {
                    return false;
                };
                old_scope == new_scope
            })
            .collect(),
        _ => Vec::new(),
    };
    for response in publisher.responses {
        match responses.iter().position(|kept| kept.id == response.id) {
            Some(index) if responses[index].seq >= response.seq => {}
            Some(index) => {
                responses.remove(index);
                responses.push(response);
            }
            None => responses.push(response),
        }
    }
    while responses.len() > protocol::MAX_RESPONSES_PER_UPDATE
        || responses
            .iter()
            .map(crate::control::PublishedAgentResponse::wire_len)
            .sum::<usize>()
            > protocol::MAX_AGENT_RESPONSES_UPDATE_BYTES
    {
        responses.remove(0);
    }
    pane.agent.standby_rows.insert(
        publisher.id,
        StandbyPublisher {
            rows,
            epoch: publisher.epoch,
            responses,
        },
    );
}

fn promote_standby_rows(
    pane: &mut ServerPane,
    withdrawn: &str,
    previous: &[protocol::PublishedRow],
    now: u64,
    local: bool,
) -> (Vec<protocol::PublishedRow>, Option<PanePublisher>) {
    if previous.is_empty() {
        return (Vec::new(), None);
    }
    let name = protocol::publisher_owner(withdrawn).map(|(_, name)| name);
    let Some(id) = pane
        .agent
        .standby_rows
        .keys()
        .filter(|id| protocol::publisher_owner(id).map(|(_, name)| name) == name)
        .min()
        .cloned()
    else {
        return (Vec::new(), None);
    };
    let Some(standby) = pane.agent.standby_rows.remove(&id) else {
        return (Vec::new(), None);
    };
    let publisher = PanePublisher {
        epoch: standby.epoch,
        responses: standby.responses,
        id,
        kind: protocol::PublisherKind::Agent,
    };
    let previous: Vec<_> = previous
        .iter()
        .cloned()
        .map(|row| protocol::PublishedRow {
            publisher: publisher.id.clone(),
            ..row
        })
        .collect();
    let mut rows = sanitize_rows(standby.rows, &previous, now, local, &publisher);
    fold_row_reports(&mut rows, &pane.agent.row_reports);
    restamp_row_clocks(
        &mut rows,
        &previous,
        pane.runtime.integration.as_deref(),
        now,
    );
    (rows, Some(publisher))
}

fn splice_publisher_rows(
    current: &[protocol::PublishedRow],
    publisher: &str,
    rows: Vec<protocol::PublishedRow>,
) -> Vec<protocol::PublishedRow> {
    // Every row before the publisher's first one belongs to someone else, so this index is the
    // same once the publisher's old rows are gone.
    let position = current
        .iter()
        .position(|row| row.publisher == publisher)
        .unwrap_or(current.len());
    let mut next: Vec<protocol::PublishedRow> = current
        .iter()
        .filter(|row| row.publisher != publisher)
        .cloned()
        .collect();
    next.splice(position..position, rows);
    next
}

/// Clean a publisher's row list and give each row the run clock the server owns.
///
/// Text is sanitized and truncated exactly as [`SessionServer::set_pane_status`] does its own -
/// this arrives from the same place and is rendered in the same rows. Rows are matched to their
/// previous selves by `id`, so a run keeps one start across reorders, title changes, and
/// block-then-resume; an id appearing for the first time starts a run, and one that disappears
/// takes its clock with it.
///
/// A row's `cwd` must be absolute, and its project is resolved here rather than trusted from the
/// publisher, the same way the pane's own is. `local` is whether that cwd is on this host.
fn sanitize_rows(
    rows: Vec<protocol::PublishedRow>,
    previous: &[protocol::PublishedRow],
    now: u64,
    local: bool,
    publisher: &PanePublisher,
) -> Vec<protocol::PublishedRow> {
    let mut active_seen = false;
    let is_agent = publisher.kind == protocol::PublisherKind::Agent;
    rows.into_iter()
        .filter_map(|row| {
            let id = clean_text(&row.id, PANE_STATUS_MAX_LEN)?;
            let status = clean_text(&row.status, PANE_STATUS_MAX_LEN)?;
            let previous = previous.iter().find(|candidate| candidate.id == id);
            let run_start = if is_agent {
                next_run_start
            } else {
                next_activity_run_start
            };
            let work_started_at = run_start(
                previous.map(|previous| previous.status.as_str()),
                previous.and_then(|previous| previous.work_started_at),
                Some(status.as_str()),
                now,
            );
            // At most one of a publisher's rows is the one on screen; a publisher that marks
            // several keeps the first, since the rest cannot also be in view. Once one is seen, no
            // later row is, however many inactive rows come between.
            let active = row.active && !active_seen;
            active_seen |= active;
            let cwd = row
                .cwd
                .as_deref()
                .and_then(crate::platform::paths::normalize_reported_cwd);
            let project = cwd.as_deref().filter(|_| local).and_then(local_project);
            Some(protocol::PublishedRow {
                // Left empty when the publisher has none yet - a session is often created, and
                // can even ask its first question, before anything has titled it. The id is not a
                // stand-in: it is an opaque handle, and rendering it would put `ses_9f2c` on
                // screen where a description belongs.
                title: clean_text(&row.title, PANE_STATUS_MAX_LEN).unwrap_or_default(),
                id,
                publisher: publisher.id.clone(),
                kind: publisher.kind,
                status,
                reason: clean_text(&row.reason.unwrap_or_default(), PANE_STATUS_REASON_MAX_LEN),
                active,
                work_started_at,
                cwd,
                project,
                // Byte for byte, or not at all: a cleaned id would never match the hook report
                // naming the same conversation, and would resume the wrong one. Only an agent has
                // a conversation, so an activity's are dropped: no hook report or restore can
                // reach an activity through them.
                native_session: row
                    .native_session
                    .filter(|session| is_agent && native_session_is_valid(session)),
                live_session: row
                    .live_session
                    .filter(|session| is_agent && native_session_is_valid(session)),
                // Set by the hook report folded into the row, never by the publisher.
                reported: false,
            })
        })
        .take(MAX_PANE_ROWS)
        .collect()
}

/// Give each row the run clock its *effective* status implies: the integration report's for the row
/// whose native session it names, the publisher's otherwise. `previous` is the rows as they were
/// last presented, with the integration report that was live then already merged in.
///
/// A hook that reports `working` for a row its publisher still calls `idle` starts that row's run,
/// and the report going quiet ends it, exactly as the pane's own clock follows a report.
fn restamp_row_clocks(
    rows: &mut [protocol::PublishedRow],
    previous: &[protocol::PublishedRow],
    integration: Option<&protocol::AgentIntegrationReport>,
    now: u64,
) {
    for row in rows {
        let effective = protocol::effective_row(row, integration);
        let before = previous
            .iter()
            .find(|candidate| candidate.publisher == row.publisher && candidate.id == row.id);
        let run_start = if row.is_agent() {
            next_run_start
        } else {
            next_activity_run_start
        };
        row.work_started_at = run_start(
            before.map(|before| before.status.as_str()),
            before.and_then(|before| before.work_started_at),
            Some(effective.status.as_str()),
            now,
        );
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn clean_text(value: &str, limit: usize) -> Option<String> {
    protocol::clean_pane_text(value, limit)
}

/// Resolve one detection sweep into the state that leaves this process, maintaining `hold`.
///
/// Pure in `now` so the cap is testable without sleeping. The three outcomes are deliberately
/// distinct: no agent at all drops the hold, a positive observation replaces it, and an
/// observation that saw nothing reuses it until [`AGENT_HOLD_MAX`] runs out.
fn resolve_detected_agent(
    observed: Option<crate::agent_detection::AgentObservation>,
    hold: &mut Option<AgentHold>,
    now: Instant,
) -> Option<DetectedAgent> {
    let Some(observed) = observed else {
        *hold = None;
        return None;
    };
    match observed.state {
        Some(state) => {
            *hold = Some(AgentHold {
                state,
                observed_at: now,
            });
            Some(DetectedAgent {
                agent: observed.agent,
                state,
                blocker: observed.blocker,
            })
        }
        None => match hold
            .filter(|held| now.duration_since(held.observed_at) < AGENT_HOLD_MAX)
            .map(|held| held.state)
        {
            Some(state) => Some(DetectedAgent {
                blocker: None,
                agent: observed.agent,
                state,
            }),
            None => {
                *hold = None;
                Some(DetectedAgent {
                    blocker: None,
                    agent: observed.agent,
                    state: crate::session::protocol::DetectedAgentState::Idle,
                })
            }
        },
    }
}

/// Name the agent behind a pane, walking the process table to do it, and say whether it is a new
/// process since the last sweep named one.
///
/// The costly half of detection, and the only half [`AGENT_DETECT_REFRESH`] paces.
/// The agent a sweep named in a pane, and what its process says about the launch.
struct NamedAgent<'a> {
    definition: &'a crate::agent_detection::AgentDefinition,
    process: super::AgentProcess,
    /// A different process from the one the pane last named.
    relaunched: bool,
    /// Launched with a prompt to work on; see [`crate::agent_detection::LaunchPrompt`].
    prompted: bool,
}

fn identify_pane_agent<'a>(
    pane: &ServerPane,
    agents: &'a AgentCatalog,
    foreground_program: Option<&str>,
    agent_processes: Option<&AgentProcessSet>,
) -> Option<NamedAgent<'a>> {
    let configured_hint = ["ROZI_AGENT", "HERDR_AGENT"].into_iter().find_map(|key| {
        pane.env
            .iter()
            .rev()
            .find_map(|(candidate, value)| (candidate == key).then(|| value.clone()))
    });
    let hinted = |set: Option<&AgentProcessSet>| {
        agent_detection_set(set, foreground_program, configured_hint.as_deref())
    };
    let observed = hinted(agent_processes)?;
    // A descendant tree that names nothing, ambiguous or unreadable, leaves what the shell reported
    // running, as it would on a platform with no process inspection at all.
    let fallback = (observed.topology == ProcessTopology::DescendantTree)
        .then(|| hinted(None))
        .flatten();
    let (set, (definition, process)) =
        match crate::agent_detection::identify(agents, Some(&observed), foreground_program) {
            Some(named) => (&observed, named),
            None => {
                let fallback = fallback.as_ref()?;
                (
                    fallback,
                    crate::agent_detection::identify(agents, Some(fallback), foreground_program)?,
                )
            }
        };
    let prompted = crate::agent_detection::launch_carries_prompt(agents, definition, process);
    let process = super::AgentProcess {
        pid: process.pid,
        started: process.started,
        name: process.name.clone(),
        stand_in: !crate::agent_detection::process_is_agent(agents, process, definition.id()),
    };
    let relaunched = pane
        .agent
        .process
        .as_ref()
        .is_some_and(|previous| agent_process_replaced(previous, &process, set));
    Some(NamedAgent {
        definition,
        process,
        relaunched,
        prompted,
    })
}

/// Whether the agent process a sweep named is a different one from the last sweep's.
///
/// Only on positive evidence that the previous process is gone, because restarting the startup
/// window under a live run would end it. An agent's own children can match its name too, and the
/// sweep may name either from one pass to the next, so a new pid alone says nothing while the old
/// one is still in the job. Without process inspection there is only the foreground program's name.
///
/// A stand-in is different: a hint names the agent while its shell is still at the prompt, so the
/// agent's own process turning up after that is it being launched - whether or not the shell is
/// still in the job, and even if the sweep that named the shell could not inspect the job at all.
/// Otherwise a sweep without the job is no evidence either way.
fn agent_process_replaced(
    previous: &super::AgentProcess,
    current: &super::AgentProcess,
    set: &AgentProcessSet,
) -> bool {
    if previous.stand_in && !current.stand_in {
        return true;
    }
    match (previous.pid, current.pid) {
        (0, 0) => previous.name != current.name,
        (0, _) => previous.stand_in && previous.name != current.name,
        (_, 0) => false,
        (pid, _) => !set.contains(pid, previous.started),
    }
}

/// A hook belongs to the detected process only if its authenticated caller comes from that
/// process and another agent has not started in between or launched it.
fn hook_belongs_to_agent(
    pane: &ServerPane,
    pid: u32,
    agents: &AgentCatalog,
    scan: &ProcessScan,
) -> bool {
    let Some(agent) = pane.agent.process.as_ref().filter(|agent| !agent.stand_in) else {
        return false;
    };
    let Some(root_pid) = pane.pty.as_ref().and_then(|pty| pty.pid()) else {
        return false;
    };
    let mut matched = false;
    let mut instances = 0;
    let mut child: Option<ForegroundProcess> = None;
    for process in scan.ancestors(pid) {
        let anchor = process.pid == agent.pid;
        if anchor {
            matched = agent
                .started
                .is_none_or(|start| process.started == Some(start));
        }
        let launcher = child.as_ref().is_some_and(|child| {
            crate::agent_detection::launches_hook_agent(agents, &process, child)
        });
        if !launcher && (anchor || crate::agent_detection::is_hook_agent_process(agents, &process))
        {
            instances += 1;
        }
        if process.pid == root_pid {
            return matched && instances == 1;
        }
        child = Some(process);
    }
    false
}

fn agent_detection_set(
    agent_processes: Option<&AgentProcessSet>,
    foreground_program: Option<&str>,
    configured_hint: Option<&str>,
) -> Option<AgentProcessSet> {
    let mut set = agent_processes.cloned().or_else(|| {
        (foreground_program.is_some() || configured_hint.is_some()).then(|| {
            AgentProcessSet::from_foreground_job(&synthetic_foreground_job(
                foreground_program.unwrap_or_default(),
                configured_hint,
            ))
        })
    })?;
    if let Some(hint) = configured_hint
        && let Some(observed) = set.processes.first_mut()
    {
        observed
            .process
            .agent_hint
            .get_or_insert_with(|| hint.to_string());
    }
    Some(set)
}

fn synthetic_foreground_job(program: &str, agent_hint: Option<&str>) -> ForegroundJob {
    ForegroundJob {
        process_group_id: 0,
        processes: vec![ForegroundProcess {
            pid: 0,
            started: None,
            name: program.to_string(),
            executable: None,
            argv: vec![program.to_string()],
            agent_hint: agent_hint.map(str::to_string),
        }],
    }
}

/// Re-read the state of the agent the last sweep named, from this pane's own screen and title.
///
/// Runs on every poll, which is the point: a run that starts between two sweeps is on screen
/// immediately, and its clock starts when it started rather than whenever detection next got
/// around to looking. The pass is a lowercase and a handful of patterns over text the terminal
/// already keeps rendered, and it is skipped outright while that text has not moved - so a pane
/// with no agent, or an agent sitting still, pays nothing for the finer cadence.
fn read_agent_state(pane: &mut ServerPane, agents: &AgentCatalog) -> Option<DetectedAgent> {
    let Some(definition) = pane
        .agent
        .identity
        .as_deref()
        .and_then(|id| agents.by_id(id))
    else {
        pane.agent.hold = None;
        pane.agent.read = None;
        return None;
    };
    if pane.agent.history_frozen {
        return pane.runtime.detected_agent.clone();
    }
    let title = pane.effective_title();
    let snapshot = pane.screen_without_change().render_snapshot();
    let now = Instant::now();
    // Unchanged text is not new evidence, so reusing the resolved answer also keeps the hold's age
    // measuring from the last real observation. The settle still runs on it: the grace has to be
    // able to expire on a pane that has stopped redrawing, or the last frame before it went quiet
    // decides the state forever.
    let cached = pane.agent.read.as_ref().and_then(|last| {
        last.holds_for(&snapshot.text, &title)
            .then(|| last.resolved.clone())
    });
    let resolved = match cached {
        Some(resolved) => resolved,
        None => {
            let mut observed = crate::agent_detection::observe_snapshot(
                agents,
                definition,
                &snapshot,
                title.as_deref().unwrap_or_default(),
                pane.agent.limit_clock(),
            );
            let lifts_at = pane.agent.note_usage_limit(&observed);
            let shows_pending_prompt =
                pane.agent
                    .pending_startup_answer
                    .as_ref()
                    .is_some_and(|(answered, _)| {
                        observed.blocker.as_ref().is_some_and(|blocker| {
                            blocker.stops_startup() && blocker.as_ref() == answered.as_ref()
                        })
                    });
            if pane.agent.pending_startup_answer.is_some() && !shows_pending_prompt {
                pane.agent.pending_startup_answer = None;
            }
            // A launching agent that shows nothing readable yet, such as a blank first frame, is
            // loading. Read as idle, it took a prompt before it read input and dropped the Enter.
            if observed.state.is_none() && pane.agent.launch.is_some() && pane.agent.hold.is_none()
            {
                observed.state = Some(crate::session::protocol::DetectedAgentState::Working);
            }
            let resolved = resolve_detected_agent(Some(observed), &mut pane.agent.hold, now);
            pane.agent.read = Some(super::AgentRead {
                screen: snapshot.text,
                title,
                resolved: resolved.clone(),
                lifts_at,
            });
            resolved
        }
    };
    settle_state_flicker(resolved, &mut pane.agent.settled, now)
}

/// Inspect the visible screen for blocker metadata while published rows own the pane's state.
fn read_screen_blocker(
    pane: &mut ServerPane,
    agents: Option<&AgentCatalog>,
) -> Option<std::sync::Arc<protocol::AgentBlocker>> {
    if pane.agent.history_frozen {
        return pane
            .runtime
            .detected_agent
            .as_ref()
            .and_then(|detected| detected.blocker.clone());
    }
    let Some(agents) = agents else {
        return pane
            .runtime
            .detected_agent
            .as_ref()
            .and_then(|detected| detected.blocker.clone());
    };
    let Some(definition) = pane
        .agent
        .identity
        .as_deref()
        .and_then(|id| agents.by_id(id))
    else {
        pane.agent.blocker_read = None;
        return None;
    };
    let title = pane.effective_title();
    let snapshot = pane.screen_without_change().render_snapshot();
    if let Some(last) = pane.agent.blocker_read.as_ref()
        && last.holds_for(&snapshot.text, &title)
    {
        return last.blocker.clone();
    }
    let observed = crate::agent_detection::observe_snapshot(
        agents,
        definition,
        &snapshot,
        title.as_deref().unwrap_or_default(),
        pane.agent.limit_clock(),
    );
    let lifts_at = pane.agent.note_usage_limit(&observed);
    pane.agent.blocker_read = Some(super::AgentBlockerRead {
        screen: snapshot.text,
        title,
        blocker: observed.blocker.clone(),
        lifts_at,
    });
    observed.blocker
}

/// Follow a launch through to the agent being ready: its first settled idle after the loading
/// screen. A quiet screen before any loading is a blank or splash frame, and a dialog is not the
/// agent ready either - the loading after a trust prompt is still loading.
fn advance_launch(
    launch: &mut Option<super::AgentLaunch>,
    state: Option<crate::session::protocol::AgentState>,
) {
    let Some(phase) = launch.as_mut() else {
        return;
    };
    match state {
        Some(crate::session::protocol::AgentState::Working) => phase.loading_seen = true,
        Some(state) if state.is_quiescent() && phase.loading_seen => *launch = None,
        _ => {}
    }
}

/// Follow startup-prompt eligibility through the same launch arc, closing it on an error as well
/// so a failed command-line prompt does not keep scanning ordinary typing.
fn advance_startup_prompt(
    startup_prompt: &mut Option<super::AgentLaunch>,
    state: Option<crate::session::protocol::AgentState>,
) {
    let Some(phase) = startup_prompt.as_mut() else {
        return;
    };
    match state {
        Some(crate::session::protocol::AgentState::Working) => phase.loading_seen = true,
        Some(crate::session::protocol::AgentState::Error) => *startup_prompt = None,
        Some(state) if state.is_quiescent() && phase.loading_seen => *startup_prompt = None,
        _ => {}
    }
}

/// Whether a keystroke might be answering a startup prompt, so the screen is
/// worth reading.
///
/// Startup eligibility lasts through a trust or sign-in dialog - including on a
/// launch given a command-line prompt, where `launch` is `None` because its work
/// counts as a run from the start - until the launch settles or a run starts on
/// its own evidence. Detection's stamp of the same prompt lasts until the prompt
/// leaves. A running agent has none of these, and its keystrokes only mark the
/// input.
fn may_show_startup_prompt(pane: &ServerPane) -> bool {
    pane.agent.launch.is_some()
        || pane.agent.startup_prompt.is_some()
        || pane.agent.startup_blocker.is_some()
        || pane
            .runtime
            .detected_agent
            .as_ref()
            .and_then(|detected| detected.blocker.as_ref())
            .is_some_and(|blocker| blocker.stops_startup())
}

/// If `pane`'s screen shows a startup prompt, remember that input at `input_at`
/// answers it. The last poll can be a frame behind the screen the person is
/// answering, the same way a launch dialog is read here rather than from that
/// poll. A prompt detection has already stamped, before this input, needs
/// nothing: the input is simply later than that stamp.
pub(super) fn note_startup_prompt_input(
    pane: &mut ServerPane,
    agents: &AgentCatalog,
    input_at: Instant,
) {
    if pane.agent.history_frozen {
        return;
    }
    let Some(blocker) = startup_blocker_on_screen(pane, agents) else {
        // This keystroke is not into a startup prompt. An answer recorded for
        // one that has since left the screen must not cover a later prompt.
        pane.agent.pending_startup_answer = None;
        return;
    };
    if pane
        .agent
        .startup_blocker
        .as_ref()
        .is_some_and(|(existing, since)| existing.as_ref() == blocker.as_ref() && *since < input_at)
    {
        pane.agent.pending_startup_answer = None;
        return;
    }
    let since = input_at
        .checked_sub(Duration::from_nanos(1))
        .unwrap_or(input_at);
    pane.agent.pending_startup_answer = Some((blocker, since));
}

fn startup_blocker_on_screen(
    pane: &mut ServerPane,
    agents: &AgentCatalog,
) -> Option<std::sync::Arc<protocol::AgentBlocker>> {
    let definition = pane
        .agent
        .identity
        .as_deref()
        .and_then(|id| agents.by_id(id))?;
    let title = pane.effective_title();
    let snapshot = pane.screen_without_change().render_snapshot();
    let blocker = crate::agent_detection::observe_snapshot(
        agents,
        definition,
        &snapshot,
        title.as_deref().unwrap_or_default(),
        pane.agent.limit_clock(),
    )
    .blocker?;
    blocker.stops_startup().then_some(blocker)
}

/// Note input written to a pane: a submitted line gives a launching agent work, so its run starts.
/// A line typed into a dialog answers it instead - the loading after a trust prompt is still
/// loading.
///
/// The dialog is read from the screen as it is now, not from the last poll, which can be a frame
/// behind what the user is answering, nor from the settled state, which keeps a dialog up for a
/// moment after it closes. The agent's report showing one counts too: either is enough, since
/// taking a prompt for an answer only misses a run. A screen's dialog is answered once - a second
/// line typed before the agent redraws goes to whatever came after it.
pub(super) fn note_pane_input(pane: &mut ServerPane, agents: &AgentCatalog, bytes: &[u8]) {
    if (pane.agent.launch.is_none() && pane.agent.startup_prompt.is_none())
        || !input_submits_line(bytes)
    {
        return;
    }
    let snapshot = pane.screen_without_change().render_snapshot();
    let reported = pane
        .runtime
        .integration
        .as_deref()
        .is_some_and(|report| report.state == protocol::AgentState::Blocked);
    let shown = pane
        .agent
        .identity
        .as_deref()
        .and_then(|id| agents.by_id(id))
        .is_some_and(|definition| {
            let title = pane.effective_title().unwrap_or_default();
            crate::agent_detection::observe_snapshot(
                agents,
                definition,
                &snapshot,
                &title,
                pane.agent.limit_clock(),
            )
            .state
                == Some(protocol::DetectedAgentState::Blocked)
        });
    let answered = pane
        .agent
        .answered
        .as_ref()
        .is_some_and(|answered| std::sync::Arc::ptr_eq(answered, &snapshot.text));
    if (reported || shown) && !answered {
        pane.agent.answered = Some(snapshot.text);
    } else {
        pane.agent.start_run();
    }
}

/// Whether input written to a pane submits a line: Enter as a plain carriage return, or as the
/// kitty keyboard protocol reports it. Someone who has typed a prompt and sent it is talking to a
/// ready agent, which is the one readiness signal an agent with no loading screen gives.
///
/// Text inside a bracketed paste is not a submission, whatever line endings it carries. A paste
/// split across two writes is not tracked: its tail is read as typed.
pub(super) fn input_submits_line(bytes: &[u8]) -> bool {
    const PASTE_START: &[u8] = b"\x1b[200~";
    const PASTE_END: &[u8] = b"\x1b[201~";

    let mut rest = bytes;
    loop {
        let (typed, pasted) = match find_bytes(rest, PASTE_START) {
            Some(at) => (&rest[..at], Some(&rest[at + PASTE_START.len()..])),
            None => (rest, None),
        };
        if typed.contains(&b'\r') || kitty_enter_pressed(typed) {
            return true;
        }
        let Some(end) = pasted.and_then(|pasted| {
            find_bytes(pasted, PASTE_END).map(|end| &pasted[end + PASTE_END.len()..])
        }) else {
            return false;
        };
        rest = end;
    }
}

/// Enter as the kitty keyboard protocol reports it, `CSI 13 [: alternates] [; mods [: event]] u`,
/// on press or repeat but not on release (event 3). Anything not closed by `u` is another key that
/// happens to share the number, such as a legacy `CSI 13 ~` function key.
fn kitty_enter_pressed(bytes: &[u8]) -> bool {
    let mut rest = bytes;
    while let Some(at) = find_bytes(rest, b"\x1b[") {
        rest = &rest[at + 2..];
        let Some(end) = rest.iter().position(|byte| (0x40..=0x7e).contains(byte)) else {
            return false;
        };
        if rest[end] != b'u' {
            continue;
        }
        let mut fields = rest[..end].split(|byte| *byte == b';');
        let key = fields
            .next()
            .and_then(|key| key.split(|byte| *byte == b':').next());
        let event = fields
            .next()
            .and_then(|mods| mods.split(|byte| *byte == b':').nth(1));
        if key == Some(b"13") && event != Some(b"3") {
            return true;
        }
    }
    false
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// How loud a state is, which is the only ordering this settle needs: a pane can go quiet in a
/// single frame for reasons that have nothing to do with the agent, but it never *becomes* blocked
/// or starts working by accident.
fn attention_rank(state: crate::session::protocol::DetectedAgentState) -> u8 {
    use crate::session::protocol::DetectedAgentState;

    match state {
        DetectedAgentState::Blocked => 2,
        DetectedAgentState::Working => 1,
        _ => 0,
    }
}

/// What the screen says about a pane's report: nothing when the agent's rows say what the pane
/// reads as.
fn screen_reading<'a>(
    runtime: &PaneRuntimeState,
    detected: Option<&'a DetectedAgent>,
) -> Option<&'a DetectedAgent> {
    crate::session::protocol::agent_rows_with_integration(runtime)
        .is_empty()
        .then_some(detected)
        .flatten()
}

/// Let a report that asked to end if the screen went quiet follow the screen until it has.
///
/// Pure in `now_unix_ms`. Hooks can stop a turn after the one that reported it, and then nothing
/// replaces that report. The agent's screen settles to idle through [`settle_state_flicker`], and
/// the report waits out the same grace itself, for a screen that has not yet drawn the new turn.
/// A dialog can open with no hook to say so, and typing into one answers it, so until then the
/// report also says what the screen says: blocked while a dialog is up, working after it.
///
/// A screen reading as working holds the report however long that takes: another hook on the same
/// event can still be running, and can send the turn on. With no screen to read, which happens on a
/// pane listing agent rows, only the agent's confirmation that the turn ended lets it fall, and then
/// it falls at once.
fn settle_quiet_report(
    report: Option<Box<protocol::AgentIntegrationReport>>,
    detected: Option<&DetectedAgent>,
    now_unix_ms: u64,
) -> Option<Box<protocol::AgentIntegrationReport>> {
    use crate::session::protocol::DetectedAgentState;
    let mut report = report?;
    if report.unless_quiet.is_none() {
        return Some(report);
    }
    let reading = detected
        .filter(|detected| detected.agent.id == report.identity.id)
        .map(|detected| detected.state);
    let grace_passed = now_unix_ms.saturating_sub(report.reported_at_unix_ms)
        >= STATE_SETTLE_GRACE.as_millis() as u64;
    let ended = report
        .unless_quiet
        .as_ref()
        .is_some_and(|fallback| fallback.ended);
    let falls = match reading {
        Some(DetectedAgentState::Blocked) => {
            report.state = protocol::AgentState::Blocked;
            false
        }
        Some(DetectedAgentState::Working) => {
            report.state = protocol::AgentState::Working;
            false
        }
        Some(DetectedAgentState::Idle) => grace_passed,
        None => ended,
    };
    if falls && let Some(fallback) = report.unless_quiet.take() {
        report.state = fallback.state;
        report.reason = fallback.reason;
    }
    Some(report)
}

/// Keep a reading steady across a single frame that says the pane went quiet.
///
/// Pure in `now`, and one-directional: a state only ever holds against a *quieter* one, and only
/// for [`STATE_SETTLE_GRACE`] measured from the last frame that positively showed it. Getting
/// louder - starting work, or stopping to ask - is always immediate, and a pane that has genuinely
/// finished says so once the grace runs out.
fn settle_state_flicker(
    resolved: Option<DetectedAgent>,
    settled: &mut Option<(crate::session::protocol::DetectedAgentState, Instant)>,
    now: Instant,
) -> Option<DetectedAgent> {
    let Some(detected) = resolved else {
        *settled = None;
        return None;
    };
    if let Some((held, since)) = *settled
        && attention_rank(detected.state) < attention_rank(held)
        && now.duration_since(since) < STATE_SETTLE_GRACE
    {
        return Some(DetectedAgent {
            blocker: None,
            agent: detected.agent,
            state: held,
        });
    }
    // Quiet is the resting state, not something to hold anything against later.
    *settled = (attention_rank(detected.state) > 0).then_some((detected.state, now));
    Some(detected)
}

/// Resolve the pane's displayable cwd per [`PaneCwdSource`]'s precedence order: a valid remote
/// shell report first, then the directory a program the shell runs was started in, then a valid
/// local shell report, then the process-inspector fallback (always local by construction - it reads
/// the actual child process, never a remote one), then the pane's original launch directory. An
/// invalid report (non-UTF-8 path bytes given the JSON wire encoding, or a non-absolute path) falls
/// through to the next tier rather than being repaired, per the plan.
///
/// A shell reports its directory as it draws a prompt, so `cd dir && program` keeps the report on
/// the directory the line started in until the program exits. The directory the program was
/// started in is the truth for that whole run, and it is the one a snapshot must restore the pane
/// into, or a resumed agent or a replayed relative path starts in the wrong place. It is read once,
/// as the job first holds the terminal: a program that later changes its own directory still runs
/// again from where it was started. A remote report names a directory this host cannot see, so a
/// local `ssh` process never overrides it.
fn resolve_cwd(
    pane: &mut ServerPane,
    reported: Option<&TerminalWorkingDirectory>,
    inspector: &impl ProcessInspector,
) -> (Option<String>, Option<String>, PaneCwdSource) {
    let reported = reported.and_then(|reported| {
        let path = decode_reported_path(reported)?;
        let host = (!is_local_host(reported.host.as_deref()))
            .then(|| reported.host.as_deref().unwrap_or_default().to_string());
        Some((path, host))
    });
    if let Some((path, Some(host))) = reported {
        return (Some(path), Some(host), PaneCwdSource::ShellReport);
    }
    let job = pane.pty.as_ref().and_then(|pty| inspector.shell_job(pty));
    if let Some(path) = foreground_launch_cwd(&mut pane.foreground_launch_cwd, job, |group| {
        inspector.process_cwd(group)
    }) {
        return (Some(path), None, PaneCwdSource::ProcessInspector);
    }
    if let Some((path, None)) = reported {
        return (Some(path), None, PaneCwdSource::ShellReport);
    }
    if let Some(pty) = &pane.pty
        && let Some(path) = inspector.cwd(pty)
    {
        return (
            Some(path.to_string_lossy().to_string()),
            None,
            PaneCwdSource::ProcessInspector,
        );
    }
    (pane.cwd.clone(), None, PaneCwdSource::LaunchDirectory)
}

/// The directory foreground `job` was started in, read the first time that job is seen and kept
/// while it holds the terminal. `None` once no job does, which forgets the last one. A read that
/// fails is not remembered, so the next poll tries again.
fn foreground_launch_cwd(
    remembered: &mut Option<(u32, String)>,
    job: Option<u32>,
    read: impl FnOnce(u32) -> Option<std::path::PathBuf>,
) -> Option<String> {
    let Some(job) = job else {
        *remembered = None;
        return None;
    };
    if let Some((group, cwd)) = remembered.as_ref()
        && *group == job
    {
        return Some(cwd.clone());
    }
    let cwd = read(job)?.to_string_lossy().into_owned();
    *remembered = Some((job, cwd.clone()));
    Some(cwd)
}

/// Whether two resolved cwds name the same directory, under the platform's own comparison rules
/// (case-insensitive on Windows). A pane whose shell reports `c:\users\x` where its launch
/// directory was recorded as `C:\Users\x` has not changed directory, and must not burn a sequence
/// number - and therefore a `PaneRuntimeChanged` broadcast to every client - saying it has.
fn cwd_unchanged(candidate: &Option<String>, current: &Option<String>) -> bool {
    match (candidate, current) {
        (Some(candidate), Some(current)) => crate::platform::paths::paths_equal(candidate, current),
        (None, None) => true,
        _ => false,
    }
}

/// Percent-decoded `OSC 7`/`OSC 9;9` path bytes are exposed as raw bytes by the framework (never
/// lossy-converted) so a *local* filesystem operation could handle non-UTF-8 bytes exactly; this
/// wire protocol's control channel is JSON text, though, so a report that is not valid UTF-8
/// cannot be represented here without exactly the silent lossy conversion the plan forbids -
/// treated as an invalid report and left to fall through to the next precedence tier instead.
///
/// A decodable report is then normalized (and validated) by
/// [`crate::platform::paths::normalize_reported_cwd`], which is what applies the Unix leading-`/`
/// rule and the Windows drive-letter/UNC rules.
fn decode_reported_path(reported: &TerminalWorkingDirectory) -> Option<String> {
    crate::platform::paths::normalize_reported_cwd(reported.path_str()?)
}

/// Whether an `OSC 7` `host` component names this machine (`None`/empty/`localhost` always count
/// as local). Falls back to treating an unresolvable local hostname as "not local" - the safer
/// direction, since it only means a genuinely local report loses its `ShellReport` tier rather
/// than a remote one being mistaken for local.
fn is_local_host(host: Option<&str>) -> bool {
    match host {
        None => true,
        Some(host) if host.is_empty() || host.eq_ignore_ascii_case("localhost") => true,
        Some(host) => {
            crate::platform::user::hostname().is_some_and(|local| local.eq_ignore_ascii_case(host))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::{TerminalColorPalette, TerminalWorkingDirectorySource};

    fn test_publisher() -> PanePublisher {
        PanePublisher {
            epoch: 0,
            responses: Vec::new(),
            id: "sessions".into(),
            kind: protocol::PublisherKind::Agent,
        }
    }

    fn catalog() -> AgentCatalog {
        AgentCatalog::builtin()
    }

    fn make_pane() -> ServerPane {
        ServerPane {
            launch_id: String::new(),
            launch_route: None,
            scrollback: 100,
            generation: 1,
            title: None,
            event_watch: Default::default(),
            cwd: Some("/launch/dir".to_string()),
            launch: None,
            agent_resume: None,
            keep_open: false,
            command_completed: false,
            cell: tui_lipan::TerminalCellSize::default(),
            shell: Vec::new(),
            env: Vec::new(),
            palette: WirePalette::from(TerminalColorPalette::default()),
            pty: None,
            pty_resize_pending: false,
            fit: None,
            terminal: tui_lipan::TerminalScreen::new(24, 80, 100),
            content_generation: 0,
            output_sequence: 0,
            output_coalesce_epoch: 0,
            output_times: VecDeque::new(),
            output_ledger: VecDeque::new(),
            output_bytes_sent: 0,
            graphics_pacer: Default::default(),
            cols: 80,
            rows: 24,
            exited: None,
            log: None,
            runtime: PaneRuntimeState::default(),
            program_status_sync: Default::default(),
            command: Default::default(),
            drag_and_drop: Default::default(),
            agent: AgentScratch::default(),
            program_on_path: None,
            foreground_launch_cwd: None,
            borrowed_program_name: None,
            last_git_read: None,
            runtime_marker: None,
            program_resume: Default::default(),
            resumed_program: None,
        }
    }

    #[test]
    fn agent_references_change_only_when_the_semantic_occupant_changes() {
        let mut scratch = AgentScratch::default();
        let runtime = |id: Option<&str>, state| PaneRuntimeState {
            detected_agent: id.map(|id| DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new(id, id).into(),
                state,
            }),
            ..PaneRuntimeState::default()
        };
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 3,
            generation: 7,
        };

        scratch.sync_references(&runtime(
            Some("claude"),
            protocol::DetectedAgentState::Working,
        ));
        let first = scratch.references(pane_ref.clone())[0].incarnation;
        scratch.sync_references(&runtime(
            Some("claude"),
            protocol::DetectedAgentState::Blocked,
        ));
        assert_eq!(scratch.references(pane_ref.clone())[0].incarnation, first);

        scratch.sync_references(&runtime(Some("codex"), protocol::DetectedAgentState::Idle));
        let replacement = scratch.references(pane_ref.clone())[0].incarnation;
        assert!(replacement > first);

        scratch.sync_references(&PaneRuntimeState::default());
        scratch.sync_references(&runtime(Some("codex"), protocol::DetectedAgentState::Idle));
        assert!(scratch.references(pane_ref)[0].incarnation > replacement);
    }

    /// A finished run is what every client's "done, not yet looked at" reads. Only a working agent
    /// that goes quiet under the same reference finishes one: a blocked agent the user dismissed
    /// did not, and a replacement agent's quiet start is not its predecessor finishing.
    #[test]
    fn a_quiet_report_waits_out_the_grace_for_a_screen_yet_to_draw_the_turn() {
        use protocol::{AgentState, QuietFallback};
        let report = |at| {
            Some(Box::new(protocol::AgentIntegrationReport {
                integration: "token".into(),
                identity: crate::session::protocol::AgentIdentity::new("claude", "Claude"),
                reference: protocol::AgentRef {
                    pane: protocol::PaneRef {
                        session_instance: protocol::SessionInstanceId::for_test("server"),
                        pane_id: 1,
                        generation: 1,
                    },
                    slot: None,
                    incarnation: 1,
                },
                state: AgentState::Working,
                reason: None,
                native_session: None,
                unless_quiet: Some(QuietFallback {
                    state: AgentState::Idle,
                    reason: None,
                    ended: false,
                }),
                seq: 1,
                reported_at_unix_ms: at,
            }))
        };
        let detected = |id: &str, state| DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new(id, id).into(),
            state,
        };
        let idle = detected("claude", protocol::DetectedAgentState::Idle);
        let grace = STATE_SETTLE_GRACE.as_millis() as u64;
        let state = |report: Option<Box<protocol::AgentIntegrationReport>>| report.unwrap().state;

        assert_eq!(
            state(settle_quiet_report(
                report(1000),
                Some(&idle),
                1000 + grace - 1
            )),
            AgentState::Working
        );
        assert_eq!(
            state(settle_quiet_report(report(1000), Some(&idle), 1000 + grace)),
            AgentState::Idle
        );
        // A turn that ended waits on a screen reading as working: another hook may send it on.
        let finished = |at| {
            let mut report = report(at).unwrap();
            report.unless_quiet.as_mut().unwrap().state = AgentState::Done;
            Some(report)
        };
        let working = detected("claude", protocol::DetectedAgentState::Working);
        assert_eq!(
            state(settle_quiet_report(finished(0), Some(&working), u64::MAX)),
            AgentState::Working
        );
        // With no screen to read, only the agent's confirmation ends it, however long it takes.
        assert_eq!(
            state(settle_quiet_report(finished(1000), None, u64::MAX)),
            AgentState::Working
        );
        let ended = |at| {
            let mut report = finished(at).unwrap();
            report.unless_quiet.as_mut().unwrap().ended = true;
            Some(report)
        };
        assert_eq!(
            state(settle_quiet_report(ended(1000), None, 1000)),
            AgentState::Done
        );
        // A screen still decides when it can speak: a dialog can follow the confirmation.
        assert_eq!(
            state(settle_quiet_report(ended(0), Some(&working), u64::MAX)),
            AgentState::Working
        );
        assert_eq!(
            state(settle_quiet_report(
                ended(1000),
                Some(&idle),
                1000 + grace - 1
            )),
            AgentState::Working
        );
        // Anything but `done` is a guess: no reading, or another program's, can't confirm it.
        assert_eq!(
            state(settle_quiet_report(report(0), None, 1000 + grace)),
            AgentState::Working
        );
        let other = detected("codex", protocol::DetectedAgentState::Idle);
        assert_eq!(
            state(settle_quiet_report(report(0), Some(&other), 1000 + grace)),
            AgentState::Working
        );
    }

    #[test]
    fn completions_count_each_run_that_ends() {
        let mut scratch = AgentScratch::default();
        let runtime = |id: &str, state| PaneRuntimeState {
            detected_agent: Some(DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new(id, id).into(),
                state,
            }),
            ..PaneRuntimeState::default()
        };
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 3,
            generation: 7,
        };
        let mut current = PaneRuntimeState::default();
        let mut step = |scratch: &mut AgentScratch, next: PaneRuntimeState| {
            let before = scratch.agent_states(&current);
            scratch.observe(before, &next);
            current = next;
            scratch.records(pane_ref.clone())
        };
        use protocol::DetectedAgentState::{Blocked, Idle, Working};

        step(&mut scratch, runtime("claude", Working));
        step(&mut scratch, runtime("claude", Blocked));
        step(&mut scratch, runtime("claude", Working));
        let records = step(&mut scratch, runtime("claude", Idle));
        assert_eq!(records[0].completions, 1, "blocked and resumed is one run");

        step(&mut scratch, runtime("claude", Blocked));
        let records = step(&mut scratch, runtime("claude", Idle));
        assert_eq!(records[0].completions, 1, "a dismissed prompt is not a run");

        // An approved tool can finish inside the settle grace, so `working` is never seen again.
        step(&mut scratch, runtime("claude", Working));
        step(&mut scratch, runtime("claude", Blocked));
        let records = step(&mut scratch, runtime("claude", Idle));
        assert_eq!(records[0].completions, 2, "a run can end from blocked");

        step(&mut scratch, runtime("claude", Blocked));
        let records = step(&mut scratch, runtime("claude", Idle));
        assert_eq!(
            records[0].completions, 2,
            "and that run is not counted twice"
        );

        step(&mut scratch, runtime("claude", Working));
        let records = step(&mut scratch, runtime("codex", Idle));
        assert_eq!(records[0].completions, 0, "a new agent starts from zero");
    }

    /// A run that fails has ended - its clock stops - but it did not finish: the failure is its
    /// own state to look at, not a result waiting to be read.
    #[test]
    fn a_failed_run_ends_without_counting_as_finished() {
        assert_eq!(
            next_run_start(Some("working"), Some(10), Some("error"), 20),
            None
        );
        let report = |state| PaneRuntimeState {
            status: Some(PaneStatus {
                value: protocol::AgentState::as_str(state).into(),
                reason: None,
                set_at: 1,
            }),
            detected_agent: Some(DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new("codex", "Codex").into(),
                state: protocol::DetectedAgentState::Idle,
            }),
            ..PaneRuntimeState::default()
        };
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 3,
            generation: 7,
        };
        let mut scratch = AgentScratch::default();
        let working = report(protocol::AgentState::Working);
        scratch.observe(Vec::new(), &working);
        let failed = report(protocol::AgentState::Error);
        scratch.observe(scratch.agent_states(&working), &failed);
        assert_eq!(scratch.records(pane_ref)[0].completions, 0);
    }

    /// Several agents in one pane finish separately: each published row counts its own runs, and
    /// re-binding the same integration claim keeps the runs it already finished.
    #[test]
    fn completions_belong_to_one_row_and_survive_a_claim_rebind() {
        let row = |id: &str, status: &str| protocol::PublishedRow {
            publisher: "7/sessions".into(),
            kind: protocol::PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: id.into(),
            title: id.into(),
            status: status.into(),
            reason: None,
            active: false,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
        };
        let rows = |left: &str, right: &str| PaneRuntimeState {
            rows: vec![row("left", left), row("right", right)],
            ..PaneRuntimeState::default()
        };
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 3,
            generation: 7,
        };
        let mut scratch = AgentScratch::default();
        let first = rows("working", "working");
        scratch.observe(Vec::new(), &first);
        let finished = rows("idle", "working");
        scratch.observe(scratch.agent_states(&first), &finished);
        let completions: Vec<_> = scratch
            .records(pane_ref.clone())
            .into_iter()
            .map(|record| (record.reference.slot.unwrap().id, record.completions))
            .collect();
        assert_eq!(
            completions,
            vec![("left".to_string(), 1), ("right".to_string(), 0)]
        );

        let claim = |state| PaneRuntimeState {
            integration: Some(Box::new(protocol::AgentIntegrationReport {
                unless_quiet: None,
                integration: "hook-a".into(),
                identity: protocol::AgentIdentity::new("claude", "Claude Code"),
                reference: protocol::AgentRef {
                    pane: pane_ref.clone(),
                    slot: None,
                    incarnation: 40,
                },
                state,
                reason: None,
                native_session: None,
                seq: 1,
                reported_at_unix_ms: 42,
            })),
            ..PaneRuntimeState::default()
        };
        let mut scratch = AgentScratch::default();
        let working = claim(protocol::AgentState::Working);
        scratch.observe(Vec::new(), &working);
        let done = claim(protocol::AgentState::Done);
        scratch.observe(scratch.agent_states(&working), &done);
        scratch.sync_references(&done);
        assert_eq!(scratch.records(pane_ref)[0].completions, 1);
    }

    /// Hooks reporting on one published row finish that row's run, even while the publisher
    /// still calls it idle.
    #[test]
    fn a_hook_report_finishes_the_row_it_speaks_for() {
        let row = protocol::PublishedRow {
            publisher: "7/sessions".into(),
            kind: protocol::PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: "quiet".into(),
            title: "quiet".into(),
            status: "idle".into(),
            reason: None,
            active: false,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: Some("native-quiet".into()),
        };
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 3,
            generation: 7,
        };
        let reported = |state| PaneRuntimeState {
            rows: vec![row.clone()],
            integration: Some(Box::new(protocol::AgentIntegrationReport {
                unless_quiet: None,
                integration: "hook-a".into(),
                identity: protocol::AgentIdentity::new("claude", "Claude Code"),
                reference: protocol::AgentRef {
                    pane: pane_ref.clone(),
                    slot: None,
                    incarnation: 40,
                },
                state,
                reason: None,
                native_session: Some("native-quiet".into()),
                seq: 1,
                reported_at_unix_ms: 42,
            })),
            ..PaneRuntimeState::default()
        };
        let mut scratch = AgentScratch::default();
        let working = reported(protocol::AgentState::Working);
        scratch.observe(Vec::new(), &working);
        let done = reported(protocol::AgentState::Done);
        scratch.observe(scratch.agent_states(&working), &done);
        let row_record = scratch
            .records(pane_ref)
            .into_iter()
            .find(|record| record.reference.slot.is_some())
            .unwrap();
        assert_eq!(row_record.completions, 1);
    }

    #[test]
    fn integration_claim_restores_its_bound_reference_after_detection_reset() {
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 3,
            generation: 7,
        };
        let reference = protocol::AgentRef {
            pane: pane_ref.clone(),
            slot: None,
            incarnation: 9,
        };
        let runtime = PaneRuntimeState {
            integration: Some(Box::new(protocol::AgentIntegrationReport {
                unless_quiet: None,
                integration: "hook-a".into(),
                identity: protocol::AgentIdentity::new("claude", "Claude Code"),
                reference: reference.clone(),
                state: protocol::AgentState::Working,
                reason: None,
                native_session: None,
                seq: 1,
                reported_at_unix_ms: 42,
            })),
            ..PaneRuntimeState::default()
        };
        let mut scratch = AgentScratch::default();
        scratch.sync_references(&runtime);
        let mut runtime = runtime;
        runtime.agent_launch += 1;
        scratch.sync_references(&runtime);
        assert_eq!(
            scratch.references(pane_ref.clone()),
            vec![reference.clone()]
        );
        scratch.clear_runtime_identity();
        scratch.sync_references(&runtime);

        assert_eq!(scratch.references(pane_ref), vec![reference]);
    }

    #[test]
    fn integration_retires_only_on_strong_process_replacement_evidence() {
        let integration = protocol::AgentIntegrationReport {
            unless_quiet: None,
            integration: "hook-a".into(),
            identity: protocol::AgentIdentity::new("claude", "Claude Code"),
            reference: protocol::AgentRef {
                pane: protocol::PaneRef {
                    session_instance: protocol::SessionInstanceId::for_test("server"),
                    pane_id: 3,
                    generation: 7,
                },
                slot: None,
                incarnation: 1,
            },
            state: protocol::AgentState::Working,
            reason: None,
            native_session: None,
            seq: 1,
            reported_at_unix_ms: 42,
        };
        let mut runtime = PaneRuntimeState {
            command_phase: PaneCommandPhase::Executing,
            ..PaneRuntimeState::default()
        };
        assert!(!integration_has_strong_replacement_evidence(
            &integration,
            &runtime
        ));

        runtime.command_phase = PaneCommandPhase::Prompt;
        assert!(integration_has_strong_replacement_evidence(
            &integration,
            &runtime
        ));
        runtime.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: protocol::AgentIdentity::new("claude", "Claude Code").into(),
            state: protocol::DetectedAgentState::Idle,
        });
        assert!(integration_has_strong_replacement_evidence(
            &integration,
            &runtime
        ));
        runtime.integration = Some(Box::new(integration.clone()));
        let claimed = protocol::agent_signature(&runtime);
        runtime.integration = None;
        let retired = protocol::agent_signature(&runtime);
        assert_ne!(
            claimed, retired,
            "retirement to sticky idle detection is summary-visible"
        );
        runtime.command_phase = PaneCommandPhase::Executing;
        assert!(!integration_has_strong_replacement_evidence(
            &integration,
            &runtime
        ));
        runtime.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: protocol::AgentIdentity::new("codex", "Codex").into(),
            state: protocol::DetectedAgentState::Working,
        });
        assert!(integration_has_strong_replacement_evidence(
            &integration,
            &runtime
        ));
    }

    /// A row's own cwd is validated and its project resolved by the server, from the filesystem,
    /// whatever the publisher claimed. A cwd on another host is kept but never probed here.
    #[test]
    fn published_row_cwds_resolve_to_their_worktree_and_repository() {
        let dir = std::env::temp_dir().join(format!("rozi-row-cwd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        let gitdir = repo.join(".git").join("worktrees").join("fix");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(repo.join(".git").join("HEAD"), b"ref: refs/heads/master\n").unwrap();
        std::fs::write(gitdir.join("HEAD"), b"ref: refs/heads/worktree-fix\n").unwrap();
        std::fs::write(gitdir.join("commondir"), b"../..\n").unwrap();
        let worktree = repo.join(".claude").join("worktrees").join("fix");
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", gitdir.to_string_lossy()).as_bytes(),
        )
        .unwrap();

        let row = |id: &str, cwd: Option<String>| protocol::PublishedRow {
            publisher: "sessions".into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: id.into(),
            title: id.into(),
            status: "working".into(),
            reason: None,
            active: false,
            work_started_at: None,
            cwd,
            native_session: None,
            project: Some(protocol::RowProject {
                root: "/forged".into(),
                repository: None,
                branch: Some("forged".into()),
            }),
        };
        let inside = worktree.join("src").to_string_lossy().into_owned();
        let rows = vec![
            row("worktree", Some(inside.clone())),
            row("relative", Some("src".into())),
            row("none", None),
        ];

        let local = sanitize_rows(rows.clone(), &[], 1, true, &test_publisher());
        let project = local[0].project.as_ref().expect("resolved project");
        assert_eq!(local[0].cwd.as_deref(), Some(inside.as_str()));
        assert_eq!(project.root, worktree.to_string_lossy());
        assert_eq!(project.branch.as_deref(), Some("worktree-fix"));
        assert_eq!(
            project.repository.as_deref(),
            Some(repo.to_string_lossy().as_ref())
        );
        // A relative path names no directory anyone else can resolve; nothing forged survives.
        assert_eq!(
            (local[1].cwd.as_deref(), local[1].project.as_ref()),
            (None, None)
        );
        assert_eq!(
            (local[2].cwd.as_deref(), local[2].project.as_ref()),
            (None, None)
        );

        let remote = sanitize_rows(rows, &[], 1, false, &test_publisher());
        assert_eq!(remote[0].cwd.as_deref(), Some(inside.as_str()));
        assert_eq!(remote[0].project, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only a publisher's first active row stays active, even with inactive rows between it and
    /// a later one marked active.
    #[test]
    fn only_the_first_active_row_of_a_snapshot_stays_active() {
        let row = |id: &str, active: bool| protocol::PublishedRow {
            live_session: None,
            reported: false,
            publisher: String::new(),
            kind: protocol::PublisherKind::Agent,
            id: id.into(),
            title: id.into(),
            status: "idle".into(),
            reason: None,
            active,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
        };
        let rows = sanitize_rows(
            vec![
                row("a", true),
                row("b", false),
                row("c", true),
                row("d", true),
            ],
            &[],
            1,
            true,
            &test_publisher(),
        );
        let active: Vec<_> = rows.iter().map(|row| row.active).collect();
        assert_eq!(active, [true, false, false, false]);
    }

    /// A native session id is an opaque reference matched by exact equality against the hooks'
    /// report: kept byte for byte, by the same rule `agents report` applies, or dropped.
    #[test]
    fn a_row_native_session_is_kept_exactly_or_not_at_all() {
        let row = |id: &str, native: &str| protocol::PublishedRow {
            publisher: "sessions".into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: id.into(),
            title: id.into(),
            status: "idle".into(),
            reason: None,
            active: false,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: Some(native.into()),
        };
        let long = "x".repeat(4096);
        let rows = sanitize_rows(
            vec![
                row("spaced", "  session id\u{200b} "),
                row("long", &long),
                row("control", "abc\u{7}def"),
                row("too-long", &format!("{long}y")),
            ],
            &[],
            1,
            true,
            &test_publisher(),
        );
        let native = rows
            .iter()
            .map(|row| row.native_session.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(
            native,
            vec![
                Some("  session id\u{200b} "),
                Some(long.as_str()),
                None,
                None
            ]
        );
        assert!(validate_native_session(Some("  session id\u{200b} ")).is_ok());
        assert!(validate_native_session(Some("abc\u{7}def")).is_err());
    }

    /// The row a hook report speaks for runs on the report's clock, whatever its publisher says.
    #[test]
    fn a_hook_report_starts_and_ends_its_rows_run() {
        let quiet = protocol::PublishedRow {
            publisher: "sessions".into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: "quiet".into(),
            title: "quiet".into(),
            status: "idle".into(),
            reason: None,
            active: true,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: Some("native-quiet".into()),
        };
        let report = |state| protocol::AgentIntegrationReport {
            unless_quiet: None,
            integration: "hook".into(),
            identity: protocol::AgentIdentity::new("claude", "Claude Code"),
            reference: protocol::AgentRef {
                pane: protocol::PaneRef {
                    session_instance: protocol::SessionInstanceId::for_test("server"),
                    pane_id: 1,
                    generation: 1,
                },
                slot: None,
                incarnation: 1,
            },
            state,
            reason: None,
            native_session: Some("native-quiet".into()),
            seq: 1,
            reported_at_unix_ms: 1,
        };
        let mut rows = vec![quiet.clone()];
        let working = report(protocol::AgentState::Working);
        restamp_row_clocks(&mut rows, std::slice::from_ref(&quiet), Some(&working), 100);
        assert_eq!(rows[0].work_started_at, Some(100));

        // Still working later: one run, not a new one.
        let previous = vec![protocol::effective_row(&rows[0], Some(&working))];
        restamp_row_clocks(&mut rows, &previous, Some(&working), 160);
        assert_eq!(rows[0].work_started_at, Some(100));

        let previous = vec![protocol::effective_row(&rows[0], Some(&working))];
        let done = report(protocol::AgentState::Done);
        restamp_row_clocks(&mut rows, &previous, Some(&done), 200);
        assert_eq!(rows[0].work_started_at, None);
    }

    #[test]
    fn published_slots_keep_independent_incarnations() {
        let row = |id: &str| protocol::PublishedRow {
            publisher: "sessions".into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: id.into(),
            title: id.into(),
            status: "working".into(),
            reason: None,
            active: false,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
        };
        let mut scratch = AgentScratch::default();
        let mut runtime = PaneRuntimeState {
            rows: vec![row("a"), row("b")],
            ..PaneRuntimeState::default()
        };
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 3,
            generation: 7,
        };
        scratch.sync_references(&runtime);
        let initial = scratch.references(pane_ref.clone());
        runtime.agent_launch += 1;
        scratch.sync_references(&runtime);
        assert_eq!(scratch.references(pane_ref.clone()), initial);
        let a = initial
            .iter()
            .find(|item| item.slot.as_ref().map(|slot| slot.id.as_str()) == Some("a"));
        let b = initial
            .iter()
            .find(|item| item.slot.as_ref().map(|slot| slot.id.as_str()) == Some("b"));
        let (a, b) = (a.unwrap().incarnation, b.unwrap().incarnation);

        runtime.rows.remove(0);
        scratch.sync_references(&runtime);
        runtime.rows.push(row("a"));
        scratch.sync_references(&runtime);
        let next = scratch.references(pane_ref);
        assert_eq!(
            next.iter()
                .find(|item| item.slot.as_ref().map(|slot| slot.id.as_str()) == Some("b"))
                .unwrap()
                .incarnation,
            b
        );
        assert!(
            next.iter()
                .find(|item| item.slot.as_ref().map(|slot| slot.id.as_str()) == Some("a"))
                .unwrap()
                .incarnation
                > a
        );
    }

    /// Only agent occupants are referenced: a generic publisher's rows and a bare `rozi status`
    /// get no `AgentRef`, so nothing can wait on or prompt them, while a detected agent beside
    /// them keeps its own.
    #[test]
    fn activities_never_get_agent_references() {
        let activity = |id: &str| protocol::PublishedRow {
            live_session: None,
            reported: false,
            publisher: "publish:prs".into(),
            kind: protocol::PublisherKind::Activity,
            id: id.into(),
            title: id.into(),
            status: "working".into(),
            reason: None,
            active: false,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
        };
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 3,
            generation: 7,
        };
        let mut scratch = AgentScratch::default();
        let mut runtime = PaneRuntimeState {
            rows: vec![activity("pr-1")],
            status: Some(PaneStatus {
                value: "working".into(),
                reason: None,
                set_at: 1,
            }),
            ..PaneRuntimeState::default()
        };
        scratch.sync_references(&runtime);
        assert!(scratch.references(pane_ref.clone()).is_empty());

        runtime.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: protocol::AgentIdentity::new("codex", "Codex").into(),
            state: protocol::DetectedAgentState::Working,
        });
        scratch.sync_references(&runtime);
        let references = scratch.references(pane_ref);
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].slot, None);
    }

    fn row_of(publisher: &str, kind: protocol::PublisherKind, id: &str) -> protocol::PublishedRow {
        protocol::PublishedRow {
            live_session: None,
            reported: false,
            publisher: publisher.into(),
            kind,
            id: id.into(),
            title: String::new(),
            status: "working".into(),
            reason: None,
            active: false,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
        }
    }

    /// A PR watcher updating its activity rows beside an idle Codex says nothing new about Codex,
    /// so the agent summary's change time stays put; an agent row arriving moves it.
    #[test]
    fn activity_updates_leave_the_agent_summary_time_alone() {
        let mut pane = make_pane();
        pane.runtime.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: protocol::AgentIdentity::new("codex", "Codex").into(),
            state: protocol::DetectedAgentState::Idle,
        });
        pane.agent.summary_changed_at = 1;
        let activity = protocol::PublisherKind::Activity;
        replace_pane_rows(&mut pane, vec![row_of("7/publish:prs", activity, "pr-1")]);
        replace_pane_rows(
            &mut pane,
            vec![
                row_of("7/publish:prs", activity, "pr-1"),
                row_of("7/publish:prs", activity, "pr-2"),
            ],
        );
        replace_pane_rows(&mut pane, Vec::new());
        assert_eq!(pane.agent.summary_changed_at, 1);

        replace_pane_rows(
            &mut pane,
            vec![row_of("7/sessions", protocol::PublisherKind::Agent, "s")],
        );
        assert_ne!(pane.agent.summary_changed_at, 1);
    }

    /// A client that leaves takes its publishers' rows with it, and only its own.
    #[cfg(unix)]
    #[test]
    fn a_departing_client_withdraws_only_its_own_rows() {
        let mut server = SessionServer::new_named("dev");
        let mut pane = make_pane();
        let activity = protocol::PublisherKind::Activity;
        pane.runtime.rows = vec![
            row_of("3/publish:tasks", activity, "a"),
            row_of("4/publish:tasks", activity, "b"),
        ];
        server.panes.insert(1, pane);
        let messages = server.withdraw_client_rows(3);
        assert_eq!(messages.len(), 1);
        let ids: Vec<_> = server.panes[&1]
            .runtime
            .rows
            .iter()
            .map(|row| row.publisher.as_str())
            .collect();
        assert_eq!(ids, ["4/publish:tasks"]);
        assert!(
            server.withdraw_client_rows(3).is_empty(),
            "nothing left to withdraw"
        );
    }

    /// A retained conversation is forgotten once the pane shows it is over: the shell back at its
    /// prompt, or another agent in its place. The same agent still running keeps it.
    #[test]
    fn a_retained_conversation_ends_with_its_agent() {
        let retained = RetainedResume {
            agent: "claude".into(),
            session: "abc".into(),
            reported_at: 1,
            reported: false,
        };
        let detected = |id: &str| {
            Some(DetectedAgent {
                blocker: None,
                agent: protocol::AgentIdentity::new(id, id).into(),
                state: protocol::DetectedAgentState::Idle,
            })
        };
        let running = PaneRuntimeState {
            command_phase: PaneCommandPhase::Executing,
            detected_agent: detected("claude"),
            ..PaneRuntimeState::default()
        };
        assert!(!conversation_ended(&retained, &running));
        assert!(conversation_ended(
            &retained,
            &PaneRuntimeState {
                command_phase: PaneCommandPhase::Prompt,
                ..running.clone()
            }
        ));
        assert!(conversation_ended(
            &retained,
            &PaneRuntimeState {
                detected_agent: detected("codex"),
                ..running
            }
        ));
    }

    #[test]
    fn a_qualified_publisher_names_its_client() {
        let qualified = protocol::qualified_publisher(12, "publish:tasks");
        assert_eq!(qualified, "12/publish:tasks");
        assert_eq!(
            protocol::publisher_owner(&qualified),
            Some((12, "publish:tasks"))
        );
        assert_eq!(protocol::publisher_owner("publish:tasks"), None);
        assert!(!publisher_id_is_valid("a/b"));
    }

    /// One publisher replacing its rows keeps its place and leaves every other publisher's rows
    /// in theirs.
    #[test]
    fn a_publisher_replaces_only_its_own_rows_in_place() {
        let row = |publisher: &str, id: &str| protocol::PublishedRow {
            live_session: None,
            reported: false,
            publisher: publisher.into(),
            kind: protocol::PublisherKind::Activity,
            id: id.into(),
            title: String::new(),
            status: "idle".into(),
            reason: None,
            active: false,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
        };
        let ids = |rows: &[protocol::PublishedRow]| {
            rows.iter()
                .map(|row| format!("{}/{}", row.publisher, row.id))
                .collect::<Vec<_>>()
        };
        let current = vec![row("a", "1"), row("b", "1"), row("c", "1")];
        let next = splice_publisher_rows(&current, "b", vec![row("b", "2"), row("b", "3")]);
        assert_eq!(ids(&next), ["a/1", "b/2", "b/3", "c/1"]);
        let next = splice_publisher_rows(&next, "b", Vec::new());
        assert_eq!(ids(&next), ["a/1", "c/1"]);
        let next = splice_publisher_rows(&next, "d", vec![row("d", "1")]);
        assert_eq!(ids(&next), ["a/1", "c/1", "d/1"]);
    }

    struct StubInspector;
    impl ProcessInspector for StubInspector {
        fn cwd(
            &self,
            _pty: &dyn crate::platform::process::PtyProcess,
        ) -> Option<std::path::PathBuf> {
            None
        }
        fn foreground_program(
            &self,
            _pty: &dyn crate::platform::process::PtyProcess,
        ) -> Option<String> {
            None
        }
    }

    /// A command is replayed by typing it back at a prompt, so an argument carrying a control
    /// character would not return as one argument at all. Half an invocation is worse than none:
    /// a program restored with some of its flags is a different program.
    #[test]
    fn arguments_that_could_not_be_typed_back_discard_the_whole_invocation() {
        let argv = |words: &[&str]| {
            words
                .iter()
                .map(|word| word.to_string())
                .collect::<Vec<_>>()
        };

        assert_eq!(
            replayable_arguments(&argv(&["claude", "--model", "opus"])),
            argv(&["--model", "opus"]),
            "argv[0] is the program, not one of its arguments"
        );
        assert!(replayable_arguments(&argv(&["claude"])).is_empty());
        assert!(replayable_arguments(&[]).is_empty());
        assert_eq!(
            replayable_arguments(&argv(&["grep", "-r", ""])),
            argv(&["-r", ""]),
            "an empty argument is quotable, so it is not a reason to drop the rest"
        );
        assert!(
            replayable_arguments(&argv(&["sh", "-c", "one\ntwo"])).is_empty(),
            "a newline would end the replayed command line early"
        );
    }

    #[test]
    fn resurrection_tracks_only_runtime_fields_written_to_its_snapshot() {
        let current = PaneRuntimeState::default();
        let mut candidate = current.clone();
        candidate.foreground_program = Some("nvim".to_string());
        assert!(resurrection_foreground_changed(&current, &candidate));

        let mut client_only = current.clone();
        client_only.git_branch = Some("feature".to_string());
        client_only.work_started_at = Some(42);
        assert!(!resurrection_foreground_changed(&current, &client_only));
    }

    /// An interpreted program is not the process holding the terminal: `python3 /bin/agent --go`
    /// is what a `#!/usr/bin/env python3` script named `agent` looks like from outside. The
    /// arguments the user gave start after the program's own name, not after the interpreter's.
    #[test]
    fn an_interpreted_program_is_found_where_it_sits_in_the_command_line() {
        let launch = |exe: Option<&str>, words: &[&str]| ForegroundLaunch {
            executable: exe.map(std::path::PathBuf::from),
            argv: words.iter().map(|word| word.to_string()).collect(),
        };

        assert_eq!(
            program_position(
                "agent",
                &launch(Some("/usr/bin/python3"), &["python3", "/bin/agent", "--go"])
            ),
            Some(1)
        );
        assert_eq!(
            program_position("agent", &launch(Some("/bin/agent"), &["agent", "--go"])),
            Some(0),
            "a program that runs as itself starts at the front"
        );
        // `sudo agent --go` reports `sudo`, which is genuinely what the pane is running.
        assert_eq!(
            program_position(
                "sudo",
                &launch(Some("/usr/bin/sudo"), &["sudo", "agent", "--go"])
            ),
            Some(0)
        );
        // A shell function or a launcher that execs something unrelated never names the program
        // the shell reported, and must not have its own arguments attributed to it.
        assert_eq!(
            program_position(
                "agent",
                &launch(Some("/usr/bin/node"), &["node", "/opt/other.js", "--go"])
            ),
            None
        );
    }

    /// Cursor's `agent` launcher ends in `exec -a "$0" node --use-system-ca index.js "$@"`, so the
    /// process calls itself `agent` while running `node`. Its `argv[1..]` is the interpreter's
    /// command line, and restoring it once typed `agent --use-system-ca …/index.js` into a pane.
    #[cfg(unix)]
    #[test]
    fn a_wrapper_that_execs_under_its_own_name_recovers_script_arguments() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("rozi-runtime-borrowed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let executable = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path.to_string_lossy().into_owned()
        };
        // Names no developer `PATH` resolves, so the absolute paths are kept either way.
        let node = executable("node");
        let wrapper = executable("rozi-test-agent");
        let editor = executable("rozi-test-vim");
        let link = dir.join("rozi-test-vi").to_string_lossy().into_owned();
        std::os::unix::fs::symlink(&editor, &link).unwrap();
        let launch = |exe: &str, words: &[&str]| ForegroundLaunch {
            executable: Some(std::path::PathBuf::from(exe)),
            argv: words.iter().map(|word| word.to_string()).collect(),
        };
        let mut pane = make_pane();

        assert_eq!(
            foreground_launch(
                &mut pane,
                Some("rozi-test-agent"),
                Some(&launch(
                    &node,
                    &[&wrapper, "--use-system-ca", "/opt/agent/index.js"]
                )),
            ),
            (Some(wrapper.clone()), Vec::new()),
            "the wrapper is the program to replay; node's arguments are not its arguments"
        );
        let script = executable("index.js");
        let preload = executable("preload.js");
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let unrelated = elsewhere.join("index.js");
        std::fs::write(&unrelated, b"").unwrap();
        for options in [
            vec!["--use-system-ca"],
            vec!["-r", preload.as_str()],
            vec!["--require", preload.as_str(), "--use-system-ca"],
            vec!["--require=some-module"],
            vec!["--"],
            vec![],
        ] {
            let mut words = vec![wrapper.as_str()];
            words.extend(options);
            words.extend([script.as_str(), "--resume", "session with spaces", ""]);
            assert_eq!(
                foreground_launch(
                    &mut pane,
                    Some("rozi-test-agent"),
                    Some(&launch(&node, &words))
                ),
                (
                    Some(wrapper.clone()),
                    vec!["--resume".into(), "session with spaces".into(), "".into()]
                ),
                "only the script's arguments should be replayed: {words:?}"
            );
        }
        for tail in [
            vec!["--unknown", script.as_str(), "--resume"],
            vec!["-e", script.as_str(), "--resume"],
            vec!["-r", preload.as_str()],
            vec!["--require"],
            vec!["--"],
            vec!["index.js", "--resume"],
            vec![unrelated.to_str().unwrap(), "--resume"],
            vec![dir.to_str().unwrap(), "--resume"],
            vec![script.as_str(), "unsafe\nargument"],
        ] {
            let mut words = vec![wrapper.as_str()];
            words.extend(tail);
            assert_eq!(
                foreground_launch(
                    &mut pane,
                    Some("rozi-test-agent"),
                    Some(&launch(&node, &words))
                ),
                (Some(wrapper.clone()), Vec::new()),
                "ambiguous or unsafe arguments must not be replayed: {words:?}"
            );
        }
        let system_node = elsewhere.join("node");
        std::fs::write(&system_node, b"").unwrap();
        let wrapper_link = elsewhere.join("rozi-test-agent");
        std::os::unix::fs::symlink(&wrapper, &wrapper_link).unwrap();
        assert_eq!(
            foreground_launch(
                &mut pane,
                Some("rozi-test-agent"),
                Some(&launch(
                    system_node.to_str().unwrap(),
                    &[wrapper_link.to_str().unwrap(), &script, "--resume"]
                )),
            ),
            (
                Some(wrapper_link.to_string_lossy().into_owned()),
                vec!["--resume".into()]
            ),
            "the script may live beside the resolved wrapper with Node installed elsewhere"
        );
        assert_eq!(
            foreground_launch(
                &mut pane,
                Some("rozi-test-agent"),
                Some(&launch(&editor, &[&wrapper, &script, "--resume"])),
            ),
            (Some(wrapper.clone()), Vec::new()),
            "an unsupported executable must not be parsed as Node"
        );
        assert_eq!(
            foreground_launch(
                &mut pane,
                Some("rozi-test-vi"),
                Some(&launch(&editor, &[&link, "notes.md"])),
            ),
            (Some(editor.clone()), vec!["notes.md".to_string()]),
            "a link runs the executable itself, so its arguments are real"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn foreground_evidence_replaces_a_shell_function_name() {
        let job = ForegroundJob {
            process_group_id: 42,
            processes: vec![ForegroundProcess {
                pid: 42,
                started: None,
                name: "nvim".into(),
                executable: Some("/usr/bin/nvim".into()),
                argv: vec!["nvim".into(), ".".into()],
                agent_hint: None,
            }],
        };

        let evidence = derive_foreground_evidence(Some("n"), Some(&job));
        assert_eq!(evidence.program.as_deref(), Some("nvim"));
        assert_eq!(evidence.programs, ["nvim"]);
        assert_eq!(
            evidence.launch,
            Some(ForegroundLaunch {
                executable: Some("/usr/bin/nvim".into()),
                argv: vec!["nvim".into(), ".".into()],
            })
        );
    }

    /// A job's directory is read when it first holds the terminal and kept for as long as it does,
    /// so a program that changes its own directory later still restores where it was started.
    #[test]
    fn a_foreground_job_keeps_the_directory_it_was_started_in() {
        let mut remembered = None;
        fn start(path: &'static str) -> impl FnOnce(u32) -> Option<std::path::PathBuf> {
            move |_| Some(std::path::PathBuf::from(path))
        }
        let unread = |_| -> Option<std::path::PathBuf> { panic!("a known job is not read again") };

        assert_eq!(
            foreground_launch_cwd(&mut remembered, Some(40), start("/project")).as_deref(),
            Some("/project")
        );
        assert_eq!(
            foreground_launch_cwd(&mut remembered, Some(40), unread).as_deref(),
            Some("/project"),
            "the job moving elsewhere does not move the pane"
        );
        assert_eq!(
            foreground_launch_cwd(&mut remembered, Some(41), start("/next")).as_deref(),
            Some("/next"),
            "another job is read afresh"
        );
        assert_eq!(foreground_launch_cwd(&mut remembered, None, unread), None);
        assert_eq!(remembered, None, "back at the prompt, the job is forgotten");
        assert_eq!(
            foreground_launch_cwd(&mut remembered, Some(41), |_| None),
            None
        );
        assert_eq!(
            remembered, None,
            "a failed read is tried again on the next poll"
        );
    }

    /// The same rule against a real process: a job started in one directory that then moves to
    /// another keeps the pane, and so its snapshot, in the first.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_job_that_changes_directory_keeps_the_pane_where_it_started() {
        let root = tempfile::tempdir().expect("temp dir");
        let started = std::fs::canonicalize(root.path()).expect("resolve root");
        let moved = started.join("moved");
        std::fs::create_dir(&moved).expect("create moved dir");
        // `set -m` gives the job its own process group in the foreground, as an interactive shell
        // does. `exec` keeps the job the same process after it changes directory.
        let pty = TerminalPty::spawn(
            tui_lipan::TerminalPtyConfig::new("/bin/sh")
                .arg("-c")
                .arg(format!(
                    "set -m; cd '{}' && sh -c 'sleep 0.6; cd moved && exec sleep 5'",
                    started.display()
                )),
            |_| {},
        )
        .expect("spawn foreground job");
        let inspector = crate::platform::process::linux::LinuxProcessInspector;
        let mut pane = make_pane();
        pane.pty = Some(pty.into());
        let job = |pane: &ServerPane| inspector.shell_job(pane.pty.as_ref().unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while job(&pane).is_none() {
            assert!(Instant::now() < deadline, "the job never held the terminal");
            std::thread::sleep(Duration::from_millis(10));
        }
        let first =
            compute_runtime_state(&mut pane, &inspector, None, &mut LazyProcessScan::default());
        assert_eq!(first.cwd.as_deref(), started.to_str());

        let group = job(&pane).expect("job still running");
        while inspector.process_cwd(group).as_deref() != Some(moved.as_path()) {
            assert!(Instant::now() < deadline, "the job never changed directory");
            std::thread::sleep(Duration::from_millis(10));
        }
        pane.runtime = first;
        let later =
            compute_runtime_state(&mut pane, &inspector, None, &mut LazyProcessScan::default());
        assert_eq!(later.cwd.as_deref(), started.to_str());
        assert_eq!(later.cwd_source, PaneCwdSource::ProcessInspector);
    }

    /// Devin CLI writes prompt and command-finished marks around its turns. A pane whose terminal
    /// a program other than a shell holds is not at a prompt, whatever the marks say; one whose
    /// shell holds it is.
    #[cfg(target_os = "linux")]
    #[test]
    fn prompt_marks_from_a_program_other_than_a_shell_do_not_end_it() {
        fn read_pane(pane: &mut ServerPane, script: &str) -> PaneRuntimeState {
            let pty = TerminalPty::spawn(
                tui_lipan::TerminalPtyConfig::new("/bin/sh")
                    .arg("-c")
                    .arg(script),
                |_| {},
            )
            .expect("spawn foreground process");
            std::thread::sleep(Duration::from_millis(200));
            pane.pty = Some(pty.into());
            pane.terminal
                .process_bytes(b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07\x1b]133;D;0\x07");
            compute_runtime_state(
                pane,
                &crate::platform::process::linux::LinuxProcessInspector,
                None,
                &mut LazyProcessScan::default(),
            )
        }

        let program = read_pane(&mut make_pane(), "exec sleep 5");
        assert_eq!(program.command_phase, PaneCommandPhase::Executing);
        assert_eq!(program.foreground_program.as_deref(), Some("sleep"));
        assert_eq!(
            program.last_exit_status, None,
            "its exit status is not a command's"
        );

        // A shell holds the terminal, so its marks stand, until it `exec`s another program under the
        // same process and group, as `exec devin` does.
        let inspector = crate::platform::process::linux::LinuxProcessInspector;
        let mut pane = make_pane();
        let mut runtime = read_pane(&mut pane, "sleep 0.6; exec sleep 5");
        assert_eq!(
            runtime.command_phase,
            PaneCommandPhase::Completed {
                exit_status: Some(0)
            }
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while inspector
            .foreground_process(pane.pty.as_ref().unwrap())
            .is_none_or(|leader| leader.name != "sleep")
        {
            assert!(Instant::now() < deadline, "the shell never became sleep");
            std::thread::sleep(Duration::from_millis(10));
        }
        for mark in [&b"\x1b]133;C\x07"[..], b"\x1b]133;D;0\x07"] {
            pane.runtime = runtime;
            pane.terminal.process_bytes(mark);
            runtime =
                compute_runtime_state(&mut pane, &inspector, None, &mut LazyProcessScan::default());
        }
        assert_eq!(runtime.command_phase, PaneCommandPhase::Executing);
    }

    /// The same program with the same progress is work or a program in use, depending on how it
    /// reads the keyboard.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_reading_lines_is_listed_as_the_panes_command() {
        let inspector = crate::platform::process::linux::LinuxProcessInspector;
        let listed = |setup: &str| {
            let mut pane = make_pane();
            pane.pty = Some(
                TerminalPty::spawn(
                    tui_lipan::TerminalPtyConfig::new("/bin/sh")
                        .arg("-c")
                        .arg(format!("{setup} exec tail -f /dev/null 'a b'")),
                    |_| {},
                )
                .expect("spawn foreground process")
                .into(),
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            while inspector
                .foreground_process(pane.pty.as_ref().unwrap())
                .is_none_or(|leader| leader.name != "tail")
            {
                assert!(Instant::now() < deadline, "the shell never became tail");
                std::thread::sleep(Duration::from_millis(10));
            }
            pane.terminal.process_bytes(b"\x1b]9;4;1;40\x07");
            compute_runtime_state(&mut pane, &inspector, None, &mut LazyProcessScan::default())
                .command
        };
        let command = listed("").expect("a program reading lines is listed");
        assert_eq!(command.line, "tail -f /dev/null 'a b'");
        assert_eq!(command.progress.unwrap().percent, Some(40));
        assert_eq!(listed("stty -icanon;"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_process_inspection_replaces_a_shell_function_hint() {
        let pty = TerminalPty::spawn(
            tui_lipan::TerminalPtyConfig::new("/bin/sh")
                .arg("-c")
                .arg("exec sleep 5"),
            |_| {},
        )
        .expect("spawn foreground process");
        std::thread::sleep(Duration::from_millis(200));

        let mut pane = make_pane();
        pane.pty = Some(pty.into());
        pane.terminal.process_bytes(b"\x1b]133;C;rozi_exe=n\x07");
        let mut first_scan = LazyProcessScan::default();
        let state = compute_runtime_state(
            &mut pane,
            &crate::platform::process::linux::LinuxProcessInspector,
            Some(&catalog()),
            &mut first_scan,
        );

        assert!(first_scan.captured());
        assert_eq!(state.foreground_program.as_deref(), Some("sleep"));
        assert_eq!(state.foreground_programs.as_ref(), ["sleep"]);

        pane.runtime = state;
        let mut next_scan = LazyProcessScan::default();
        let _ = compute_runtime_state(
            &mut pane,
            &crate::platform::process::linux::LinuxProcessInspector,
            Some(&catalog()),
            &mut next_scan,
        );
        assert!(
            !next_scan.captured(),
            "the cached process group must serve unchanged fast polls"
        );

        // An ordinary stale refresh must leave the session pump free to forward input.
        let mut server = SessionServer::new_named("process-scan");
        let stale = Instant::now() - AGENT_DETECT_REFRESH;
        pane.agent.detected_at = Some(stale);
        server.panes.insert(1, pane);
        server.last_runtime_poll = Instant::now() - RUNTIME_POLL_INTERVAL;
        server.poll_pane_runtime();
        assert_eq!(server.panes[&1].agent.detected_at, Some(stale));
        let table = server
            .pending_process_scan
            .take()
            .expect("deferred refresh")
            .recv_timeout(Duration::from_secs(3))
            .expect("process table");
        assert!(table.captured());

        // Hold the result across another poll. It must not queue a second scan or block.
        let (send, receive) = mpsc::channel();
        server.pending_process_scan = Some(receive);
        server.last_runtime_poll = Instant::now() - RUNTIME_POLL_INTERVAL;
        server.poll_pane_runtime();
        assert_eq!(server.panes[&1].agent.detected_at, Some(stale));
        send.send(table).unwrap();
        server.last_runtime_poll = Instant::now();
        server.poll_pane_runtime();
        assert!(server.pending_process_scan.is_none());
        let pane = &server.panes[&1];
        assert!(pane.agent.detected_at.is_some_and(|at| at > stale));
        assert_eq!(pane.runtime.foreground_program.as_deref(), Some("sleep"));

        // A failed worker (or thread creation) cannot strand discovery indefinitely.
        server.panes.get_mut(&1).unwrap().agent.detected_at = Some(stale);
        server.pending_process_scan = Some(mpsc::channel().1);
        server.poll_pane_runtime();
        assert!(server.pending_process_scan.is_none());
        assert!(
            server.panes[&1]
                .agent
                .detected_at
                .is_some_and(|at| at > stale)
        );
    }

    #[test]
    fn interpreted_program_keeps_its_shell_reported_name() {
        let job = ForegroundJob {
            process_group_id: 42,
            processes: vec![ForegroundProcess {
                pid: 42,
                started: None,
                name: "python3".into(),
                executable: Some("/usr/bin/python3".into()),
                argv: vec!["python3".into(), "/opt/bin/agent".into(), "--go".into()],
                agent_hint: None,
            }],
        };

        let evidence = derive_foreground_evidence(Some("agent"), Some(&job));
        assert_eq!(evidence.program.as_deref(), Some("agent"));
        assert_eq!(evidence.programs, ["python3", "agent"]);
    }

    #[test]
    fn process_set_preserves_a_wrapped_editor_member() {
        let job = ForegroundJob {
            process_group_id: 40,
            processes: vec![
                ForegroundProcess {
                    pid: 40,
                    started: None,
                    name: "npm".into(),
                    executable: Some("/usr/bin/npm".into()),
                    argv: vec!["npm".into(), "exec".into(), "nvim".into()],
                    agent_hint: None,
                },
                ForegroundProcess {
                    pid: 41,
                    started: None,
                    name: "nvim".into(),
                    executable: Some("/usr/bin/nvim".into()),
                    argv: vec!["nvim".into(), ".".into()],
                    agent_hint: None,
                },
            ],
        };

        let evidence = derive_foreground_evidence(Some("npm"), Some(&job));
        assert_eq!(evidence.program.as_deref(), Some("npm"));
        assert_eq!(evidence.programs, ["npm", "nvim"]);
    }

    #[test]
    fn missing_group_leader_still_exposes_remaining_members() {
        let job = ForegroundJob {
            process_group_id: 40,
            processes: vec![ForegroundProcess {
                pid: 41,
                started: None,
                name: "nvim".into(),
                executable: Some("/usr/bin/nvim".into()),
                argv: vec!["nvim".into()],
                agent_hint: None,
            }],
        };

        let evidence = derive_foreground_evidence(None, Some(&job));
        assert_eq!(evidence.program.as_deref(), Some("nvim"));
        assert_eq!(evidence.programs, ["nvim"]);
    }

    #[test]
    fn platforms_without_argv_keep_shell_identity_but_expose_observed_processes() {
        let job = ForegroundJob {
            process_group_id: 42,
            processes: vec![ForegroundProcess {
                pid: 42,
                started: None,
                name: "python3".into(),
                executable: Some("/usr/bin/python3".into()),
                argv: Vec::new(),
                agent_hint: None,
            }],
        };

        let evidence = derive_foreground_evidence(Some("agent"), Some(&job));
        assert_eq!(evidence.program.as_deref(), Some("agent"));
        assert_eq!(evidence.programs, ["python3", "agent"]);
        assert_eq!(evidence.launch, None);
    }

    /// The path only travels when it is the same program the pane reports; a wrapper or a shell
    /// function leaves the inspector pointing at something else entirely, and replaying *that*
    /// would start a program the user never ran.
    #[test]
    fn an_inspected_path_is_only_trusted_for_the_reported_program() {
        assert!(same_program(
            "opencode-tui",
            std::path::Path::new("/build/target/release/opencode-tui")
        ));
        assert!(
            same_program("Opencode-TUI", std::path::Path::new("/opt/opencode-tui")),
            "spelling differences must not make one program look like two"
        );
        assert!(!same_program(
            "opencode-tui",
            std::path::Path::new("/usr/bin/bash")
        ));
    }

    /// A run's clock starts when the pane says the run started, not when the process sweep next
    /// gets around to looking — so the state read runs every poll, off the screen alone, while the
    /// sweep that named the agent stays on its own slower cadence.
    #[test]
    fn a_run_starting_between_sweeps_is_seen_on_the_next_poll() {
        let mut pane = make_pane();
        let mut scan = LazyProcessScan::default();
        let state = |pane: &ServerPane| {
            pane.runtime
                .detected_agent
                .as_ref()
                .map(|agent| agent.state)
        };

        pane.terminal
            .process_bytes(b"\x1b]133;C;rozi_exe=claude\x07waiting for you\r\n");
        pane.runtime =
            compute_runtime_state(&mut pane, &StubInspector, Some(&catalog()), &mut scan);
        let swept = pane
            .agent
            .detected_at
            .expect("the first poll names the agent");
        assert_eq!(
            state(&pane),
            Some(crate::session::protocol::DetectedAgentState::Idle),
            "a pane drawing no run evidence is idle"
        );

        pane.terminal.process_bytes(b"esc to interrupt\r\n");
        pane.runtime =
            compute_runtime_state(&mut pane, &StubInspector, Some(&catalog()), &mut scan);
        assert_eq!(
            pane.agent.detected_at,
            Some(swept),
            "reading the screen must not cost another process sweep"
        );
        assert_eq!(
            state(&pane),
            Some(crate::session::protocol::DetectedAgentState::Working),
            "the screen already says the run started"
        );
    }

    /// Naming the agent walks every process on the host, so a poll where nothing changed must skip
    /// it — that walk, repeated per pane at the poll rate, was ~2% of a core per idle pane.
    ///
    /// `AgentScratch::detected_at` only advances when the sweep actually runs, so it is the
    /// observable for the gate. (Asserting on `LazyProcessScan::captured` would pass vacuously
    /// here: the test pane has no PTY, so the walk is unreachable either way.)
    #[test]
    fn an_unchanged_pane_skips_detection() {
        let mut pane = make_pane();
        let mut scan = LazyProcessScan::default();

        // First pass has no cached probe, so detection must run.
        pane.runtime =
            compute_runtime_state(&mut pane, &StubInspector, Some(&catalog()), &mut scan);
        let first = pane.agent.detected_at.expect("first poll must detect");

        // Foreground program and command phase unchanged: detection must be skipped.
        pane.runtime =
            compute_runtime_state(&mut pane, &StubInspector, Some(&catalog()), &mut scan);
        assert_eq!(
            pane.agent.detected_at,
            Some(first),
            "an unchanged pane must not re-run detection"
        );

        // A new foreground program is a real change and must detect again.
        pane.runtime.foreground_program = Some("claude".to_string());
        pane.agent.probe = Some(AgentProbe {
            foreground_program: Some("claude".to_string()),
            command_phase: pane.runtime.command_phase,
        });
        pane.agent.probe = None;
        pane.runtime =
            compute_runtime_state(&mut pane, &StubInspector, Some(&catalog()), &mut scan);
        assert_ne!(
            pane.agent.detected_at,
            Some(first),
            "a changed foreground must re-run detection"
        );
    }

    /// The walk is captured once per cycle and reused, so cost stops scaling with pane count.
    #[test]
    fn panes_in_one_cycle_share_a_single_process_table_walk() {
        let mut scan = LazyProcessScan::default();
        assert!(!scan.captured(), "capture must be lazy");

        let first = scan.get() as *const _;
        let second = scan.get() as *const _;
        assert!(scan.captured());
        assert_eq!(
            first, second,
            "every pane in a cycle must read the same captured walk"
        );
    }

    /// Which program is a shell is judged here, on the host running the pane: a custom shell it
    /// was launched with counts, though no client's configuration would name it.
    #[test]
    fn the_pane_launch_shell_is_judged_a_shell_on_its_own_host() {
        let mut pane = make_pane();
        pane.shell = vec!["/opt/bin/xonsh".into(), "-i".into()];
        let mut foreground = |program: &str| {
            pane.terminal
                .process_bytes(format!("\x1b]133;C;rozi_exe={program}\x07").as_bytes());
            compute_runtime_state(
                &mut pane,
                &StubInspector,
                None,
                &mut LazyProcessScan::default(),
            )
        };

        let shell = foreground("xonsh");
        assert_eq!(shell.foreground_program.as_deref(), Some("xonsh"));
        assert!(shell.foreground_shell, "the pane's own launch shell");
        assert!(foreground("zsh").foreground_shell, "a common shell");
        assert!(
            foreground("ZSH.EXE").foreground_shell,
            "a Windows name for one"
        );
        assert!(
            !foreground("cargo").foreground_shell,
            "a program the shell runs"
        );
    }

    #[test]
    fn falls_back_to_launch_cwd_with_no_pty_and_no_shell_report() {
        let mut pane = make_pane();
        let state = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(state.cwd, Some("/launch/dir".to_string()));
        assert_eq!(state.cwd_source, PaneCwdSource::LaunchDirectory);
        assert_eq!(state.cwd_host, None);
        assert_eq!(state.sequence, 1);
    }

    /// The `OSC 7` URI path for a directory, and the cwd it must normalize to on this platform.
    ///
    /// A POSIX absolute path is not a usable Windows directory - it is relative to the current
    /// drive - so the two platforms need different spellings rather than a shared one. The URI
    /// keeps its leading separator in both cases, which is what a shell actually emits.
    #[cfg(windows)]
    fn osc7_dir(name: &str) -> (String, String) {
        (
            format!("/C:/{name}"),
            format!(r"C:\{}", name.replace('/', r"\")),
        )
    }
    #[cfg(not(windows))]
    fn osc7_dir(name: &str) -> (String, String) {
        (format!("/{name}"), format!("/{name}"))
    }

    #[test]
    fn a_local_osc7_report_wins_over_launch_cwd() {
        let (uri_path, expected) = osc7_dir("reported/dir");
        let mut pane = make_pane();
        pane.screen_mut()
            .process_bytes(format!("\x1b]7;file://localhost{uri_path}\x1b\\").as_bytes());
        let state = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(state.cwd, Some(expected));
        assert_eq!(state.cwd_source, PaneCwdSource::ShellReport);
        assert_eq!(state.cwd_host, None);
    }

    #[test]
    fn a_remote_osc7_report_is_displayable_but_flagged_with_a_host() {
        let (uri_path, expected) = osc7_dir("remote/dir");
        let mut pane = make_pane();
        pane.screen_mut()
            .process_bytes(format!("\x1b]7;file://otherhost.example{uri_path}\x1b\\").as_bytes());
        let state = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(state.cwd, Some(expected));
        assert_eq!(state.cwd_host, Some("otherhost.example".to_string()));
        assert_eq!(state.cwd_source, PaneCwdSource::ShellReport);
    }

    #[test]
    fn a_non_absolute_osc7_report_falls_through_to_launch_cwd() {
        let mut pane = make_pane();
        pane.screen_mut()
            .process_bytes(b"\x1b]7;file://localhost/relative%2fpath\x1b\\");
        // Force the report path itself to be non-absolute by using a bare relative form: OSC 7
        // URIs are always absolute per spec, so exercise the fallthrough via a directly
        // constructed report instead of a crafted escape sequence.
        let (cwd, host, source) = resolve_cwd(
            &mut pane,
            Some(&TerminalWorkingDirectory {
                host: None,
                path: std::sync::Arc::from(b"relative/path".as_slice()),
                source: TerminalWorkingDirectorySource::Osc7,
            }),
            &StubInspector,
        );
        assert_eq!(cwd, Some("/launch/dir".to_string()));
        assert_eq!(host, None);
        assert_eq!(source, PaneCwdSource::LaunchDirectory);
    }

    #[test]
    fn recompute_preserves_status_and_only_bumps_for_other_runtime_changes() {
        let mut pane = make_pane();
        pane.runtime.status = Some(PaneStatus {
            value: "working".into(),
            reason: Some("tests".into()),
            set_at: 123,
        });
        pane.runtime.sequence = 7;

        let changed = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(changed.status, pane.runtime.status);
        assert_eq!(changed.sequence, 8);

        pane.runtime = changed.clone();
        let unchanged = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(unchanged, changed);
        assert_eq!(unchanged.sequence, 8);
    }

    #[test]
    fn completed_command_phase_sticks_the_exit_status() {
        let mut pane = make_pane();
        pane.screen_mut().process_bytes(b"\x1b]133;D;7\x1b\\");
        let state = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(
            state.command_phase,
            PaneCommandPhase::Completed {
                exit_status: Some(7)
            }
        );
        assert_eq!(state.last_exit_status, Some(7));

        pane.runtime = state;
        pane.screen_mut().process_bytes(b"\x1b]133;A\x1b\\");
        let next = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(next.command_phase, PaneCommandPhase::Prompt);
        assert_eq!(next.last_exit_status, Some(7));
    }

    #[test]
    fn agent_detection_uses_configured_hint_and_is_preserved_between_polls() {
        let mut pane = make_pane();
        pane.env.push(("ROZI_AGENT".into(), "opencode".into()));
        pane.agent.adopting = true;
        pane.screen_mut().process_bytes(b"esc to interrupt");

        let detected = compute_runtime_state(
            &mut pane,
            &StubInspector,
            Some(&catalog()),
            &mut LazyProcessScan::default(),
        );
        assert_eq!(
            detected.detected_agent,
            Some(crate::session::protocol::DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new("opencode", "OpenCode").into(),
                state: crate::session::protocol::DetectedAgentState::Working,
            })
        );

        pane.runtime = detected.clone();
        pane.env.clear();
        let event_update = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(event_update.detected_agent, detected.detected_agent);
        assert_eq!(event_update.sequence, detected.sequence);
    }

    /// The server detects whatever catalog it was given, not a fixed list. This is the whole
    /// point of the declarative format reaching `ServerSettings`.
    #[test]
    fn a_config_declared_agent_is_detected_like_a_builtin() {
        let mut warnings = Vec::new();
        let definitions = crate::agent_detection::build_definitions(
            toml::from_str::<toml::Table>(
                r#"
                [[agents]]
                id = "mycoolagent"
                label = "My Cool Agent"
                match = { names = ["mca"] }

                [[agents.states]]
                state = "working"
                scope = "footer"
                screen = { any_of = ["thinking…"] }
                "#,
            )
            .expect("parses")
            .remove("agents")
            .expect("agents array")
            .try_into::<Vec<crate::agent_detection::AgentSpec>>()
            .expect("specs parse"),
            crate::agent_detection::AgentOrigin::Config,
            &[],
            &mut warnings,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let declared = crate::agent_detection::AgentCatalog::with_definitions(definitions);

        let mut pane = make_pane();
        pane.env.push(("ROZI_AGENT".into(), "mca".into()));
        pane.agent.adopting = true;
        pane.screen_mut().process_bytes("  thinking…".as_bytes());
        let detected = compute_runtime_state(
            &mut pane,
            &StubInspector,
            Some(&declared),
            &mut LazyProcessScan::default(),
        );
        assert_eq!(
            detected.detected_agent,
            Some(DetectedAgent {
                blocker: None,
                agent:
                    crate::session::protocol::AgentIdentity::new("mycoolagent", "My Cool Agent",)
                        .into(),
                state: crate::session::protocol::DetectedAgentState::Working,
            })
        );

        // The same pane read through the built-in catalog alone is not an agent at all.
        let mut pane = make_pane();
        pane.env.push(("ROZI_AGENT".into(), "mca".into()));
        pane.screen_mut().process_bytes("  thinking…".as_bytes());
        let unknown = compute_runtime_state(
            &mut pane,
            &StubInspector,
            Some(&catalog()),
            &mut LazyProcessScan::default(),
        );
        assert_eq!(unknown.detected_agent, None);
    }

    #[test]
    fn inferred_agent_run_start_survives_block_and_resume() {
        let mut pane = make_pane();
        pane.runtime.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("opencode", "OpenCode").into(),
            state: crate::session::protocol::DetectedAgentState::Working,
        });

        let working = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        let started = working
            .work_started_at
            .expect("inferred working state starts a run");
        pane.runtime = working;
        pane.runtime.detected_agent.as_mut().unwrap().state =
            crate::session::protocol::DetectedAgentState::Blocked;

        let blocked = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(blocked.work_started_at, Some(started));
        pane.runtime = blocked;
        pane.runtime.detected_agent.as_mut().unwrap().state =
            crate::session::protocol::DetectedAgentState::Working;

        let resumed = compute_runtime_state(
            &mut pane,
            &StubInspector,
            None,
            &mut LazyProcessScan::default(),
        );
        assert_eq!(resumed.work_started_at, Some(started));
    }

    /// The reported bug: OpenCode draws its progress bar and interrupt hint only for the session
    /// in view, so opening a subagent erases every signal while the parent run continues. Silence
    /// must reuse the held state rather than reading as a finished run.
    #[test]
    fn an_observation_with_no_evidence_holds_the_previous_state() {
        use crate::agent_detection::AgentObservation;
        use crate::session::protocol::{AgentIdentity, DetectedAgentState};

        let start = Instant::now();
        let mut hold = None;
        let working = AgentObservation {
            blocker: None,
            usage_limit: None,
            agent: AgentIdentity::new("opencode", "OpenCode").into(),
            state: Some(DetectedAgentState::Working),
        };
        let silent = AgentObservation {
            blocker: None,
            usage_limit: None,
            agent: AgentIdentity::new("opencode", "OpenCode").into(),
            state: None,
        };

        let resolved = resolve_detected_agent(Some(working), &mut hold, start)
            .expect("a recognized agent always resolves to some state");
        assert_eq!(resolved.state, DetectedAgentState::Working);

        // Inside the cap, and far enough in that a naive per-poll refresh would be visible.
        let held = resolve_detected_agent(
            Some(silent.clone()),
            &mut hold,
            start + AGENT_HOLD_MAX - Duration::from_secs(1),
        )
        .expect("the agent is still recognized");
        assert_eq!(
            held.state,
            DetectedAgentState::Working,
            "a view that cannot report on the run must not end it"
        );

        // Past the cap the hold is abandoned rather than pinning `working` forever.
        let expired = resolve_detected_agent(Some(silent), &mut hold, start + AGENT_HOLD_MAX)
            .expect("the agent is still recognized");
        assert_eq!(expired.state, DetectedAgentState::Idle);
        assert!(hold.is_none(), "an expired hold is dropped, not renewed");

        let observe = |state| AgentObservation {
            blocker: None,
            usage_limit: None,
            agent: AgentIdentity::new("opencode", "OpenCode").into(),
            state,
        };

        // Returning to the composer is evidence, not silence, so the hold must not delay the
        // finish by anything like `AGENT_HOLD_MAX`.
        let mut hold = None;
        resolve_detected_agent(
            Some(observe(Some(DetectedAgentState::Working))),
            &mut hold,
            start,
        );
        let idle = resolve_detected_agent(
            Some(observe(Some(DetectedAgentState::Idle))),
            &mut hold,
            start + Duration::from_secs(1),
        )
        .expect("the agent is still recognized");
        assert_eq!(idle.state, DetectedAgentState::Idle);

        // Losing the agent altogether drops the hold.
        let mut hold = None;
        resolve_detected_agent(
            Some(observe(Some(DetectedAgentState::Working))),
            &mut hold,
            start,
        );
        assert!(resolve_detected_agent(None, &mut hold, start).is_none());
        assert!(
            hold.is_none(),
            "a pane with no agent must not keep one held"
        );
    }

    /// One launch through the runtime pass and run counting, as a poll drives them. The settle
    /// grace is wall-clock time, so each step drops what it was holding.
    struct LaunchRig {
        pane: ServerPane,
        scan: LazyProcessScan,
    }

    impl LaunchRig {
        /// A freshly launched Pi, named by its hint like a launch from a shell.
        fn new() -> Self {
            let mut pane = make_pane();
            pane.env.push(("ROZI_AGENT".into(), "pi".into()));
            let mut rig = Self {
                pane,
                scan: LazyProcessScan::default(),
            };
            rig.screen("\x1b[2J\x1b[H");
            assert!(rig.pane.agent.launch.is_some(), "the hint named a launch");
            rig
        }

        fn screen(&mut self, bytes: &str) -> Option<crate::session::protocol::DetectedAgentState> {
            self.pane.terminal.process_bytes(bytes.as_bytes());
            self.pane.agent.settled = None;
            let before = self.pane.agent.agent_states(&self.pane.runtime);
            let next = compute_runtime_state(
                &mut self.pane,
                &StubInspector,
                Some(&catalog()),
                &mut self.scan,
            );
            self.pane.agent.observe(before, &next);
            self.pane.runtime = next;
            self.pane.runtime.detected_agent.as_ref().map(|d| d.state)
        }

        fn completions(&self) -> u64 {
            let pane_ref = protocol::PaneRef {
                session_instance: protocol::SessionInstanceId::for_test("server"),
                pane_id: 1,
                generation: 1,
            };
            self.pane.agent.records(pane_ref)[0].completions
        }
    }

    const LOADING: &str = "\x1b[2J\x1b[H⠋ Loading extensions…\r\n";
    const PROMPT: &str = "\x1b[2J\x1b[H> \r\n";
    const TURN: &str = "\x1b[2J\x1b[H⠦ Working...\r\n";
    const DIALOG: &str = "\x1b[2J\x1b[HWaiting for user input\r\n";

    /// A harness animates the same spinner while it loads as while it works. Read as a run, every
    /// launch was one that finished a moment later: a clock, a finished pulse, a notification.
    #[test]
    fn a_loading_spinner_at_launch_is_shown_but_is_not_a_run() {
        use crate::session::protocol::DetectedAgentState::{Idle, Working};

        let mut rig = LaunchRig::new();
        assert_eq!(
            rig.screen("\x1b[2J\x1b[H"),
            Some(Working),
            "a blank first frame is loading, not the agent ready"
        );
        assert_eq!(
            rig.screen(LOADING),
            Some(Working),
            "the state is what it is"
        );
        assert_eq!(rig.pane.runtime.work_started_at, None, "but no clock runs");
        assert_eq!(rig.screen(PROMPT), Some(Idle));
        assert_eq!(rig.completions(), 0);
        assert!(
            rig.pane.agent.launch.is_none(),
            "the prompt is the agent ready"
        );

        // However long the loading took, the next work is a run.
        rig.screen(TURN);
        assert!(rig.pane.runtime.work_started_at.is_some());
        rig.screen(PROMPT);
        assert_eq!(rig.completions(), 1);
    }

    /// The user submits a prompt while the loading spinner is still up. Nothing on screen changes,
    /// so the run starts from the submission, not from a state transition.
    #[test]
    fn a_prompt_submitted_during_loading_is_a_run() {
        let mut rig = LaunchRig::new();
        rig.screen(LOADING);
        rig.pane.agent.start_run();
        rig.screen("");
        assert!(
            rig.pane.runtime.work_started_at.is_some(),
            "the clock starts"
        );
        rig.screen(TURN);
        rig.screen(PROMPT);
        assert_eq!(rig.completions(), 1);
    }

    /// A trust prompt partway through loading is not the agent ready: the loading after it is
    /// still loading, and the prompt at the end finishes nothing.
    #[test]
    fn a_dialog_at_launch_is_shown_and_the_launch_goes_on() {
        use crate::session::protocol::DetectedAgentState::Blocked;

        let mut rig = LaunchRig::new();
        rig.screen(LOADING);
        assert_eq!(rig.screen(DIALOG), Some(Blocked));
        assert!(rig.pane.agent.launch.is_some());
        rig.screen(LOADING);
        rig.screen(PROMPT);
        assert_eq!(rig.completions(), 0);
    }

    /// Answering a launch's trust prompt with Enter submits a line, but gives the agent no work.
    /// What the line answers is the screen at that moment: the last poll can be a frame behind it,
    /// and the settled state keeps a dialog up after it closes.
    #[test]
    fn a_line_starts_a_run_unless_it_answers_a_dialog() {
        let mut rig = LaunchRig::new();
        let catalog = catalog();
        rig.screen(LOADING);

        // The dialog is drawn after the last poll, under a report that the agent is working, as
        // Codex's report reads under its choosers.
        rig.pane.runtime.integration = Some(Box::new(protocol::AgentIntegrationReport {
            integration: PROGRAM_STATUS_INTEGRATION.into(),
            identity: crate::session::protocol::AgentIdentity::new("pi", "Pi"),
            reference: protocol::AgentRef {
                pane: protocol::PaneRef {
                    session_instance: protocol::SessionInstanceId::for_test("server"),
                    pane_id: 1,
                    generation: 1,
                },
                slot: None,
                incarnation: 1,
            },
            state: protocol::AgentState::Working,
            reason: None,
            native_session: None,
            unless_quiet: None,
            seq: 1,
            reported_at_unix_ms: 0,
        }));
        rig.pane.terminal.process_bytes(DIALOG.as_bytes());
        note_pane_input(&mut rig.pane, &catalog, b"typing");
        note_pane_input(&mut rig.pane, &catalog, b"\r");
        assert!(
            rig.pane.agent.launch.is_some(),
            "the line answered the dialog"
        );
        note_pane_input(&mut rig.pane, &catalog, b"fix the tests\r");
        assert!(
            rig.pane.agent.launch.is_none(),
            "the next line, before a redraw, is a prompt"
        );

        // A dialog closed since the last poll, which still settles on it.
        let mut rig = LaunchRig::new();
        rig.screen(DIALOG);
        rig.pane.terminal.process_bytes(PROMPT.as_bytes());
        note_pane_input(&mut rig.pane, &catalog, b"fix the tests\r");
        assert!(rig.pane.agent.launch.is_none());
    }

    /// A background conversation a publisher lists is its word about a real turn, whatever the
    /// pane's own launch is still loading - and says nothing about that loading.
    #[test]
    fn a_published_conversation_finishes_its_runs_during_a_launch() {
        let mut rig = LaunchRig::new();
        let row = |status: &str| crate::session::protocol::PublishedRow {
            id: "conversation".into(),
            title: String::new(),
            status: status.into(),
            reason: None,
            active: false,
            publisher: "1/sessions".into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
            live_session: None,
            reported: false,
        };
        rig.screen(LOADING);
        publish_rows_for_test(&mut rig.pane, vec![row("idle")]);
        publish_rows_for_test(&mut rig.pane, vec![row("working")]);
        publish_rows_for_test(&mut rig.pane, vec![row("idle")]);
        let finished = |rig: &LaunchRig, row: bool| -> u64 {
            records(&rig.pane)
                .iter()
                .filter(|record| record.reference.slot.is_some() == row)
                .map(|record| record.completions)
                .sum()
        };
        assert_eq!(finished(&rig, true), 1);

        // The publisher goes away while the agent is still loading: its loading is no run.
        publish_rows_for_test(&mut rig.pane, Vec::new());
        rig.screen(LOADING);
        rig.screen(PROMPT);
        assert_eq!(finished(&rig, false), 0);
    }

    /// Approved, a tool can finish inside the settle grace, so a turn can end from blocked without
    /// being seen working again. Withdrawn there, the row's turn is still the pane's to finish.
    #[test]
    fn a_turn_handed_back_from_blocked_still_finishes() {
        let mut rig = LaunchRig::new();
        rig.pane.agent.launch = None;
        let row = |status: &str| crate::session::protocol::PublishedRow {
            id: "conversation".into(),
            title: String::new(),
            status: status.into(),
            reason: None,
            active: true,
            publisher: "1/sessions".into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
            live_session: None,
            reported: false,
        };
        publish_rows_for_test(&mut rig.pane, vec![row("idle")]);
        publish_rows_for_test(&mut rig.pane, vec![row("working")]);
        publish_rows_for_test(&mut rig.pane, vec![row("blocked")]);
        rig.screen(DIALOG);
        publish_rows_for_test(&mut rig.pane, Vec::new());
        rig.screen(PROMPT);
        assert_eq!(records(&rig.pane)[0].completions, 1);
    }

    /// The publisher goes away mid-turn of the conversation on screen. The pane carries on with
    /// that turn, which is a real run, not the launch's loading come back.
    #[test]
    fn a_turn_the_pane_carries_on_after_its_rows_go_is_a_run() {
        let mut rig = LaunchRig::new();
        let row = |publisher: &str, status: &str, active| crate::session::protocol::PublishedRow {
            id: "conversation".into(),
            title: String::new(),
            status: status.into(),
            reason: None,
            active,
            publisher: publisher.into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
            live_session: None,
            reported: false,
        };
        rig.screen(LOADING);
        publish_rows_for_test(&mut rig.pane, vec![row("3/c", "working", false)]);
        assert!(
            rig.pane.agent.launch.is_some(),
            "a background turn says nothing about the launch"
        );
        // Each publisher marks its own active row; the pane's is the first publisher's.
        publish_rows_for_test(
            &mut rig.pane,
            vec![row("1/a", "idle", true), row("2/b", "working", true)],
        );
        assert!(
            rig.pane.agent.launch.is_some(),
            "nor does a later publisher's active row"
        );
        publish_rows_for_test(&mut rig.pane, vec![row("1/a", "working", true)]);
        publish_rows_for_test(&mut rig.pane, Vec::new());
        rig.screen(TURN);
        rig.screen(PROMPT);
        let finished: u64 = records(&rig.pane)
            .iter()
            .map(|record| record.completions)
            .sum();
        assert_eq!(finished, 1);
    }

    /// `codex "fix the tests"` goes from loading straight into the turn it was given, yet still
    /// watches for a startup prompt until that turn settles so ordinary typing later skips scans.
    #[test]
    fn a_launch_with_a_prompt_is_a_run_from_the_start() {
        let launch = |argv: &[&str]| {
            let mut pane = make_pane();
            let job = ForegroundJob {
                process_group_id: 100,
                processes: vec![ForegroundProcess {
                    pid: 100,
                    started: None,
                    name: "codex".into(),
                    executable: None,
                    argv: argv.iter().map(|arg| (*arg).into()).collect(),
                    agent_hint: None,
                }],
            };
            derive_detected_agent(
                &mut pane,
                Some(&catalog()),
                None,
                Some(&AgentProcessSet::from_foreground_job(&job)),
                true,
            );
            assert!(pane.agent.identity.is_some());
            assert!(may_show_startup_prompt(&pane));
            pane
        };
        let mut prompted = launch(&["codex", "--model", "o3", "fix the tests"]);
        assert!(prompted.agent.launch.is_none());
        assert!(launch(&["codex"]).agent.launch.is_some());
        assert!(
            launch(&["codex", "resume", "019a"]).agent.launch.is_some(),
            "a subcommand"
        );

        // Once the prompted turn runs and settles, ordinary typing no longer scans the screen.
        advance_startup_prompt(
            &mut prompted.agent.startup_prompt,
            Some(crate::session::protocol::AgentState::Working),
        );
        assert!(may_show_startup_prompt(&prompted));
        advance_startup_prompt(
            &mut prompted.agent.startup_prompt,
            Some(crate::session::protocol::AgentState::Idle),
        );
        assert!(!may_show_startup_prompt(&prompted));
    }

    #[test]
    fn submitting_a_line_is_recognized_in_either_keyboard_encoding() {
        assert!(input_submits_line(b"explain this\r"));
        assert!(input_submits_line(b"\x1b[13u"));
        assert!(input_submits_line(b"\x1b[13;1u"));
        assert!(input_submits_line(b"\x1b[13;1:1u"), "a press");
        assert!(input_submits_line(b"\x1b[13;1:2u"), "a repeat");
        assert!(
            !input_submits_line(b"\x1b[13;1:3u"),
            "a release submits nothing"
        );
        assert!(
            !input_submits_line(b"\x1b[13;2~"),
            "a legacy function key sharing the number"
        );
        assert!(!input_submits_line(b"typing ahead"));
        // Line endings inside a paste are the pasted text's, not a submission.
        assert!(!input_submits_line(b"\x1b[200~one\r\ntwo\r\n\x1b[201~"));
        assert!(input_submits_line(b"\x1b[200~one\r\ntwo\x1b[201~\r"));
        assert!(
            !input_submits_line(b"\x1b[I"),
            "a focus report is not input"
        );
        assert!(
            !input_submits_line(b"\x1b[<0;13;5M"),
            "nor is a mouse click"
        );
    }

    fn agent_job(group: u32, processes: &[(u32, &str)]) -> ForegroundJob {
        ForegroundJob {
            process_group_id: group,
            processes: processes
                .iter()
                .map(|&(pid, name)| ForegroundProcess {
                    pid,
                    started: None,
                    name: name.into(),
                    executable: None,
                    argv: vec![name.into()],
                    agent_hint: None,
                })
                .collect(),
        }
    }

    /// Detect against `job` the way a refreshing sweep does, and say whether a launch is open.
    fn sweep(pane: &mut ServerPane, job: &ForegroundJob) -> bool {
        derive_detected_agent(
            pane,
            Some(&catalog()),
            None,
            Some(&AgentProcessSet::from_foreground_job(job)),
            true,
        );
        pane.agent.launch.is_some()
    }

    /// A publisher notices its agent leaving only at its next poll, after the one sweep that saw
    /// the process go. The withdrawn rows must not hand the pane back to the agent.
    #[test]
    fn an_agent_that_exits_under_published_rows_is_gone_when_they_are_withdrawn() {
        let mut pane = make_pane();
        sweep(&mut pane, &agent_job(100, &[(100, "pi")]));
        pane.runtime.detected_agent =
            derive_detected_agent(&mut pane, Some(&catalog()), None, None, false);
        assert!(pane.runtime.detected_agent.is_some());
        pane.runtime
            .rows
            .push(crate::session::protocol::PublishedRow {
                id: "conversation".into(),
                title: String::new(),
                status: "idle".into(),
                reason: None,
                active: true,
                publisher: "1/sessions".into(),
                kind: crate::session::protocol::PublisherKind::Agent,
                work_started_at: None,
                cwd: None,
                project: None,
                native_session: None,
                live_session: None,
                reported: false,
            });

        // The exit: the sweep sees a shell at its prompt, and is the last one to run.
        derive_detected_agent(&mut pane, Some(&catalog()), None, None, true);
        pane.runtime.rows.clear();

        assert_eq!(
            derive_detected_agent(&mut pane, Some(&catalog()), None, None, false),
            None
        );
    }

    /// Published conversation rows keep ownership of agent state, while the visible screen still
    /// supplies blocker details for the active row only.
    #[test]
    fn published_rows_keep_screen_blocker_on_the_active_row() {
        let mut pane = make_pane();
        let catalog = crate::agent_detection::AgentCatalog::builtin();
        derive_detected_agent(
            &mut pane,
            Some(&catalog),
            None,
            Some(&AgentProcessSet::from_foreground_job(&agent_job(
                100,
                &[(100, "claude")],
            ))),
            true,
        );
        pane.runtime.detected_agent =
            derive_detected_agent(&mut pane, Some(&catalog), None, None, false);
        pane.terminal.process_bytes(
            "────────────────\r\n⚠ Usage limit reached · limit resets 2pm\r\n".as_bytes(),
        );
        let row = |id: &str, status: &str, active: bool| protocol::PublishedRow {
            id: id.into(),
            title: id.into(),
            status: status.into(),
            reason: None,
            active,
            publisher: "1/sessions".into(),
            kind: protocol::PublisherKind::Agent,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: None,
            live_session: None,
            reported: false,
        };
        replace_pane_rows(
            &mut pane,
            vec![
                row("active-conv", "idle", true),
                row("bg-conv", "working", false),
            ],
        );

        let detected = derive_detected_agent(&mut pane, Some(&catalog), None, None, false)
            .expect("claude stays detected under published rows");
        assert_eq!(detected.state, protocol::DetectedAgentState::Working);
        let expected = protocol::AgentBlocker {
            kind: "usage-limit".into(),
            reset: Some("2pm".into()),
        };
        assert_eq!(detected.blocker.as_deref(), Some(&expected));
        pane.runtime.detected_agent = Some(detected);

        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 1,
            generation: 1,
        };
        let runtimes =
            protocol::effective_agent_runtimes(&pane.runtime, &pane.agent.records(pane_ref));
        assert_eq!(runtimes.len(), 2);
        assert_eq!(runtimes[0].state, protocol::AgentState::Idle);
        assert_eq!(runtimes[0].blocker.as_deref(), Some(&expected));
        assert_eq!(
            runtimes[0].reason.as_deref(),
            Some("Usage limit reached · resets 2pm")
        );
        assert_eq!(runtimes[1].state, protocol::AgentState::Working);
        assert_eq!(runtimes[1].blocker, None);
        assert_eq!(runtimes[1].reason, None);

        let mut server = SessionServer::new_named_with_settings("dev", ServerSettings::default());
        server.panes.insert(1, pane);
        let summaries = server.agent_summaries();
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].blocker.as_deref(), Some(&expected));
        assert_eq!(
            summaries[0].reason.as_deref(),
            Some("Usage limit reached · resets 2pm")
        );
        assert_eq!(summaries[1].blocker, None);
    }

    /// Codex leaves its usage-limit warning above the composer after the limit resets. The screen
    /// never changes, so the cached read has to expire with the reset time rather than hold the
    /// pane at its limit until something redraws.
    #[test]
    fn a_usage_limit_left_on_an_unchanged_screen_lifts_at_its_reset_time() {
        let mut pane = make_pane();
        let catalog = crate::agent_detection::AgentCatalog::builtin();
        sweep(&mut pane, &agent_job(100, &[(100, "codex")]));
        pane.terminal.process_bytes(
            "■ You’ve hit your usage limit. Upgrade to Pro, or try again at 1:55 PM.\r\n\r\n› Ask Codex to do anything\r\n"
                .as_bytes(),
        );
        let read = |pane: &mut ServerPane| {
            derive_detected_agent(pane, Some(&catalog), None, None, false)
                .expect("codex stays detected")
        };
        let limited = read(&mut pane);
        assert_eq!(limited.state, protocol::DetectedAgentState::Blocked);
        assert_eq!(
            limited.blocker.and_then(|blocker| blocker.reset.clone()),
            Some("1:55 PM".into())
        );

        crate::agent_detection::set_test_wall_clock(crate::agent_detection::test_local_time(
            "2026-11-24 14:00",
        ));
        // Past the grace a state leaving `blocked` is held for.
        if let Some((_, since)) = pane.agent.settled.as_mut() {
            *since -= STATE_SETTLE_GRACE;
        }
        let lifted = read(&mut pane);
        assert_eq!(lifted.state, protocol::DetectedAgentState::Idle);
        assert_eq!(lifted.blocker, None);
        // Lifted is final: the same screen is read from the cache again, not re-read every poll.
        let cached = pane.agent.read.as_ref().expect("read cached");
        assert!(cached.holds_for(&cached.screen, &cached.title));

        // A read that still found the limit keeps its deadline even when the reset passes before
        // it is cached, which it now has: without one, that blocked read would never expire.
        let reset = crate::agent_detection::test_local_time("2026-11-24 13:55");
        let blocked_before_reset = crate::agent_detection::AgentObservation {
            agent: protocol::AgentIdentity::new("codex", "Codex").into(),
            state: Some(protocol::DetectedAgentState::Blocked),
            blocker: Some(
                protocol::AgentBlocker {
                    kind: protocol::AgentBlocker::USAGE_LIMIT.into(),
                    reset: Some("1:55 PM".into()),
                }
                .into(),
            ),
            usage_limit: Some(crate::agent_detection::UsageLimitNotice {
                sighting: crate::agent_detection::UsageLimitSighting {
                    reset: Some("1:55 PM".into()),
                    seen: crate::agent_detection::test_local_time("2026-11-24 09:30"),
                },
                lifts_at: Some(reset),
            }),
        };
        assert_eq!(
            pane.agent.note_usage_limit(&blocked_before_reset),
            Some(reset)
        );
    }

    /// A pane whose agent rows arrive before the first process sweep (such as a client started in
    /// a detached session) still gains its agent identity once a sweep sees its process, drops it
    /// if the process later exits under lingering rows, and marks the session snapshot dirty when
    /// a sweep makes an active row resumable.
    #[test]
    fn an_agent_publishing_rows_before_first_sweep_gets_its_identity_and_resume() {
        use crate::session::protocol::DetectedAgentState;

        let active_row = || crate::session::protocol::PublishedRow {
            id: "thread-1".into(),
            title: "Fix restore".into(),
            status: "working".into(),
            reason: None,
            active: true,
            publisher: "0/publish:sessions".into(),
            kind: crate::session::protocol::PublisherKind::Agent,
            work_started_at: None,
            cwd: None,
            project: None,
            native_session: Some("thread-1".into()),
            live_session: None,
            reported: false,
        };

        let mut pane = make_pane();
        pane.runtime.rows.push(active_row());
        assert!(pane.runtime.detected_agent.is_none());
        assert!(super::super::resurrect::live_agent_resume(&pane).is_none());

        let job = agent_job(100, &[(100, "claude")]);
        pane.runtime.detected_agent = derive_detected_agent(
            &mut pane,
            Some(&catalog()),
            None,
            Some(&AgentProcessSet::from_foreground_job(&job)),
            true,
        );
        let detected = pane
            .runtime
            .detected_agent
            .as_ref()
            .expect("sweep identifies the agent even under published rows");
        assert_eq!(detected.agent.id, "claude");
        assert_eq!(detected.state, DetectedAgentState::Working);

        let resume = super::super::resurrect::live_agent_resume(&pane)
            .expect("active row becomes resumable once identity is known");
        assert_eq!(resume.agent, "claude");
        assert_eq!(resume.session, "thread-1");

        // If the agent process exits before its publisher withdraws stale rows, the sweep drops
        // its identity immediately, and a different agent starting before those rows are withdrawn
        // must not inherit the old agent's native session (whether directly or after an idle sweep).
        pane.runtime.detected_agent =
            derive_detected_agent(&mut pane, Some(&catalog()), None, None, true);
        assert!(pane.runtime.detected_agent.is_none());
        assert!(super::super::resurrect::live_agent_resume(&pane).is_none());

        let codex = agent_job(200, &[(200, "codex")]);
        pane.runtime.detected_agent = derive_detected_agent(
            &mut pane,
            Some(&catalog()),
            None,
            Some(&AgentProcessSet::from_foreground_job(&codex)),
            true,
        );
        assert_eq!(
            pane.runtime
                .detected_agent
                .as_ref()
                .map(|detected| detected.agent.id.as_str()),
            Some("codex")
        );
        assert!(
            super::super::resurrect::live_agent_resume(&pane).is_none(),
            "codex must not inherit claude's stale row after an intervening exit sweep"
        );

        // Direct agent replacement (Claude -> Codex in one sweep) also invalidates lingering rows
        // until the stale publisher withdraws them, even if that publisher sends another update.
        let mut direct = make_pane();
        let mut claude_row = active_row();
        claude_row.publisher = "1/claude".into();
        claude_row.native_session = Some("claude-thread".into());
        replace_pane_rows(&mut direct, vec![claude_row.clone()]);
        direct.runtime.detected_agent = derive_detected_agent(
            &mut direct,
            Some(&catalog()),
            None,
            Some(&AgentProcessSet::from_foreground_job(&job)),
            true,
        );
        assert_eq!(
            super::super::resurrect::live_agent_resume(&direct)
                .map(|resume| (resume.agent, resume.session)),
            Some(("claude".into(), "claude-thread".into()))
        );

        direct.runtime.detected_agent = derive_detected_agent(
            &mut direct,
            Some(&catalog()),
            None,
            Some(&AgentProcessSet::from_foreground_job(&codex)),
            true,
        );
        assert_eq!(
            direct
                .runtime
                .detected_agent
                .as_ref()
                .map(|detected| detected.agent.id.as_str()),
            Some("codex")
        );
        assert!(
            super::super::resurrect::live_agent_resume(&direct).is_none(),
            "direct Claude -> Codex switch must not pair codex with claude's session"
        );

        // A lingering status update from the stale publisher keeps the row invalid.
        claude_row.status = "idle".into();
        replace_pane_rows(&mut direct, vec![claude_row.clone()]);
        assert!(super::super::resurrect::live_agent_resume(&direct).is_none());

        // A fresh active publisher arriving while the stale publisher is still listed first must
        // not be masked by the stale row for either resume or OSC 7501 reporting.
        let mut codex_row = active_row();
        codex_row.id = "codex-thread".into();
        codex_row.publisher = "2/codex".into();
        codex_row.native_session = Some("codex-thread".into());
        replace_pane_rows(&mut direct, vec![claude_row, codex_row.clone()]);
        assert_eq!(
            super::super::resurrect::live_agent_resume(&direct)
                .map(|resume| (resume.agent, resume.session)),
            Some(("codex".into(), "codex-thread".into())),
            "a stale earlier publisher must not mask a later fresh active publisher"
        );
        direct.screen_mut().set_program_status_enabled(true);
        direct
            .screen_mut()
            .process_bytes(b"\x1b]7501;state=working:app=codex\x07");
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("dev"),
            pane_id: 1,
            generation: direct.generation,
        };
        let detected_codex = direct.runtime.detected_agent.clone();
        let report = program_report(&mut direct, pane_ref, detected_codex.as_ref())
            .expect("OSC 7501 binds to the fresh active row despite the stale earlier row");
        assert_eq!(report.native_session.as_deref(), Some("codex-thread"));

        // Withdrawing the stale publisher leaves the fresh publisher resumable as well.
        replace_pane_rows(&mut direct, vec![codex_row]);
        assert_eq!(
            super::super::resurrect::live_agent_resume(&direct)
                .map(|resume| (resume.agent, resume.session)),
            Some(("codex".into(), "codex-thread".into()))
        );

        // When a runtime sweep learns the agent identity under already-published rows, or
        // invalidates a lingering row on agent replacement, the server marks the snapshot dirty.
        // Each sweep here also gives a new agent its handle, whose counter the snapshot keeps, so
        // the snapshot is dirty even when agent resurrection is off.
        for resurrect_agents in [
            crate::config::RestoreMode::Auto,
            crate::config::RestoreMode::Never,
        ] {
            let mut server = SessionServer::new_named_with_settings(
                "dev",
                ServerSettings {
                    resurrect: true,
                    resurrect_foreground: crate::config::RestoreMode::Never,
                    resurrect_agents,
                    ..ServerSettings::default()
                },
            );
            let mut pane = make_pane();
            pane.env.push(("ROZI_AGENT".into(), "claude".into()));
            pane.agent.adopting = true;
            pane.runtime.rows.push(active_row());
            let generation = pane.generation;
            server.panes.insert(1, pane);
            server.snapshot_generation = server.dirty_generation;

            let mut scan = LazyProcessScan::default();
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                Some(("claude".into(), "thread-1".into(), false))
            );
            assert!(
                server.snapshot_dirty(),
                "resurrect_agents={resurrect_agents:?}"
            );

            // Switching to Codex while Claude's row lingers drops the resume target and dirties
            // the snapshot (when agent resurrection is enabled) so the old conversation is cleared.
            server.snapshot_generation = server.dirty_generation;
            let pane = server.panes.get_mut(&1).unwrap();
            pane.env = vec![("ROZI_AGENT".into(), "codex".into())];
            pane.agent.probe = None;
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                None
            );
            assert!(
                server.snapshot_dirty(),
                "agent replacement under lingering rows: resurrect_agents={resurrect_agents:?}"
            );

            // A fresh OSC 7501 status from the new agent must not borrow the stale row's session
            // back into a synthesized integration report and reintroduce a resume target.
            let screen = server.panes.get_mut(&1).unwrap().screen_mut();
            screen.set_program_status_enabled(true);
            screen.process_bytes(b"\x1b]7501;state=working:app=codex\x07");
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert!(
                server.panes[&1].runtime.integration.is_none(),
                "OSC 7501 must not bind to a stale row's conversation"
            );
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                None
            );
        }

        // Standby promotion: two windows publish the same Claude conversation before Codex
        // replaces Claude. When the speaking window detaches, promoting the standby copy must
        // keep the conversation stale rather than rebinding it to Codex.
        {
            let mut server = SessionServer::new_named_with_settings(
                "dev",
                ServerSettings {
                    resurrect: true,
                    ..ServerSettings::default()
                },
            );
            let mut pane = make_pane();
            pane.env.push(("ROZI_AGENT".into(), "claude".into()));
            pane.agent.adopting = true;
            let generation = pane.generation;
            server.panes.insert(1, pane);

            let publish = |server: &mut SessionServer, client: ClientId| {
                let mut row = active_row();
                row.native_session = Some("claude-thread".into());
                server
                    .apply_pane_rows(
                        client,
                        None,
                        1,
                        generation,
                        PanePublisher {
                            id: format!("{client}/sessions"),
                            epoch: 1,
                            kind: protocol::PublisherKind::Agent,
                            responses: Vec::new(),
                        },
                        vec![row],
                    )
                    .expect("publish succeeds");
            };
            publish(&mut server, 1);
            publish(&mut server, 2);
            assert!(
                server.panes[&1]
                    .agent
                    .standby_rows
                    .contains_key("2/sessions")
            );

            let mut scan = LazyProcessScan::default();
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                Some(("claude".into(), "claude-thread".into(), false))
            );

            // Codex replaces Claude while both publishers' copies are still alive.
            let pane = server.panes.get_mut(&1).unwrap();
            pane.env = vec![("ROZI_AGENT".into(), "codex".into())];
            pane.agent.probe = None;
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                None
            );

            // Client 1 detaches and promotes client 2's cached standby row.
            server.withdraw_client_rows(1);
            assert_eq!(
                server.panes[&1]
                    .runtime
                    .rows
                    .first()
                    .map(|row| row.publisher.as_str()),
                Some("2/sessions")
            );
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                None,
                "promoted standby copy of Claude's row must stay stale under Codex"
            );

            // Once client 2 also withdraws and a fresh publisher reports Codex's session, resume
            // works again.
            server.withdraw_client_rows(2);
            let mut codex_row = active_row();
            codex_row.id = "codex-thread".into();
            codex_row.native_session = Some("codex-thread".into());
            server
                .apply_pane_rows(
                    3,
                    None,
                    1,
                    generation,
                    PanePublisher {
                        id: "3/sessions".into(),
                        epoch: 1,
                        kind: protocol::PublisherKind::Agent,
                        responses: Vec::new(),
                    },
                    vec![codex_row],
                )
                .expect("fresh publish succeeds");
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                Some(("codex".into(), "codex-thread".into(), false))
            );
        }

        // Post-replacement standby: client 2 starts publishing fresh Codex rows into standby
        // *after* Codex replaces Claude while stale client 1 still speaks. When client 1
        // withdraws and promotes client 2, client 2 must remain fresh and resumable.
        {
            let mut server = SessionServer::new_named_with_settings(
                "dev",
                ServerSettings {
                    resurrect: true,
                    ..ServerSettings::default()
                },
            );
            let mut pane = make_pane();
            pane.env.push(("ROZI_AGENT".into(), "claude".into()));
            pane.agent.adopting = true;
            let generation = pane.generation;
            server.panes.insert(1, pane);

            let mut claude_row = active_row();
            claude_row.native_session = Some("claude-thread".into());
            server
                .apply_pane_rows(
                    1,
                    None,
                    1,
                    generation,
                    PanePublisher {
                        id: "1/sessions".into(),
                        epoch: 1,
                        kind: protocol::PublisherKind::Agent,
                        responses: Vec::new(),
                    },
                    vec![claude_row],
                )
                .expect("client 1 publish succeeds");

            let mut scan = LazyProcessScan::default();
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                Some(("claude".into(), "claude-thread".into(), false))
            );

            // Codex replaces Claude while client 1 still speaks.
            let pane = server.panes.get_mut(&1).unwrap();
            pane.env = vec![("ROZI_AGENT".into(), "codex".into())];
            pane.agent.probe = None;
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                None
            );

            // Client 2 starts publishing fresh Codex rows into standby after replacement.
            let mut codex_row = active_row();
            codex_row.id = "codex-thread".into();
            codex_row.native_session = Some("codex-thread".into());
            server
                .apply_pane_rows(
                    2,
                    None,
                    1,
                    generation,
                    PanePublisher {
                        id: "2/sessions".into(),
                        epoch: 1,
                        kind: protocol::PublisherKind::Agent,
                        responses: Vec::new(),
                    },
                    vec![codex_row],
                )
                .expect("client 2 standby publish succeeds");
            assert!(
                server.panes[&1]
                    .agent
                    .standby_rows
                    .contains_key("2/sessions")
            );

            // Client 1 withdraws and promotes client 2's fresh post-replacement rows.
            server.snapshot_generation = server.dirty_generation;
            server.withdraw_client_rows(1);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                Some(("codex".into(), "codex-thread".into(), false)),
                "post-replacement standby must stay fresh on promotion"
            );
            assert!(server.snapshot_dirty());
        }

        // Restarted publisher with the same ID and a new stream epoch (without an intermediate
        // empty update) replaces the stale incarnation and becomes resumable immediately, while a
        // lingering update on the old epoch stays stale.
        {
            let mut server = SessionServer::new_named_with_settings(
                "dev",
                ServerSettings {
                    resurrect: true,
                    ..ServerSettings::default()
                },
            );
            let mut pane = make_pane();
            pane.env.push(("ROZI_AGENT".into(), "claude".into()));
            pane.agent.adopting = true;
            let generation = pane.generation;
            server.panes.insert(1, pane);

            let mut claude_row = active_row();
            claude_row.native_session = Some("claude-thread".into());
            server
                .apply_pane_rows(
                    0,
                    None,
                    1,
                    generation,
                    PanePublisher {
                        id: "0/sessions".into(),
                        epoch: 1,
                        kind: protocol::PublisherKind::Agent,
                        responses: Vec::new(),
                    },
                    vec![claude_row.clone()],
                )
                .expect("epoch 1 publish succeeds");

            let mut scan = LazyProcessScan::default();
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                Some(("claude".into(), "claude-thread".into(), false))
            );

            // Codex replaces Claude while `0/sessions` epoch 1 is live.
            let pane = server.panes.get_mut(&1).unwrap();
            pane.env = vec![("ROZI_AGENT".into(), "codex".into())];
            pane.agent.probe = None;
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                None
            );

            // Another update on the same stale epoch (1) stays stale.
            claude_row.status = "idle".into();
            server
                .apply_pane_rows(
                    0,
                    None,
                    1,
                    generation,
                    PanePublisher {
                        id: "0/sessions".into(),
                        epoch: 1,
                        kind: protocol::PublisherKind::Agent,
                        responses: Vec::new(),
                    },
                    vec![claude_row],
                )
                .expect("lingering epoch 1 update succeeds");
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                None,
                "updates on the stale stream epoch must stay stale"
            );

            // A restarted stream reusing `"0/sessions"` with epoch 2 publishes a fresh Codex row
            // directly without an empty update in between.
            server.snapshot_generation = server.dirty_generation;
            let mut codex_row = active_row();
            codex_row.id = "codex-thread".into();
            codex_row.native_session = Some("codex-thread".into());
            server
                .apply_pane_rows(
                    0,
                    None,
                    1,
                    generation,
                    PanePublisher {
                        id: "0/sessions".into(),
                        epoch: 2,
                        kind: protocol::PublisherKind::Agent,
                        responses: Vec::new(),
                    },
                    vec![codex_row],
                )
                .expect("epoch 2 publish succeeds");
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                Some(("codex".into(), "codex-thread".into(), false)),
                "a newer stream epoch for the same publisher ID must clear staleness"
            );
            assert!(server.snapshot_dirty());
        }

        // Catalog reload from a clean snapshot: stopping recognition of an agent erases its
        // row-derived resume target and must mark the snapshot dirty.
        {
            let mut warnings = Vec::new();
            let definitions = crate::agent_detection::build_definitions(
                toml::from_str::<toml::Table>(
                    r#"
                    [[agents]]
                    id = "mycoolagent"
                    label = "My Cool Agent"
                    match = { names = ["mca"] }
                    "#,
                )
                .expect("parses")
                .remove("agents")
                .expect("agents array")
                .try_into::<Vec<crate::agent_detection::AgentSpec>>()
                .expect("specs parse"),
                crate::agent_detection::AgentOrigin::Config,
                &[],
                &mut warnings,
            );
            assert!(warnings.is_empty(), "{warnings:?}");
            let mut server = SessionServer::new_named_with_settings(
                "dev",
                ServerSettings {
                    resurrect: true,
                    resurrect_foreground: crate::config::RestoreMode::Never,
                    agents: std::sync::Arc::new(
                        crate::agent_detection::AgentCatalog::with_definitions(definitions),
                    ),
                    ..ServerSettings::default()
                },
            );
            let mut pane = make_pane();
            pane.env.push(("ROZI_AGENT".into(), "mca".into()));
            pane.agent.adopting = true;
            pane.runtime.rows.push(active_row());
            let generation = pane.generation;
            server.panes.insert(1, pane);

            let mut scan = LazyProcessScan::default();
            server.sync_pane_runtime_inner(None, 1, generation, true, &mut scan);
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                Some(("mycoolagent".into(), "thread-1".into(), false))
            );
            server.snapshot_generation = server.dirty_generation;
            assert!(!server.snapshot_dirty());

            server.apply_agent_definitions(std::sync::Arc::new(
                crate::agent_detection::AgentCatalog::with_definitions(Vec::new()),
            ));
            assert_eq!(
                super::super::resurrect::resume_target(&server.panes[&1]),
                None
            );
            assert!(
                server.snapshot_dirty(),
                "erasing a row-derived resume target on catalog reload must dirty a clean snapshot"
            );
        }
    }

    /// `ROZI_AGENT` names the agent from the pane's environment, so it is named while the shell
    /// that will launch it is still at its prompt. The launch is the agent's process arriving, not
    /// its name: a window opened over the shell had long expired by the time the agent started.
    #[test]
    fn a_hinted_agent_is_launched_when_its_process_starts() {
        let mut pane = make_pane();
        pane.env.push(("ROZI_AGENT".into(), "pi".into()));
        assert!(sweep(&mut pane, &agent_job(100, &[(100, "bash")])));
        pane.agent.launch = None;
        assert!(!sweep(&mut pane, &agent_job(100, &[(100, "bash")])));

        assert!(
            sweep(&mut pane, &agent_job(200, &[(200, "pi")])),
            "the agent starting under the name it already had is a launch"
        );
    }

    /// A supervisor restarting its agent keeps the job and the name, with no sweep in between
    /// seeing anything else. The process is new, and so is its loading screen.
    #[test]
    fn a_restarted_agent_under_the_same_name_is_launched() {
        let mut pane = make_pane();
        assert!(sweep(
            &mut pane,
            &agent_job(100, &[(100, "sv"), (101, "pi")])
        ));
        pane.agent.launch = None;

        // An agent's own children come and go, and can match its name, without it restarting.
        let children = [(100, "sv"), (101, "pi"), (105, "rg")];
        assert!(!sweep(&mut pane, &agent_job(100, &children)));
        let namesake = [(100, "sv"), (101, "pi"), (106, "pi")];
        assert!(!sweep(&mut pane, &agent_job(100, &namesake)));
        // The sweep may name a namesake child for a while. Tracking whichever it named made the
        // child the anchor, so the child exiting - the original agent still running its turn -
        // read as a restart and held that turn back as a loading screen.
        assert_eq!(pane.agent.process.as_ref().map(|p| p.pid), Some(101));
        assert!(
            !sweep(&mut pane, &agent_job(100, &[(100, "sv"), (101, "pi")])),
            "the agent outlived its child; nothing was launched"
        );

        assert!(
            sweep(&mut pane, &agent_job(100, &[(100, "sv"), (102, "pi")])),
            "the named process is gone: this is another launch"
        );
    }

    /// With no inspectable job, a hint names the agent through a stand-in built from the shell's
    /// name. Every pid-zero transition used to be no evidence, so the agent's real process arriving
    /// later could not open the window its loading screen needed.
    #[test]
    fn a_hinted_agent_named_without_a_job_is_launched_when_its_process_appears() {
        let mut pane = make_pane();
        pane.env.push(("ROZI_AGENT".into(), "pi".into()));
        derive_detected_agent(&mut pane, Some(&catalog()), Some("bash"), None, true);
        assert!(
            pane.agent
                .process
                .as_ref()
                .is_some_and(|p| p.pid == 0 && p.stand_in)
        );
        pane.agent.launch = None;

        assert!(sweep(&mut pane, &agent_job(200, &[(200, "pi")])));
    }

    /// The reverse: the agent itself named once without its job, as a sweep that could not read
    /// the process table does mid-run. That says nothing about a restart, in either direction.
    #[test]
    fn a_sweep_without_the_job_does_not_restart_a_running_agent() {
        let mut pane = make_pane();
        assert!(sweep(&mut pane, &agent_job(100, &[(100, "pi")])));
        pane.agent.launch = None;

        derive_detected_agent(&mut pane, Some(&catalog()), Some("pi"), None, true);
        assert!(pane.agent.launch.is_none());
        assert_eq!(pane.agent.process.as_ref().map(|p| p.pid), Some(100));
        assert!(!sweep(&mut pane, &agent_job(100, &[(100, "pi")])));
    }

    /// A supervised agent dies mid-turn and comes straight back. The new process's loading spinner
    /// must not be read as the old turn going on: held over, the old `working` outlasted it by the
    /// settle grace and then ended - a finished run for work the new process never did.
    #[test]
    fn a_replacement_process_starts_from_a_clean_reading() {
        use crate::session::protocol::DetectedAgentState;

        let mut pane = make_pane();
        assert!(sweep(
            &mut pane,
            &agent_job(100, &[(100, "sv"), (101, "pi")])
        ));
        pane.agent.launch = None;
        pane.terminal.process_bytes("⠦ Working...\r\n".as_bytes());
        let state = |pane: &mut ServerPane, job: &ForegroundJob| {
            derive_detected_agent(
                pane,
                Some(&catalog()),
                None,
                Some(&AgentProcessSet::from_foreground_job(job)),
                true,
            )
            .map(|d| d.state)
        };
        let old = agent_job(100, &[(100, "sv"), (101, "pi")]);
        assert_eq!(state(&mut pane, &old), Some(DetectedAgentState::Working));

        let new = agent_job(100, &[(100, "sv"), (102, "pi")]);
        pane.terminal.process_bytes(b"\x1b[2J\x1b[H> \r\n");
        assert_eq!(state(&mut pane, &new), Some(DetectedAgentState::Idle));
        assert!(pane.agent.settled.is_none(), "nothing louder is held over");
    }

    /// One server poll against `job`, published the way the runtime loop publishes it. The sweep
    /// runs against the given job; the poll then reuses it, as it would until the next sweep.
    fn publish(pane: &mut ServerPane, job: &ForegroundJob) -> PaneRuntimeState {
        derive_detected_agent(
            pane,
            Some(&catalog()),
            None,
            Some(&AgentProcessSet::from_foreground_job(job)),
            true,
        );
        pane.agent.probe = Some(AgentProbe {
            foreground_program: None,
            command_phase: PaneCommandPhase::Unknown,
        });
        pane.agent.detected_at = Some(Instant::now());
        pane.agent.foreground_job = Some(job.clone());
        let before = pane.agent.agent_states(&pane.runtime);
        pane.runtime = compute_runtime_state(
            pane,
            &StubInspector,
            Some(&catalog()),
            &mut LazyProcessScan::default(),
        );
        pane.agent.observe(before, &pane.runtime);
        pane.runtime.clone()
    }

    fn records(pane: &ServerPane) -> Vec<protocol::AgentRecord> {
        pane.agent.records(protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 1,
            generation: 1,
        })
    }

    /// End to end, server poll to client edge. A supervised agent dies mid-turn and comes straight
    /// back: the published state goes `working` -> `idle` while the new process loads, which a
    /// client read as the run finishing. It did not finish - its process died - and the pulse and
    /// notification it raised were for nothing. A later run of the new process still finishes.
    #[test]
    fn a_restarted_agent_does_not_finish_the_run_its_process_died_in() {
        use crate::session::protocol::DetectedAgentState;
        use crate::update::session::status::apply_pane_runtime_state;

        let mut server = make_pane();
        let mut client = crate::state::Pane::new(1, 100, tui_lipan::FloatRect::default());
        let state = |runtime: &PaneRuntimeState| runtime.detected_agent.as_ref().map(|d| d.state);

        let old = agent_job(100, &[(100, "sv"), (101, "pi")]);
        publish(&mut server, &old);
        server.agent.launch = None;
        server.terminal.process_bytes("⠦ Working...\r\n".as_bytes());
        let working = publish(&mut server, &old);
        assert_eq!(state(&working), Some(DetectedAgentState::Working));
        let pane_ref = protocol::PaneRef {
            session_instance: protocol::SessionInstanceId::for_test("server"),
            pane_id: 1,
            generation: 1,
        };
        let old_refs = server.agent.references(pane_ref.clone());
        let mut attention = crate::state::AgentAttention::default();
        let mut deliver = |client: &mut crate::state::Pane, server: &ServerPane, runtime| {
            let records = records(server);
            attention.observe_records(&records, crate::state::FirstSighting::New);
            let applied = apply_pane_runtime_state(client, records, runtime);
            let unseen = client
                .agent_runtimes()
                .iter()
                .any(|runtime| attention.runtime_finished_unseen(runtime));
            (applied, unseen)
        };
        deliver(&mut client, &server, working);
        assert!(client.terminal.is_working());

        let new = agent_job(100, &[(100, "sv"), (102, "pi")]);
        server
            .terminal
            .process_bytes("⠋ Loading extensions…\r\n".as_bytes());
        let restarted = publish(&mut server, &new);
        assert_eq!(state(&restarted), Some(DetectedAgentState::Working));
        assert_ne!(server.agent.references(pane_ref), old_refs);
        let (applied, unseen) = deliver(&mut client, &server, restarted);
        assert!(
            !applied.edges.finished,
            "no finish edge for a run that died"
        );
        assert!(!unseen, "and no unseen finish");
        server.agent.settled = None;
        server.terminal.process_bytes(b"\x1b[2J\x1b[H> \r\n");
        let loaded = publish(&mut server, &new);
        let (applied, unseen) = deliver(&mut client, &server, loaded);
        assert!(
            !applied.edges.finished && !unseen,
            "nor for the new process's loading"
        );

        // The new process's own run is an ordinary lifecycle again.
        server.terminal.process_bytes("⠦ Working...\r\n".as_bytes());
        let working = publish(&mut server, &new);
        deliver(&mut client, &server, working);
        server.agent.settled = None;
        server.terminal.process_bytes(b"\x1b[2J\x1b[H> \r\n");
        let finished = publish(&mut server, &new);
        let (applied, unseen) = deliver(&mut client, &server, finished);
        assert!(applied.edges.finished, "the new process's run does finish");
        assert!(unseen);
    }

    /// The hint rides the job's first process - here a wrapper that stays alive beside the agent
    /// it launches. Preferring the hinted process kept naming the wrapper, which never left, so
    /// the agent's own launch opened no window for its loading screen.
    #[test]
    fn an_agent_launched_under_a_hinted_wrapper_that_stays_is_launched() {
        let mut pane = make_pane();
        pane.env.push(("ROZI_AGENT".into(), "pi".into()));
        assert!(sweep(&mut pane, &agent_job(100, &[(100, "bash")])));
        pane.agent.launch = None;
        assert!(!sweep(&mut pane, &agent_job(100, &[(100, "bash")])));

        let launched = agent_job(100, &[(100, "bash"), (101, "pi")]);
        assert!(
            sweep(&mut pane, &launched),
            "the agent itself arriving is a launch"
        );
        assert_eq!(pane.agent.process.as_ref().map(|p| p.pid), Some(101));
        pane.agent.launch = None;
        assert!(!sweep(&mut pane, &launched), "and only once");
    }

    #[test]
    fn a_process_replacement_needs_the_previous_process_gone() {
        let process = |pid: u32, name: &str, stand_in: bool| crate::session::server::AgentProcess {
            pid,
            started: None,
            name: name.into(),
            stand_in,
        };
        let replaced = |previous, current| {
            agent_process_replaced(
                &previous,
                &current,
                &AgentProcessSet::from_foreground_job(&agent_job(10, &[(10, "pi"), (11, "pi")])),
            )
        };
        assert!(!replaced(
            process(10, "pi", false),
            process(11, "pi", false)
        ));
        assert!(replaced(process(9, "pi", false), process(11, "pi", false)));
        // Without process inspection only the foreground program's name can say it changed.
        assert!(replaced(process(0, "bash", true), process(0, "pi", false)));
        assert!(!replaced(process(0, "pi", false), process(0, "pi", false)));
        // A real process after a name-only record: a launch only if the record was a stand-in.
        assert!(replaced(process(0, "bash", true), process(11, "pi", false)));
        assert!(!replaced(process(0, "pi", false), process(11, "pi", false)));
        assert!(!replaced(process(0, "pi", true), process(11, "pi", true)));
        assert!(!replaced(process(10, "pi", false), process(0, "pi", false)));
        // The agent's own process after its stand-in, the stand-in still in the job.
        assert!(replaced(
            process(10, "bash", true),
            process(11, "pi", false)
        ));
        // Its PID now belongs to a process that started later.
        let mut set = AgentProcessSet::from_foreground_job(&agent_job(10, &[(10, "pi")]));
        set.processes[0].process.started = Some(2);
        let started = |started| crate::session::server::AgentProcess {
            started: Some(started),
            ..process(10, "pi", false)
        };
        assert!(!agent_process_replaced(&started(2), &started(2), &set));
        assert!(agent_process_replaced(&started(1), &started(2), &set));
    }

    /// Escaped agents are looked for in a marked pane unless the shell reports the agent its tree
    /// already holds, and are then weighed like descendants: one is named, two unrelated ones,
    /// escaped or not, are ambiguous.
    #[test]
    fn escaped_agents_join_a_marked_tree_that_holds_none() {
        use crate::platform::process::{ObservedProcess, ProcessScan};
        use std::cell::Cell;

        struct Escaped(Option<Vec<ObservedProcess>>, Cell<usize>);
        impl ProcessInspector for Escaped {
            fn cwd(
                &self,
                _pty: &dyn crate::platform::process::PtyProcess,
            ) -> Option<std::path::PathBuf> {
                None
            }
            fn foreground_program(
                &self,
                _pty: &dyn crate::platform::process::PtyProcess,
            ) -> Option<String> {
                None
            }
            fn marked_processes_in(
                &self,
                _scan: &ProcessScan,
                tree: &AgentProcessSet,
                marker: &str,
                may_be_agent: &dyn Fn(&str) -> bool,
                _is_agent: &dyn Fn(&ForegroundProcess) -> bool,
            ) -> Option<Vec<ObservedProcess>> {
                assert_eq!((tree.root_pid, marker), (1, "m"));
                assert!(may_be_agent("node.exe") && !may_be_agent("rg.exe"));
                self.1.set(self.1.get() + 1);
                self.0.clone()
            }
        }
        let observed = |pid, parent_pid, argv: &[&str]| ObservedProcess {
            process: ForegroundProcess {
                pid,
                started: Some(u64::from(pid)),
                name: argv[0].into(),
                executable: None,
                argv: argv.iter().map(|arg| arg.to_string()).collect(),
                agent_hint: None,
            },
            parent_pid,
        };
        let claude = || {
            vec![
                observed(20, None, &["claude.exe"]),
                observed(21, Some(20), &["rg.exe"]),
            ]
        };
        let bash = || AgentProcessSet {
            root_pid: 1,
            topology: ProcessTopology::DescendantTree,
            complete: true,
            processes: vec![observed(1, None, &["bash.exe"])],
        };
        let catalog = catalog();
        let run = |set: AgentProcessSet,
                   marker: Option<&str>,
                   shell: Option<&str>,
                   escaped: Option<Vec<ObservedProcess>>| {
            let inspector = Escaped(escaped, Cell::new(0));
            let set = with_escaped_agents(
                Some(set),
                marker,
                shell,
                Some(&catalog),
                &inspector,
                &mut LazyProcessScan::default(),
            )
            .unwrap();
            let named = crate::agent_detection::identify(&catalog, Some(&set), shell)
                .map(|(definition, process)| (definition.id().to_string(), process.pid));
            (inspector.1.get(), named)
        };

        assert_eq!(
            run(bash(), None, None, Some(claude())),
            (0, None),
            "an unmarked pane"
        );
        assert_eq!(
            run(bash(), Some("m"), None, Some(claude())),
            (1, Some(("claude".into(), 20)))
        );
        let mut two = claude();
        two.push(observed(30, None, &["codex.exe"]));
        assert_eq!(run(bash(), Some("m"), None, Some(two)), (1, None));

        // A Codex in the tree, possibly a background job, while the program in use escaped.
        let with_codex = || {
            let mut set = bash();
            set.processes.push(observed(2, Some(1), &["codex.exe"]));
            set
        };
        assert_eq!(
            run(with_codex(), Some("m"), Some("codex"), Some(claude())),
            (0, Some(("codex".into(), 2))),
            "the shell reporting the agent in the tree settles it without looking"
        );
        assert_eq!(
            run(with_codex(), Some("m"), Some("cx"), Some(claude())),
            (1, None),
            "an alias says nothing, so both branches count"
        );
        assert_eq!(
            run(with_codex(), Some("m"), Some("claude"), Some(claude())),
            (1, Some(("claude".into(), 20))),
            "the shell reporting the escaped agent names it"
        );
        assert_eq!(
            run(with_codex(), Some("m"), Some("cx"), None),
            (1, None),
            "a lookup cut short leaves the agent in use unknown"
        );
    }

    /// A descendant tree that names no agent, because its agents are in unrelated branches or its
    /// runtimes' arguments could not be read, still leaves the agent the shell reported starting.
    #[test]
    fn a_tree_naming_no_agent_leaves_the_one_the_shell_reported() {
        use crate::platform::process::ObservedProcess;
        let observed = |pid, parent_pid, name: &str| ObservedProcess {
            process: ForegroundProcess {
                pid,
                started: None,
                name: name.into(),
                executable: None,
                argv: Vec::new(),
                agent_hint: None,
            },
            parent_pid,
        };
        let set = AgentProcessSet {
            root_pid: 1,
            topology: ProcessTopology::DescendantTree,
            complete: true,
            processes: vec![
                observed(1, None, "pwsh.exe"),
                observed(2, Some(1), "node.exe"),
            ],
        };
        let mut pane = make_pane();
        derive_detected_agent(&mut pane, Some(&catalog()), Some("pi"), Some(&set), true);
        assert_eq!(pane.agent.identity.as_deref(), Some("pi"));
    }

    /// A conversation named for an agent process is that process's. One that replaced it in the
    /// pane, with no prompt in between, has not named one yet, so a snapshot must not reopen the
    /// old conversation into it. An agent reload re-adopts the same process and keeps it.
    #[test]
    fn a_relaunched_agent_drops_the_conversation_its_predecessor_named() {
        use crate::platform::process::ObservedProcess;
        let agy = |pid| AgentProcessSet {
            root_pid: 1,
            topology: ProcessTopology::DescendantTree,
            complete: true,
            processes: [(1, None, "bash"), (pid, Some(1), "agy")]
                .into_iter()
                .map(
                    |(pid, parent_pid, name): (u32, Option<u32>, &str)| ObservedProcess {
                        process: ForegroundProcess {
                            pid,
                            started: None,
                            name: name.into(),
                            executable: None,
                            argv: Vec::new(),
                            agent_hint: None,
                        },
                        parent_pid,
                    },
                )
                .collect(),
        };
        let named = |pane: &mut ServerPane| {
            pane.agent.retained_resume = Some(RetainedResume {
                agent: "antigravity".into(),
                session: "c-1".into(),
                reported_at: 1,
                reported: false,
            });
        };
        let catalog = catalog();
        let mut pane = make_pane();
        derive_detected_agent(&mut pane, Some(&catalog), Some("agy"), Some(&agy(10)), true);
        assert_eq!(pane.agent.identity.as_deref(), Some("antigravity"));
        named(&mut pane);

        derive_detected_agent(&mut pane, Some(&catalog), Some("agy"), Some(&agy(10)), true);
        assert!(pane.agent.retained_resume.is_some(), "the same process");

        pane.agent.clear_runtime_identity();
        pane.agent.adopting = true;
        derive_detected_agent(&mut pane, Some(&catalog), Some("agy"), Some(&agy(10)), true);
        assert!(pane.agent.retained_resume.is_some(), "an agent reload");

        derive_detected_agent(&mut pane, Some(&catalog), Some("agy"), Some(&agy(11)), true);
        assert!(pane.agent.retained_resume.is_none(), "a new process");
    }

    /// Grok blinks `⚠ Action Required` into its title and out again about every 1.1 s while it
    /// waits for an answer. Read frame by frame that is two state changes a second, forever; read
    /// as one waiting agent it is one state. Timings here are the measured ones.
    #[test]
    fn a_blinking_attention_signal_is_one_blocked_state_not_a_flapping_pair() {
        use crate::session::protocol::{AgentIdentity, DetectedAgentState};

        let agent: std::sync::Arc<AgentIdentity> = AgentIdentity::new("grok", "Grok").into();
        let detected = |state| {
            Some(DetectedAgent {
                blocker: None,
                agent: agent.clone(),
                state,
            })
        };
        let start = Instant::now();
        let mut settled = None;
        let at = |offset_ms: u64| start + Duration::from_millis(offset_ms);

        // Half a cycle on, half off, repeatedly: every frame must still read blocked.
        for cycle in 0..5 {
            let on = cycle * 1100;
            assert_eq!(
                settle_state_flicker(detected(DetectedAgentState::Blocked), &mut settled, at(on))
                    .map(|agent| agent.state),
                Some(DetectedAgentState::Blocked)
            );
            assert_eq!(
                settle_state_flicker(
                    detected(DetectedAgentState::Idle),
                    &mut settled,
                    at(on + 550)
                )
                .map(|agent| agent.state),
                Some(DetectedAgentState::Blocked),
                "the dark half of a blink is not an answered prompt"
            );
        }

        // Once the sign really is gone, the pane says so - a beat late, and once.
        let quiet = at(5 * 1100 + STATE_SETTLE_GRACE.as_millis() as u64 + 1);
        assert_eq!(
            settle_state_flicker(detected(DetectedAgentState::Idle), &mut settled, quiet)
                .map(|agent| agent.state),
            Some(DetectedAgentState::Idle)
        );
        assert!(settled.is_none(), "an expired grace is dropped");

        // Losing the agent entirely carries nothing forward.
        settled = Some((DetectedAgentState::Blocked, start));
        assert!(settle_state_flicker(None, &mut settled, start).is_none());
        assert!(settled.is_none());
    }

    /// An agent redrawing its status line erases it before writing the new one, so a poll can land
    /// on a screen carrying neither a spinner nor an interrupt hint. Codex and Cursor were both
    /// caught doing it inside a minute of sampling. One such frame used to end the run outright:
    /// the clock restarted from zero and the finished pulse armed, on a pane that never stopped.
    #[test]
    fn a_status_line_caught_mid_redraw_does_not_end_the_run() {
        use crate::session::protocol::{AgentIdentity, DetectedAgentState};

        let agent: std::sync::Arc<AgentIdentity> = AgentIdentity::new("codex", "Codex").into();
        let detected = |state| {
            Some(DetectedAgent {
                blocker: None,
                agent: agent.clone(),
                state,
            })
        };
        let start = Instant::now();
        let mut settled = None;
        let at = |offset_ms: u64| start + Duration::from_millis(offset_ms);

        assert_eq!(
            settle_state_flicker(detected(DetectedAgentState::Working), &mut settled, at(0))
                .map(|agent| agent.state),
            Some(DetectedAgentState::Working)
        );
        assert_eq!(
            settle_state_flicker(detected(DetectedAgentState::Idle), &mut settled, at(250))
                .map(|agent| agent.state),
            Some(DetectedAgentState::Working),
            "one torn frame is not a finished run"
        );

        // Stopping to ask is louder than working, so it is never delayed by the hold.
        assert_eq!(
            settle_state_flicker(detected(DetectedAgentState::Blocked), &mut settled, at(500))
                .map(|agent| agent.state),
            Some(DetectedAgentState::Blocked)
        );

        // And a run that really ends still ends, a beat later.
        let done = at(500 + STATE_SETTLE_GRACE.as_millis() as u64 + 1);
        assert_eq!(
            settle_state_flicker(detected(DetectedAgentState::Idle), &mut settled, done)
                .map(|agent| agent.state),
            Some(DetectedAgentState::Idle)
        );
    }

    /// The grace holds a louder state against the *next* frame - but a pane is free to stop drawing
    /// frames. An agent whose dialog closes as its turn ends draws one quiet screen inside the
    /// grace and then nothing ever again, and the read cache would hand back the held answer for as
    /// long as the pane sat there. Kilo and OpenCode were both caught reporting `blocked` minutes
    /// after the dialog they were blocked on had gone.
    #[test]
    fn a_pane_that_stops_redrawing_still_leaves_the_settle_grace() {
        use crate::session::protocol::DetectedAgentState;

        let mut pane = make_pane();
        let mut scan = LazyProcessScan::default();
        let state = |pane: &ServerPane| {
            pane.runtime
                .detected_agent
                .as_ref()
                .map(|agent| agent.state)
        };

        pane.terminal
            .process_bytes("\x1b]133;C;rozi_exe=claude\x07❯ 1. Yes\r\n".as_bytes());
        pane.runtime =
            compute_runtime_state(&mut pane, &StubInspector, Some(&catalog()), &mut scan);
        assert_eq!(state(&pane), Some(DetectedAgentState::Blocked));

        // The dialog is answered and the pane falls quiet in the same breath.
        pane.terminal.process_bytes(b"\x1b[2J\x1b[Hall done\r\n");
        pane.runtime =
            compute_runtime_state(&mut pane, &StubInspector, Some(&catalog()), &mut scan);
        assert_eq!(
            state(&pane),
            Some(DetectedAgentState::Blocked),
            "one frame inside the grace is not an answered prompt"
        );

        // Nothing is ever drawn again. Age the grace out and poll the identical screen.
        let (held, _) = pane.agent.settled.expect("the grace is holding blocked");
        pane.agent.settled = Some((
            held,
            Instant::now() - STATE_SETTLE_GRACE - Duration::from_millis(1),
        ));
        pane.runtime =
            compute_runtime_state(&mut pane, &StubInspector, Some(&catalog()), &mut scan);
        assert_eq!(
            state(&pane),
            Some(DetectedAgentState::Idle),
            "an expired grace must not outlive the last frame the pane drew"
        );
    }

    #[test]
    fn detected_blocked_over_reported_idle_keeps_the_server_run_timestamp() {
        let previous = PaneRuntimeState {
            status: Some(PaneStatus {
                value: "working".into(),
                reason: None,
                set_at: 1,
            }),
            work_started_at: Some(42),
            ..PaneRuntimeState::default()
        };
        let idle = PaneStatus {
            value: "idle".into(),
            reason: None,
            set_at: 2,
        };
        let blocked = DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("opencode", "OpenCode").into(),
            state: crate::session::protocol::DetectedAgentState::Blocked,
        };

        assert_eq!(
            next_work_started_at(&previous, Some(&idle), Some(&blocked), None, true),
            Some(42)
        );
    }
}
