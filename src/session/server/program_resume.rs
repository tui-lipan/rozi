//! Program resume (OSC 7577): the commands programs reported to bring themselves back.
//!
//! The framework terminal verifies each report against the token this pane's process was given;
//! everything after that is decided here. A report is accepted only for a process of this pane's
//! own tree, running as this user, and never older than the last one accepted for that process. An
//! accepted report becomes a record, kept until its owner clears it or exits; a resurrection
//! snapshot writes down the one record that speaks for the pane.
//!
//! Nothing here runs anything. Restoring a record is [`super::resurrect`]'s, and it goes through
//! the same `never`/`hold`/`auto` policy as everything else a restore might start.

use std::time::{Duration, Instant};

use tui_lipan::ProgramResumeEvent;
use tui_lipan::program_resume::{ProgramResumeAction, VerifiedProgramResume};

use super::{ClientId, PaneId, SessionServer};
use crate::platform::process::PaneMember;

/// Records one pane keeps. A pane has one foreground job; a handful covers a shell with programs
/// stopped in it.
const MAX_RECORDS: usize = 8;

/// Report times remembered after their record goes, so a replayed older report cannot restore a
/// cleared one.
const MAX_REMEMBERED_TIMES: usize = 32;

/// How long a record outlives its owner. A shutdown kills programs and then the server, in no
/// particular order; an owner gone moments before the server stopped was ended by that shutdown,
/// not by its user.
pub(super) const EXIT_GRACE: Duration = Duration::from_secs(2);

/// How long a command a restore started must keep running before a snapshot keeps it. A resumed
/// program that fails at once, or takes the server down with it, is not tried again.
pub(super) const RESUME_PROBATION: Duration = Duration::from_secs(10);

/// How often a pane with records checks whether their owners are still running.
const REAP_INTERVAL: Duration = Duration::from_millis(500);

/// A reported command a restore runs as a pane's first process, in place of its launch intent.
pub(super) struct ProgramResumeLaunch {
    /// The program's name, for the notice shown if it cannot start.
    pub label: String,
    /// The command as direct argv: no shell reads any of it.
    pub launch: crate::pane::launch::PaneLaunch,
    /// The record, handed to the process once it starts.
    pub record: ResumeRecord,
}

/// One accepted report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResumeRecord {
    pub pid: u32,
    /// The owner's start time, so a reused PID reads as the owner having gone.
    pub started: Option<u64>,
    /// The owner and its ancestors up to the pane's first process, nearest first.
    pub lineage: Vec<u32>,
    pub argv: Vec<String>,
    /// The directory to resume in: the report's own, or the owner's when the report was accepted.
    pub cwd: Option<String>,
    /// Whether `cwd` came from the report, which makes a missing directory a reason not to resume.
    pub cwd_reported: bool,
    /// The report's own time, in Unix seconds.
    pub reported_at: u64,
    order: u64,
    exited_at: Option<Instant>,
}

impl ResumeRecord {
    /// A record read back from a snapshot, owned by nobody until a restore hands it to the process
    /// it starts; see [`PaneProgramResume::adopt`].
    pub(super) fn restored(
        argv: Vec<String>,
        cwd: Option<String>,
        cwd_reported: bool,
        reported_at: u64,
    ) -> Self {
        Self {
            pid: 0,
            started: None,
            lineage: Vec::new(),
            argv,
            cwd,
            cwd_reported,
            reported_at,
            order: 0,
            exited_at: None,
        }
    }

    /// Whether a snapshot may keep this record now.
    fn persistable(&self, now: Instant) -> bool {
        self.exited_at
            .is_none_or(|exited| now.duration_since(exited) <= EXIT_GRACE)
    }
}

/// One pane's records, for the life of one process tree.
#[derive(Debug, Default)]
pub struct PaneProgramResume {
    records: Vec<ResumeRecord>,
    /// The newest report time accepted per owner, kept after its record goes.
    accepted: Vec<(u32, Option<u64>, u64)>,
    order: u64,
    last_reaped: Option<Instant>,
    /// Set when a restore started a reported command, until it has run for [`RESUME_PROBATION`].
    /// It holds for the whole process tree, not for one record: a resumed program reports again as
    /// it starts, and a program that crashes right after must not be saved to be retried.
    probation_until: Option<Instant>,
}

impl PaneProgramResume {
    /// The record that speaks for the pane: an ancestor's over its descendants', since a wrapper
    /// that reports for its child knows how to start both, then the newest.
    pub(super) fn candidate(&self, now: Instant) -> Option<&ResumeRecord> {
        if self.probation_until.is_some_and(|until| now < until) {
            return None;
        }
        let live: Vec<_> = self
            .records
            .iter()
            .filter(|record| record.persistable(now))
            .collect();
        live.iter()
            .copied()
            .filter(|record| {
                !live.iter().any(|other| {
                    other.pid != record.pid
                        && record.lineage.iter().skip(1).any(|&pid| pid == other.pid)
                })
            })
            .max_by_key(|record| record.order)
    }

    /// Hand the record a restore resumed to the process it started.
    pub(super) fn adopt(&mut self, mut record: ResumeRecord, member: PaneMember) {
        self.order += 1;
        record.pid = member.lineage[0];
        record.started = member.started;
        record.lineage = member.lineage;
        record.order = self.order;
        record.exited_at = None;
        self.probation_until = Some(Instant::now() + RESUME_PROBATION);
        self.records = vec![record];
    }

    fn remove_owner(&mut self, pid: u32) -> bool {
        let before = self.records.len();
        self.records.retain(|record| record.pid != pid);
        self.records.len() != before
    }

    /// Whether a report made at `time` is older than one already accepted from the same process.
    fn superseded(&self, pid: u32, started: Option<u64>, time: u64) -> bool {
        self.accepted.iter().any(|&(owner, owner_started, newest)| {
            owner == pid && owner_started == started && time < newest
        })
    }

    fn note_accepted(&mut self, pid: u32, started: Option<u64>, time: u64) {
        self.accepted.retain(|&(owner, _, _)| owner != pid);
        if self.accepted.len() == MAX_REMEMBERED_TIMES {
            self.accepted.remove(0);
        }
        self.accepted.push((pid, started, time));
    }

    fn insert(&mut self, record: ResumeRecord) {
        self.remove_owner(record.pid);
        if self.records.len() == MAX_RECORDS
            && let Some(oldest) = self
                .records
                .iter()
                .enumerate()
                .min_by_key(|(_, record)| record.order)
                .map(|(index, _)| index)
        {
            self.records.remove(oldest);
        }
        self.records.push(record);
    }

    /// Note owners that have exited, drop those gone longer than [`EXIT_GRACE`], and end probations
    /// that have run their course. Returns whether what a snapshot would keep may have changed.
    pub(super) fn reap(&mut self, now: Instant) -> bool {
        if self
            .last_reaped
            .is_some_and(|last| now.duration_since(last) < REAP_INTERVAL)
        {
            return false;
        }
        self.last_reaped = Some(now);
        let mut changed = false;
        if self.probation_until.is_some_and(|until| now >= until) {
            self.probation_until = None;
            changed = true;
        }
        for record in &mut self.records {
            if record.exited_at.is_none()
                && crate::platform::process::process_gone(record.pid, record.started)
            {
                record.exited_at = Some(now);
            }
        }
        let before = self.records.len();
        self.records.retain(|record| {
            record
                .exited_at
                .is_none_or(|exited| now.duration_since(exited) <= EXIT_GRACE)
        });
        changed || self.records.len() != before
    }

    pub(super) fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Apply one report a process in a pane whose first process is `root` sent. Returns whether
    /// the records changed.
    ///
    /// `member` and `cwd_of` look at the live process table; they are parameters so the decision
    /// can be tested without one.
    fn apply(
        &mut self,
        event: ProgramResumeEvent,
        root: u32,
        member: impl Fn(u32, u32) -> Option<PaneMember>,
        cwd_of: impl Fn(u32) -> Option<String>,
    ) -> bool {
        let report = match event {
            ProgramResumeEvent::Verified(report) => report,
            ProgramResumeEvent::Rejected { pid, .. } => {
                return pid.is_some_and(|pid| self.remove_owner(pid));
            }
            _ => return false,
        };
        let VerifiedProgramResume { pid, time, action } = report;
        // Anyone holding the token can name any process. Only one of this pane's own, running as
        // this user, may own a record here, and naming another is a rejected report.
        let Some(member) = member(pid, root) else {
            return self.remove_owner(pid);
        };
        if self.superseded(pid, member.started, time) {
            return false;
        }
        self.note_accepted(pid, member.started, time);
        match action {
            ProgramResumeAction::Clear => self.remove_owner(pid),
            ProgramResumeAction::Set(resume) => {
                let reported = resume.working_directory().map(str::to_string);
                let cwd_reported = reported.is_some();
                self.order += 1;
                self.insert(ResumeRecord {
                    pid,
                    started: member.started,
                    lineage: member.lineage,
                    argv: resume.argv().to_vec(),
                    cwd: reported.or_else(|| cwd_of(pid)),
                    cwd_reported,
                    reported_at: time,
                    order: self.order,
                    exited_at: None,
                });
                true
            }
        }
    }
}

impl SessionServer {
    /// Whether a pane spawned now gets a program resume token.
    ///
    /// Only panes a snapshot can restore: the server's own, in a named session, while resurrection
    /// is on and a reported command may come back under either setting. Which one applies depends
    /// on the program, so it is decided per report when the snapshot is taken. A server running with administrative rights never offers it, since a
    /// command it resumes would run with them.
    pub(super) fn offers_program_resume(&self, owner: Option<ClientId>) -> bool {
        owner.is_none()
            && self.settings.resurrect
            && !crate::session::naming::is_ephemeral_session_name(&self.session_name)
            && (self.settings.resurrect_programs != crate::config::RestoreMode::Never
                || self.settings.resurrect_agents != crate::config::RestoreMode::Never)
            && !crate::platform::process::running_elevated()
    }

    /// Accept or refuse the program resume reports a pane's last output carried.
    pub(super) fn apply_program_resume_reports(
        &mut self,
        owner: Option<ClientId>,
        id: PaneId,
        generation: u64,
    ) {
        let Some(pane) = self.pane_mut(owner, id) else {
            return;
        };
        if pane.generation != generation {
            return;
        }
        let events = pane.screen_without_change().drain_program_resume_events();
        let Some(root) = pane.pty.as_ref().and_then(tui_lipan::TerminalPty::pid) else {
            return;
        };
        if events.is_empty() || owner.is_some() {
            return;
        }
        let inspector = crate::platform::process::PlatformProcessInspector::default();
        let mut changed = false;
        for event in events {
            changed |= pane.program_resume.apply(
                event,
                root,
                crate::platform::process::pane_member,
                |pid| {
                    use crate::platform::process::ProcessInspector;
                    inspector
                        .process_cwd(pid)
                        .and_then(|cwd| cwd.into_os_string().into_string().ok())
                },
            );
        }
        if changed {
            self.mark_dirty();
        }
    }

    /// Drop records whose owners have exited, once a shutdown could no longer explain it.
    pub(super) fn reap_program_resume_records(&mut self) {
        let now = Instant::now();
        let mut changed = false;
        for pane in self.panes.values_mut() {
            if !pane.program_resume.is_empty() {
                changed |= pane.program_resume.reap(now);
            }
        }
        if changed {
            self.mark_dirty();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::program_resume::{ProgramResume, ProgramResumeRejection};

    const ROOT: u32 = 100;

    /// A pane whose first process is `ROOT`, running a shell `200` with `300` and `301` in it.
    fn member(pid: u32, root: u32) -> Option<PaneMember> {
        assert_eq!(root, ROOT);
        let lineage = match pid {
            100 => vec![100],
            200 => vec![200, 100],
            300 => vec![300, 200, 100],
            301 => vec![301, 200, 100],
            _ => return None,
        };
        Some(PaneMember {
            started: Some(u64::from(pid) * 10),
            lineage,
        })
    }

    fn set(pid: u32, time: u64, argv: &[&str]) -> ProgramResumeEvent {
        ProgramResumeEvent::Verified(VerifiedProgramResume {
            pid,
            time,
            action: ProgramResumeAction::Set(ProgramResume::new(argv.iter().copied())),
        })
    }

    fn clear(pid: u32, time: u64) -> ProgramResumeEvent {
        ProgramResumeEvent::Verified(VerifiedProgramResume {
            pid,
            time,
            action: ProgramResumeAction::Clear,
        })
    }

    fn apply(state: &mut PaneProgramResume, event: ProgramResumeEvent) -> bool {
        state.apply(event, ROOT, member, |pid| Some(format!("/proc-cwd/{pid}")))
    }

    fn candidate(state: &PaneProgramResume) -> Option<Vec<String>> {
        state
            .candidate(Instant::now())
            .map(|record| record.argv.clone())
    }

    #[test]
    fn only_the_panes_own_processes_can_own_a_record() {
        let mut state = PaneProgramResume::default();
        // Any token holder can name any PID: one outside this pane's tree is refused.
        assert!(!apply(&mut state, set(999, 10, &["evil"])));
        assert_eq!(candidate(&state), None);
        assert!(apply(&mut state, set(300, 10, &["lazygit"])));
        let record = state.candidate(Instant::now()).unwrap();
        assert_eq!(record.cwd.as_deref(), Some("/proc-cwd/300"));
        assert!(!record.cwd_reported);
        assert_eq!(record.started, Some(3000));
    }

    #[test]
    fn an_older_report_never_replaces_a_newer_one_even_after_a_clear() {
        let mut state = PaneProgramResume::default();
        apply(&mut state, set(300, 20, &["nvim", "-S", "new"]));
        assert!(!apply(&mut state, set(300, 19, &["nvim", "-S", "old"])));
        assert_eq!(candidate(&state).unwrap()[2], "new");
        // A report in the same second still lands: it was made after the last one.
        assert!(apply(
            &mut state,
            set(300, 20, &["nvim", "-S", "same-second"])
        ));
        assert!(apply(&mut state, clear(300, 21)));
        assert!(!apply(
            &mut state,
            set(300, 20, &["nvim", "-S", "replayed"])
        ));
        assert_eq!(candidate(&state), None);
    }

    #[test]
    fn a_rejected_report_removes_its_owners_record() {
        let mut state = PaneProgramResume::default();
        apply(&mut state, set(300, 10, &["lazygit"]));
        apply(&mut state, set(301, 10, &["htop"]));
        assert!(apply(
            &mut state,
            ProgramResumeEvent::Rejected {
                pid: Some(300),
                reason: ProgramResumeRejection::TooManyArguments,
            }
        ));
        assert_eq!(candidate(&state).unwrap(), ["htop"]);
        assert!(!apply(
            &mut state,
            ProgramResumeEvent::Rejected {
                pid: None,
                reason: ProgramResumeRejection::InvalidValue,
            }
        ));
    }

    #[test]
    fn an_ancestors_record_speaks_for_the_pane_over_its_descendants() {
        let mut state = PaneProgramResume::default();
        apply(&mut state, set(200, 10, &["resume-wrap", "ssh", "devbox"]));
        apply(&mut state, set(300, 11, &["ssh", "devbox"]));
        assert_eq!(candidate(&state).unwrap()[0], "resume-wrap");
        // Two unrelated records: the newest.
        apply(&mut state, clear(200, 12));
        apply(&mut state, set(301, 13, &["htop"]));
        assert_eq!(candidate(&state).unwrap(), ["htop"]);
    }

    #[test]
    fn a_record_outlives_its_owner_only_through_the_exit_grace() {
        let mut state = PaneProgramResume::default();
        apply(&mut state, set(300, 10, &["lazygit"]));
        let exited = Instant::now();
        state.records[0].exited_at = Some(exited);
        // A shutdown just after the owner went still keeps it.
        assert!(state.candidate(exited + EXIT_GRACE).is_some());
        assert!(state.candidate(exited + EXIT_GRACE * 2).is_none());
        assert!(state.reap(exited + EXIT_GRACE * 2));
        assert!(state.is_empty());
    }

    /// Which setting applies to a report depends on what it runs, so a pane gets a token while
    /// either lets a reported command come back.
    #[test]
    fn a_pane_gets_a_token_while_either_setting_resumes_reported_commands() {
        use crate::config::RestoreMode::{Hold, Never};
        if crate::platform::process::running_elevated() {
            // An elevated server offers no token at all (CI's Windows runners are elevated).
            return;
        }
        let offers = |programs, agents| {
            SessionServer::new_named_with_settings(
                "dev",
                super::super::ServerSettings {
                    resurrect: true,
                    resurrect_programs: programs,
                    resurrect_agents: agents,
                    ..Default::default()
                },
            )
            .offers_program_resume(None)
        };
        assert!(
            offers(Never, Hold),
            "an agent may still report how to resume"
        );
        assert!(offers(Hold, Never));
        assert!(!offers(Never, Never));
    }

    #[test]
    fn a_resumed_command_is_kept_only_once_it_has_run_for_a_while() {
        let mut state = PaneProgramResume::default();
        apply(&mut state, set(300, 10, &["lazygit"]));
        let record = state.candidate(Instant::now()).unwrap().clone();
        state.adopt(record, member(100, ROOT).unwrap());
        // A resumed program reports again as it starts; that does not end the probation.
        apply(&mut state, set(100, 20, &["lazygit", "--resumed"]));
        let now = Instant::now();
        assert!(state.candidate(now).is_none());
        let kept = state.candidate(now + RESUME_PROBATION).unwrap();
        assert_eq!(
            (kept.pid, kept.argv.as_slice()),
            (
                100,
                ["lazygit".to_string(), "--resumed".to_string()].as_slice()
            )
        );
    }
}
