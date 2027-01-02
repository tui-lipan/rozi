//! Recognizing an agent behind a pane, and reading what state it is in.
//!
//! Everything the detector knows is a [`definition::AgentDefinition`]: which process is this
//! agent, and what its screen looks like when it is working, blocked, or waiting for you. The
//! agents Rozi ships are written in that same format (`builtin.toml`) and merged with the ones you
//! declare in `config.toml` or install with an extension, so teaching Rozi about a new CLI tool is
//! a table, not a plugin process. See `docs/agents.md`.

mod catalog;
mod definition;
mod draft;
#[cfg(test)]
pub(crate) mod fixtures;
mod process;
mod question;
mod reset;
mod spec;

pub use catalog::AgentCatalog;
pub use definition::{
    AgentDefinition, AgentDetectionInput, AgentHistory, AgentStateOutcome, AgentStateRule,
    FOOTER_ROWS, LaunchPrompt, MatchScope, MatchSource, Pattern,
};
pub(crate) use draft::holds_draft;
pub(crate) use question::{Axis, ScreenOption, ScreenQuestion};
pub use spec::{AgentMatchSpec, AgentOrigin, AgentSpec, AgentStateSpec, build_definitions};

use crate::platform::process::{AgentProcessSet, ForegroundProcess};
use crate::session::protocol::{AgentIdentity, DetectedAgentState};

#[cfg(test)]
use definition::evaluate;
use definition::{evaluate_with_blocker, outranking_rules};
use process::identify_set;

/// Whether an OSC 7501 `app` names the agent `agent_id`: its definition ID, or a name the agent
/// catalog knows it by (`claude-code` for `claude`).
pub fn program_status_names_agent(app: &str, agent_id: &str) -> bool {
    agent_id.eq_ignore_ascii_case(app)
        || AgentCatalog::shared_builtin()
            .by_name(app)
            .is_some_and(|definition| definition.id() == agent_id)
}

/// What the agent `agent_id` says about itself over OSC 7501: the most urgent of the records it
/// reported after report order `after`, its child records included, since they inherit its `app`.
pub fn agent_program_status<'a>(
    snapshot: &'a tui_lipan::ProgramStatusSnapshot,
    agent_id: &str,
    after: u64,
) -> Option<&'a tui_lipan::ProgramStatusRecord> {
    crate::session::protocol::most_urgent_program_status(snapshot.records.iter().filter(|record| {
        record.updated > after
            && snapshot
                .app_for(record)
                .is_some_and(|app| program_status_names_agent(app, agent_id))
    }))
}

/// Whether Claude's own OSC 7501 message says only background shells keep it `working`: its turn
/// is over, and `N shell(s) still running` took the place of what the turn was doing.
pub(crate) fn claude_waits_on_background_shells(message: &str) -> bool {
    static SHELLS_ONLY: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(r"^[1-9]\d* shells? still running$")
            .expect("valid Claude background shell message pattern")
    });
    SHELLS_ONLY.is_match(message.trim())
}

/// What Claude's live screen says about a turn while a background shell keeps its OSC 7501 report
/// at `working`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaudeTurn {
    /// A spinner in the title, an interrupt or cancel hint, a live activity row, or a dialog.
    Running,
    /// The prompt's footer counts background shells and offers `↓ to manage` them.
    Finished,
    /// Neither. Claude drops `↓ to manage` from the footer while the prompt holds a draft.
    Unknown,
}

/// Read [`ClaudeTurn`] from the prompt, its footer, and the rows right above it.
///
/// Reading the prompt instead of requiring a `✻ … still running` summary directly above it handles
/// hints above the divider, multi-line recaps, `/clear`, prompt suggestions on `❯`, default
/// permission mode, and multi-line footers.
pub(crate) fn claude_turn_on_screen(
    snapshot: &tui_lipan::TerminalRenderSnapshot,
    title: &str,
) -> ClaudeTurn {
    static LIVE_SHELLS: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(r"\b[1-9]\d* shells?\b").expect("valid Claude shell counter pattern")
    });
    static LIVE_ACTIVITY: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(r"^\s*[*·✢✶✻✽]\s+\S.*…(?:\s+\(\d+[smh](?:\s|·)|\s*$)")
            .expect("valid Claude live activity pattern")
    });
    static COMPLETED_SUMMARY: std::sync::LazyLock<regex_lite::Regex> =
        std::sync::LazyLock::new(|| {
            regex_lite::Regex::new(r"^\s*✻\s+\S.*\bfor\s+\d+")
                .expect("valid Claude completed summary pattern")
        });
    static OPTION_CURSOR: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(r"^\s*❯\s*\d+\. ").expect("valid Claude option cursor pattern")
    });
    const ACTIVE_HINTS: &[&str] = &[
        "esc to interrupt",
        "esc again to interrupt",
        "press esc to interrupt",
        "ctrl+c to interrupt",
        "esc interrupt",
        "esc to cancel",
    ];
    let active_title = title
        .chars()
        .next()
        .is_some_and(|ch| matches!(ch, '◐'..='◓' | '\u{2800}'..='\u{28ff}'));
    if active_title {
        return ClaudeTurn::Running;
    }
    let screen = logical_screen_text(snapshot);
    let lines: Vec<&str> = screen
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let divider = |line: &str| line.starts_with("────────");
    // The prompt sits between the last two dividers, with a draft of any height in it. A draft
    // taller than the screen pushes the upper one off, and everything above the prompt with it.
    let Some(bottom) = lines
        .iter()
        .rposition(|line| divider(line))
        .filter(|bottom| lines.len() - bottom <= FOOTER_ROWS)
    else {
        return ClaudeTurn::Unknown;
    };
    let top = lines[..bottom].iter().rposition(|line| divider(line));
    let prompt = &lines[top.map_or(0, |top| top + 1)..bottom];
    let below = lines[bottom + 1..].join("\n").to_lowercase();
    if ACTIVE_HINTS.iter().any(|hint| below.contains(hint)) {
        return ClaudeTurn::Running;
    }
    // Inspect only the live region directly above the prompt, stopping at transcript boundaries so
    // earlier prompts, replies, or finished summaries never read as a running turn.
    for line in lines[..top.unwrap_or(0)].iter().rev().take(FOOTER_ROWS) {
        let start = line.trim_start();
        if start.starts_with('●') || start.starts_with('❯') || COMPLETED_SUMMARY.is_match(line)
        {
            break;
        }
        if LIVE_ACTIVITY.is_match(line) {
            return ClaudeTurn::Running;
        }
    }
    let at_prompt = top.is_some()
        && prompt.first().is_some_and(|line| {
            line.trim_start().starts_with('❯') && !OPTION_CURSOR.is_match(line)
        });
    if at_prompt && LIVE_SHELLS.is_match(&below) && below.contains("↓ to manage") {
        ClaudeTurn::Finished
    } else {
        ClaudeTurn::Unknown
    }
}

/// What one detection sweep saw.
///
/// Deliberately not [`crate::session::protocol::DetectedAgent`]: that type is the wire shape and
/// has no way to say "recognized the agent, learned nothing about its state". The server resolves
/// a `None` state against the pane's held state before anything leaves the process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentObservation {
    pub agent: std::sync::Arc<AgentIdentity>,
    pub state: Option<DetectedAgentState>,
    pub blocker: Option<std::sync::Arc<crate::session::protocol::AgentBlocker>>,
    /// The usage-limit notice on screen, including one whose reset has passed and which therefore
    /// decided neither the state nor the blocker.
    pub usage_limit: Option<UsageLimitNotice>,
}

/// A usage-limit notice, and when detection first saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UsageLimitSighting {
    /// The reset time as the agent displayed it.
    pub reset: Option<String>,
    pub seen: std::time::SystemTime,
}

/// A usage-limit notice on screen, and when it lifts if its reset time could be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UsageLimitNotice {
    pub sighting: UsageLimitSighting,
    pub lifts_at: Option<std::time::SystemTime>,
}

impl UsageLimitNotice {
    fn lifted(&self, now: std::time::SystemTime) -> bool {
        self.lifts_at.is_some_and(|at| at <= now)
    }
}

/// The wall clock a screen read checks usage-limit notices against.
///
/// Agents leave a usage-limit notice on screen after its reset passes, Codex in its transcript
/// above an idle composer. Read without a clock, that notice would block the pane forever.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LimitClock<'a> {
    pub now: std::time::SystemTime,
    /// The notice seen before. The same reset text keeps its first sighting, which is what a reset
    /// time without a date is read against.
    pub sighting: Option<&'a UsageLimitSighting>,
}

impl<'a> LimitClock<'a> {
    /// A clock that has seen no notice before.
    #[cfg(test)]
    pub(crate) fn now() -> Self {
        Self::with_sighting(None)
    }

    /// The clock for a pane that saw `sighting` before.
    pub(crate) fn with_sighting(sighting: Option<&'a UsageLimitSighting>) -> Self {
        Self {
            now: wall_now(),
            sighting,
        }
    }

    fn notice(&self, reset: Option<String>) -> UsageLimitNotice {
        let seen = self
            .sighting
            .filter(|sighting| sighting.reset == reset)
            .map_or(self.now, |sighting| sighting.seen);
        let lifts_at = reset
            .as_deref()
            .and_then(|reset| reset::lifts_at(reset, seen));
        UsageLimitNotice {
            sighting: UsageLimitSighting { reset, seen },
            lifts_at,
        }
    }
}

/// The wall-clock time usage-limit notices are read against.
///
/// Agents print their reset times as wall-clock text, so tests would read the captured `2pm`
/// differently by time of day. Under test this is a fixed morning, before every captured reset,
/// unless a test moves it with [`set_test_wall_clock`].
pub(crate) fn wall_now() -> std::time::SystemTime {
    #[cfg(test)]
    return TEST_WALL_CLOCK.with(std::cell::Cell::get);
    #[cfg(not(test))]
    std::time::SystemTime::now()
}

#[cfg(test)]
thread_local! {
    static TEST_WALL_CLOCK: std::cell::Cell<std::time::SystemTime> =
        std::cell::Cell::new(test_local_time("2026-11-24 09:30"));
}

/// Move this thread's [`wall_now`].
#[cfg(test)]
pub(crate) fn set_test_wall_clock(now: std::time::SystemTime) {
    TEST_WALL_CLOCK.with(|clock| clock.set(now));
}

/// A local `YYYY-MM-DD HH:MM` time.
#[cfg(test)]
pub(crate) fn test_local_time(text: &str) -> std::time::SystemTime {
    use chrono::TimeZone;
    let naive = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").expect("test time");
    chrono::Local
        .from_local_datetime(&naive)
        .earliest()
        .expect("unambiguous local time")
        .into()
}

/// What the live screen shows that outranks an agent's own report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ScreenBlock {
    /// A dialog: typing would answer it rather than reach the composer.
    Dialog,
    /// A usage-limit notice that has not lifted. The composer still takes typing, but no turn can
    /// run until the limit resets.
    UsageLimit(std::sync::Arc<crate::session::protocol::AgentBlocker>),
}

/// Which agent is running behind a pane, and the process in `set` that is it.
///
/// The expensive half of detection: naming the program means walking the host's process table for
/// this pane's processes, so callers cache the answer rather than asking every poll.
/// `shell_program` is the program the pane's shell reports running, if any.
pub(crate) fn identify<'a, 's>(
    catalog: &'a AgentCatalog,
    set: Option<&'s AgentProcessSet>,
    shell_program: Option<&str>,
) -> Option<(&'a AgentDefinition, &'s ForegroundProcess)> {
    identify_set(catalog, set?, shell_program)
}

/// Whether a process with this executable name is worth reading the arguments of: one that
/// [`is_agent_process`] could recognize once they are read. A cheap filter, never a match.
pub(crate) fn may_be_agent_image(catalog: &AgentCatalog, image: &str) -> bool {
    process::may_be_agent_image(catalog, image)
}

/// Whether `process` is recognizable as some agent by its own name, path or arguments, leaving
/// aside any hint.
pub(crate) fn is_agent_process(catalog: &AgentCatalog, process: &ForegroundProcess) -> bool {
    process::identify_process(catalog, process).is_some()
}

/// Whether `process` is the agent `id` by its own name or path, rather than only because a hint
/// said so. A hint names the agent from the pane's environment, which is true of the shell that
/// will launch it as much as of the agent itself.
pub(crate) fn process_is_agent(
    catalog: &AgentCatalog,
    process: &ForegroundProcess,
    id: &str,
) -> bool {
    process::identify_process(catalog, process).is_some_and(|(definition, _)| definition.id() == id)
}

pub(crate) use process::{is_hook_agent_process, launches_hook_agent};

/// Whether `process`, the agent `definition` names, was launched with a prompt to work on.
///
/// The agent's own arguments follow the first argv element that names it, which skips a runtime
/// such as `node` in front of a package script. A process that never names the agent, such as the
/// shell a hint stands in for, carries no prompt.
pub(crate) fn launch_carries_prompt(
    catalog: &AgentCatalog,
    definition: &AgentDefinition,
    process: &ForegroundProcess,
) -> bool {
    let Some(rule) = &definition.launch_prompt else {
        return false;
    };
    let names_agent = |value: &str| {
        catalog
            .by_name(value)
            .or_else(|| catalog.by_path(value))
            .is_some_and(|candidate| candidate.id() == definition.id())
    };
    process
        .argv
        .iter()
        .position(|argument| names_agent(argument))
        .is_some_and(|program| rule.matches(&process.argv[program + 1..]))
}

/// Visible terminal text with terminal soft-wrapped rows rejoined into logical lines.
///
/// Explicit line breaks (such as an agent's own word-wrapping) stay `\n`; only rows the terminal
/// emulator itself overflowed into the next row are concatenated directly so narrow-pane wraps
/// cannot split words, numbers, or anchors mid-token.
fn logical_screen_text(snapshot: &tui_lipan::TerminalRenderSnapshot) -> std::borrow::Cow<'_, str> {
    if !snapshot.wrapped_rows.iter().any(|&wrapped| wrapped) {
        return std::borrow::Cow::Borrowed(snapshot.text.as_ref());
    }
    let mut unwrapped = String::with_capacity(snapshot.text.len());
    for (index, row) in snapshot.text.split('\n').enumerate() {
        if index > 0
            && !snapshot
                .wrapped_rows
                .get(index - 1)
                .copied()
                .unwrap_or(false)
        {
            unwrapped.push('\n');
        }
        unwrapped.push_str(row);
    }
    std::borrow::Cow::Owned(unwrapped)
}

/// The last [`FOOTER_ROWS`] non-empty *physical* terminal rows, with terminal soft-wraps rejoined
/// within that window.
///
/// Bounding the footer by physical rows keeps a single long wrapped paragraph from shrinking to one
/// logical line and pulling historical dialogs (such as Cursor's answered trust prompt) back into
/// the footer, while still matching live footer phrases that wrap across rows inside the window.
fn logical_footer_text(snapshot: &tui_lipan::TerminalRenderSnapshot) -> String {
    let rows: Vec<&str> = snapshot.text.split('\n').collect();
    let mut kept: Vec<usize> = rows
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, row)| !row.trim().is_empty())
        .take(FOOTER_ROWS)
        .map(|(index, _)| index)
        .collect();
    kept.reverse();
    let mut footer = String::new();
    for (position, &row_index) in kept.iter().enumerate() {
        if position > 0 {
            let prev = kept[position - 1];
            let continued =
                prev + 1 == row_index && snapshot.wrapped_rows.get(prev).copied().unwrap_or(false);
            if !continued {
                footer.push('\n');
            }
        }
        footer.push_str(rows[row_index]);
    }
    footer
}

/// What an already-identified agent is doing right now, reading a terminal snapshot with
/// soft-wrapped rows rejoined while preserving the physical-row footer window.
pub(crate) fn observe_snapshot(
    catalog: &AgentCatalog,
    definition: &AgentDefinition,
    snapshot: &tui_lipan::TerminalRenderSnapshot,
    title: &str,
    clock: LimitClock<'_>,
) -> AgentObservation {
    let screen = logical_screen_text(snapshot);
    let footer = logical_footer_text(snapshot);
    observe_parts(catalog, definition, screen.as_ref(), &footer, title, clock)
}

/// What an already-identified agent is doing right now.
///
/// The cheap half: a lowercase and a handful of patterns over text the pane already keeps
/// rendered, with no process table involved. Reading a run's *state* therefore costs nothing like
/// finding out *whose* run it is, which is why the two are separately paced.
#[cfg(test)]
pub(crate) fn observe(
    catalog: &AgentCatalog,
    definition: &AgentDefinition,
    screen: &str,
    title: &str,
) -> AgentObservation {
    let footer = definition::footer_text(screen);
    observe_parts(
        catalog,
        definition,
        screen,
        &footer,
        title,
        LimitClock::now(),
    )
}

/// The screen and footer as a rule reads them, beside the original text a blocker's details are
/// taken from.
struct ScreenText<'a> {
    screen: &'a str,
    footer: &'a str,
    lower_screen: String,
    lower_footer: String,
    lower_title: String,
}

impl<'a> ScreenText<'a> {
    fn new(screen: &'a str, footer: &'a str, title: &str) -> Self {
        Self {
            screen,
            footer,
            lower_screen: screen.to_lowercase(),
            lower_footer: footer.to_lowercase(),
            lower_title: title.to_lowercase(),
        }
    }

    fn input(&self) -> AgentDetectionInput<'_> {
        AgentDetectionInput {
            screen: &self.lower_screen,
            title: &self.lower_title,
        }
    }

    /// The reset time the usage-limit notice `rule` matched displays.
    fn usage_limit_reset(&self, rule: &AgentStateRule) -> Option<String> {
        let warning = rule.matched_screen_tail(
            self.screen,
            self.footer,
            &self.lower_screen,
            &self.lower_footer,
        )?;
        usage_limit_reset(&warning)
    }
}

fn observe_parts(
    catalog: &AgentCatalog,
    definition: &AgentDefinition,
    screen: &str,
    footer: &str,
    title: &str,
    clock: LimitClock<'_>,
) -> AgentObservation {
    let text = ScreenText::new(screen, footer, title);
    let evaluate = |skip_usage_limit| {
        evaluate_with_blocker(
            definition,
            catalog.base(),
            text.input(),
            &text.lower_footer,
            skip_usage_limit,
        )
    };
    let (mut state, mut blocker_rule) = evaluate(false);
    let usage_limit = blocker_rule
        .filter(|rule| rule.is_usage_limit())
        .map(|rule| clock.notice(text.usage_limit_reset(rule)));
    // A notice left on screen past its reset says nothing about the agent any more.
    if let Some(notice) = usage_limit.as_ref()
        && notice.lifted(clock.now)
    {
        (state, blocker_rule) = evaluate(true);
    }
    let blocker = blocker_rule.and_then(|rule| {
        let kind = rule.blocker.as_deref()?;
        let reset = rule
            .is_usage_limit()
            .then(|| usage_limit.as_ref()?.sighting.reset.clone())
            .flatten();
        Some(std::sync::Arc::new(
            crate::session::protocol::AgentBlocker {
                kind: kind.into(),
                reset,
            },
        ))
    });
    AgentObservation {
        agent: definition.identity.clone(),
        state,
        blocker,
        usage_limit,
    }
}

/// The reset time a usage-limit warning displays: Claude's `limit resets 2pm` status line,
/// Antigravity's `Resets in 2h17m49s.`, or the `try again at …` that ends Codex's warning sentence,
/// which a narrow pane can word-wrap across lines.
fn usage_limit_reset(warning: &str) -> Option<String> {
    if let Some((_, time)) = warning
        .lines()
        .find_map(|line| line.split_once("limit resets "))
    {
        let time = time.split_once(" · ").map_or(time, |(time, _)| time);
        return crate::session::protocol::clean_pane_text(time, 80);
    }
    let joined = warning
        .lines()
        .take_while(|line| !line.starts_with(['›', '>']))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if let Some((_, delay)) = joined.split_once("Resets in ") {
        let delay = delay.split_once(". ").map_or(delay, |(delay, _)| delay);
        return crate::session::protocol::clean_pane_text(
            &format!("in {}", delay.trim().trim_end_matches('.')),
            80,
        );
    }
    let (_, rest) = joined.split_once("try again at ")?;
    let time = rest.split_once(". ").map_or(rest, |(time, _)| time);
    crate::session::protocol::clean_pane_text(time.trim_end_matches('.'), 80)
}

/// What the visible terminal snapshot shows that blocks automated input regardless of the agent
/// report.
pub(crate) fn screen_block_snapshot(
    definition: &AgentDefinition,
    snapshot: &tui_lipan::TerminalRenderSnapshot,
    title: &str,
    clock: LimitClock<'_>,
) -> Option<ScreenBlock> {
    let screen = logical_screen_text(snapshot);
    let footer = logical_footer_text(snapshot);
    screen_block_parts(definition, &screen, &footer, title, clock)
}

fn screen_block_parts(
    definition: &AgentDefinition,
    screen: &str,
    footer: &str,
    title: &str,
    clock: LimitClock<'_>,
) -> Option<ScreenBlock> {
    let text = ScreenText::new(screen, footer, title);
    let mut usage_limit = None;
    for rule in outranking_rules(definition, text.input(), &text.lower_footer) {
        if !rule.is_usage_limit() {
            return Some(ScreenBlock::Dialog);
        }
        let notice = clock.notice(text.usage_limit_reset(rule));
        if usage_limit.is_none() && !notice.lifted(clock.now) {
            usage_limit = Some(ScreenBlock::UsageLimit(std::sync::Arc::new(
                crate::session::protocol::AgentBlocker {
                    kind: crate::session::protocol::AgentBlocker::USAGE_LIMIT.into(),
                    reset: notice.sighting.reset,
                },
            )));
        }
    }
    usage_limit
}

/// Whether the visible screen blocks automated input regardless of the agent report.
#[cfg(test)]
pub(crate) fn blocked_screen_outranks_reports(
    definition: &AgentDefinition,
    screen: &str,
    title: &str,
) -> bool {
    let footer = definition::footer_text(screen);
    screen_block_parts(definition, screen, &footer, title, LimitClock::now()).is_some()
}

/// Whether a Claude Code CLI is on `PATH`, using the same name vocabulary as pane detection.
pub(crate) fn claude_cli_available() -> bool {
    process::agent_on_path(
        &AgentCatalog::builtin(),
        "claude",
        &["claude", "claude-code"],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::process::{ForegroundJob, ForegroundProcess};

    fn process(pid: u32, name: &str, argv: &[&str], hint: Option<&str>) -> ForegroundProcess {
        ForegroundProcess {
            pid,
            started: None,
            name: name.into(),
            executable: None,
            argv: argv.iter().map(|value| (*value).into()).collect(),
            agent_hint: hint.map(str::to_string),
        }
    }

    fn job(process_group_id: u32, processes: Vec<ForegroundProcess>) -> ForegroundJob {
        ForegroundJob {
            process_group_id,
            processes,
        }
    }

    fn catalog() -> AgentCatalog {
        AgentCatalog::builtin()
    }

    fn identify(process: &ForegroundProcess) -> Option<(String, bool)> {
        let catalog = catalog();
        process::identify_process(&catalog, process)
            .map(|(definition, wrapped)| (definition.id().to_string(), wrapped))
    }

    fn identify_group(job: &ForegroundJob) -> Option<String> {
        let catalog = catalog();
        let set = AgentProcessSet::from_foreground_job(job);
        identify_set(&catalog, &set, None).map(|(definition, _)| definition.id().to_string())
    }

    #[test]
    fn builtins_resume_their_native_conversation() {
        let catalog = catalog();
        for (id, expected) in [
            ("claude", ["claude", "--resume", "thread id"]),
            ("codex", ["codex", "resume", "thread id"]),
            ("opencode", ["opencode", "--session", "thread id"]),
            ("antigravity", ["agy", "--conversation", "thread id"]),
        ] {
            let definition = catalog.by_id(id).expect("built-in agent exists");
            assert_eq!(
                definition.resume_command("thread id"),
                Some(expected.map(String::from).to_vec()),
                "{id}"
            );
        }
    }

    /// Codex's hooks only run under `--no-daemon`, and resuming without it stops them reporting.
    #[test]
    fn a_codex_conversation_its_hooks_reported_resumes_without_the_daemon() {
        let catalog = catalog();
        let codex = catalog.by_id("codex").expect("built-in agent exists");
        assert_eq!(
            codex.reported_resume_command("thread id"),
            Some(
                ["codex", "resume", "--no-daemon", "thread id"]
                    .map(String::from)
                    .to_vec()
            )
        );
    }

    /// Both halves of detection in one call, the way a pane's first poll runs them.
    fn detect(
        catalog: &AgentCatalog,
        job: Option<&ForegroundJob>,
        screen: &str,
        title: &str,
    ) -> Option<AgentObservation> {
        let set = job.map(AgentProcessSet::from_foreground_job);
        let (definition, _) = super::identify(catalog, set.as_ref(), None)?;
        Some(observe(catalog, definition, screen, title))
    }

    /// The state the built-in definition for `id` reads out of one screen and title.
    fn detect_state(id: &str, screen: &str, title: &str) -> Option<DetectedAgentState> {
        let catalog = catalog();
        let definition = catalog.by_id(id).expect("built-in agent exists");
        evaluate(
            definition,
            catalog.base(),
            AgentDetectionInput {
                screen: &screen.to_lowercase(),
                title: &title.to_lowercase(),
            },
        )
    }

    #[test]
    fn identifies_node_python_shell_and_package_wrappers() {
        for (name, argv, expected) in [
            (
                "node",
                vec!["node", "/opt/node_modules/@anthropic-ai/claude-code/cli.js"],
                "claude",
            ),
            ("python3", vec!["python3", "/tools/aider-chat.py"], "aider"),
            (
                "bash",
                vec!["bash", "-c", "opencode --continue"],
                "opencode",
            ),
            ("npx", vec!["npx", "@openai/codex"], "codex"),
        ] {
            assert_eq!(
                identify(&process(10, name, &argv, None)).map(|value| value.0),
                Some(expected.to_string())
            );
        }
    }

    #[test]
    fn explicit_hint_wins_and_nonleader_agent_beats_plain_leader() {
        let hinted = job(
            10,
            vec![process(10, "opaque", &["opaque"], Some("kimi-code"))],
        );
        assert_eq!(identify_group(&hinted), Some("kimi".to_string()));
        let wrapped = job(
            10,
            vec![
                process(10, "bash", &["bash"], None),
                process(11, "node", &["node", "/usr/bin/opencode"], None),
            ],
        );
        assert_eq!(identify_group(&wrapped), Some("opencode".to_string()));
    }

    /// A Windows pane's descendant tree, the pane shell first: `(pid, parent, argv)`.
    fn tree(processes: &[(u32, Option<u32>, &[&str])]) -> AgentProcessSet {
        use crate::platform::process::{ObservedProcess, ProcessTopology};
        AgentProcessSet {
            root_pid: processes[0].0,
            topology: ProcessTopology::DescendantTree,
            complete: true,
            processes: processes
                .iter()
                .map(|&(pid, parent_pid, argv)| ObservedProcess {
                    process: process(pid, argv[0], argv, None),
                    parent_pid,
                })
                .collect(),
        }
    }

    fn identify_tree(set: &AgentProcessSet, shell_program: Option<&str>) -> Option<(String, u32)> {
        let catalog = catalog();
        super::identify(&catalog, Some(set), shell_program)
            .map(|(definition, process)| (definition.id().to_string(), process.pid))
    }

    #[test]
    fn a_descendant_tree_names_the_outermost_process_of_its_one_agent() {
        let cli = r"C:\Users\u\AppData\Roaming\npm\node_modules\pi-coding-agent\dist\cli.js";
        let pi = tree(&[
            (1, None, &["pwsh.exe"]),
            (2, Some(1), &[r"C:\Program Files\nodejs\node.exe", cli]),
            (3, Some(2), &["node.exe", cli, "--worker"]),
            (4, Some(3), &["rg.exe"]),
        ]);
        assert_eq!(identify_tree(&pi, None), Some(("pi".into(), 2)));

        // Cut off at the walk's cap, the rest of the tree could hold the agent in use.
        let cut = AgentProcessSet {
            complete: false,
            ..pi
        };
        assert_eq!(identify_tree(&cut, None), None);
        assert_eq!(identify_tree(&cut, Some("pi")), Some(("pi".into(), 2)));
    }

    /// Nothing in a tree says which of two unrelated agents holds the terminal, such as a
    /// background job beside the one in use, unless the shell reported which it started.
    #[test]
    fn agents_in_unrelated_branches_name_nothing_unless_the_shell_says_which() {
        let set = tree(&[
            (1, None, &["powershell.exe"]),
            (2, Some(1), &["codex.exe"]),
            (
                3,
                Some(1),
                &["node.exe", "/npm/@anthropic-ai/claude-code/cli.js"],
            ),
        ]);
        assert_eq!(identify_tree(&set, None), None);
        assert_eq!(identify_tree(&set, Some("npx")), None);
        assert_eq!(
            identify_tree(&set, Some("claude")),
            Some(("claude".into(), 3))
        );
    }

    #[test]
    fn identifies_an_agent_invoked_through_an_unrelated_alias() {
        let mut aliased = process(10, "cl", &["cl"], None);
        aliased.executable = Some("/work/target/release/opencode-tui".into());
        assert_eq!(identify(&aliased), Some(("opencode".to_string(), false)));
    }

    #[test]
    fn detect_reports_the_definitions_public_identity() {
        let catalog = catalog();
        let observed = detect(
            &catalog,
            Some(&job(10, vec![process(10, "claude", &["claude"], None)])),
            "",
            "⠋ Working",
        )
        .expect("claude is detected");
        assert_eq!(observed.agent.id, "claude");
        assert_eq!(observed.agent.label, "Claude Code");
        assert_eq!(observed.state, Some(DetectedAgentState::Working));
    }

    #[test]
    fn screen_states_use_blocked_precedence_and_working_evidence() {
        assert_eq!(
            detect_state("codex", "Do you want to proceed?", "codex ⠹ working"),
            Some(DetectedAgentState::Blocked)
        );
        assert_eq!(
            detect_state("claude", "", "⠋ Working"),
            Some(DetectedAgentState::Working)
        );
        assert_eq!(
            detect_state("opencode", "esc to interrupt", ""),
            Some(DetectedAgentState::Working)
        );
        // OpenCode's actual footer spelling, captured from 1.18.16: no "to".
        assert_eq!(
            detect_state("opencode", "  ■■■⬝⬝⬝⬝⬝  esc interrupt", ""),
            Some(DetectedAgentState::Working)
        );
        assert_eq!(
            detect_state("opencode", "status  ■⬝■⬝■", ""),
            Some(DetectedAgentState::Working)
        );
        for screen in [
            "Choose a target\nType your own answer\n↑↓ select  enter submit  esc dismiss",
            "Select checks (select all that apply)\nenter toggle  esc dismiss",
            "Question 1  Question 2  Confirm\nenter confirm  esc dismiss",
            "Review\nScope: (not answered)\nenter submit  esc dismiss",
        ] {
            assert_eq!(
                detect_state("opencode", screen, ""),
                Some(DetectedAgentState::Blocked),
                "question chrome should be blocked: {screen:?}"
            );
        }
        assert_eq!(
            detect_state("opencode", "enter submit", ""),
            Some(DetectedAgentState::Idle),
            "a generic submit hint is not enough to identify the question dialog"
        );
        assert_eq!(
            detect_state("opencode", "log output quoting `esc dismiss`", ""),
            Some(DetectedAgentState::Idle),
            "a transcript quoting one footer token is not a live question dialog"
        );
        assert_eq!(
            detect_state("goose", "plain screen", ""),
            Some(DetectedAgentState::Idle)
        );
    }

    #[test]
    fn claude_approval_dialogs_block_over_any_working_evidence() {
        // Captured from the plan dialog, which is what a finished plan-mode run stops on.
        let plan = "\
   Ready to code?

   Here is Claude's plan:
   ...
   Claude has written up a plan and is ready to execute. Would you like to proceed?

   ❯ 1. Yes, and bypass permissions
     2. Yes, manually approve edits
     3. Tell Claude what to change";
        assert_eq!(
            detect_state("claude", plan, "⠋ Investigate agent state"),
            Some(DetectedAgentState::Blocked)
        );
        let edit = "Do you want to make this edit to agent_detection.rs?\n❯ 1. Yes\n  2. No";
        assert_eq!(
            detect_state("claude", edit, "⠋ Investigate agent state"),
            Some(DetectedAgentState::Blocked)
        );
        // Arrowing down the list moves the cursor; the dialog is still waiting.
        assert_eq!(
            detect_state("claude", &plan.replace("❯ 1.", "  1.\n   ❯ 2."), ""),
            Some(DetectedAgentState::Blocked)
        );
        assert_eq!(
            detect_state("opencode", plan, ""),
            Some(DetectedAgentState::Idle),
            "Claude's dialog shape must not classify another agent's screen"
        );
    }

    #[test]
    fn a_claude_pane_that_only_discusses_approvals_keeps_working() {
        // Reduced from a pane that read as blocked while it was working: this detector under
        // review, quoting every question it used to match, with no dialog open. It is also why
        // the built-in `claude` definition sets `base = false` - the shared blocked vocabulary
        // matches this transcript on sight.
        let transcript = "\
● Checking the captured pane against each pattern:

  'do you want to proceed?' -> False
  'would you like to proceed?' -> True
  Ready to code? appears only in the plan dialog, whose first option reads 1. Yes

❯ Do you want to proceed with the commit?

  ⠋ Deciding… (esc to interrupt)";
        assert_eq!(
            detect_state("claude", transcript, "⠋ Fix agent state detection"),
            Some(DetectedAgentState::Working)
        );
    }

    #[test]
    fn claude_usage_limit_text_above_an_idle_composer_does_not_block() {
        // Combine the captured quota transcript with idle chrome. The old error is still
        // within the footer search window, so matching the words alone would block input.
        let screen = "● Usage limit reached again · continuing automatically at 2pm · esc to cancel
  ⎿  You've hit your 5-hour limit · resets 2pm (Europe/Warsaw)
─────────────────────────────────────────────────────────────────
❯
─────────────────────────────────────────────────────────────────
  ⏸ manual mode on · ? for shortcuts · ← for agents";
        assert_eq!(
            detect_state("claude", screen, ""),
            Some(DetectedAgentState::Idle)
        );
        let catalog = AgentCatalog::builtin();
        let claude = catalog.by_id("claude").unwrap();
        assert!(!blocked_screen_outranks_reports(claude, screen, ""));
    }

    #[test]
    fn codex_usage_limit_counts_only_above_the_composer() {
        // The captured warning, wrapped as a narrow pane draws it: still live, reset intact.
        let live = "\
■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit
https://chatgpt.com/settings/usage to purchase more credits or try again at Nov 25th,
2026 8:11 PM.

› Ask Codex to do anything

  GPT-6.2-Sol medium · ~/Projects/rozi";
        let catalog = AgentCatalog::builtin();
        let codex = catalog.by_id("codex").unwrap();
        let observed = observe(&catalog, codex, live, "");
        assert_eq!(observed.state, Some(DetectedAgentState::Blocked));
        assert_eq!(
            observed.blocker.and_then(|blocker| blocker.reset.clone()),
            Some("Nov 25th, 2026 8:11 PM".into())
        );

        // After the limit lifts, a short turn leaves the old warning inside the footer window.
        let later = live.replace("› Ask Codex", "› Continue\n\n• Done.\n\n› Ask Codex");
        assert_eq!(
            detect_state("codex", &later, ""),
            Some(DetectedAgentState::Idle)
        );
        assert!(!blocked_screen_outranks_reports(codex, &later, ""));
    }

    /// Antigravity's quota warning stays in its transcript. Once a later turn runs, its `>` prompt sits
    /// below the warning, which then says nothing about the agent, though it is still in the footer.
    #[test]
    fn antigravity_quota_counts_only_above_the_composer() {
        let catalog = catalog();
        let agy = catalog.by_id("antigravity").unwrap();
        let pro = fixtures::antigravity_pro_quota();
        for live in [
            fixtures::captured_screen("antigravity", "usage-limit"),
            pro.clone(),
            pro.replace("Pro quota", "Pro\nquota")
                .replace("Resets in", "Resets\nin"),
        ] {
            let observed = observe(&catalog, agy, &live, "");
            assert_eq!(observed.state, Some(DetectedAgentState::Blocked));
            assert!(blocked_screen_outranks_reports(agy, &live, ""));
            let notice = observed.usage_limit.unwrap();
            assert_eq!(notice.sighting.reset.as_deref(), Some("in 2h17m49s"));
            let reset = LimitClock {
                now: notice.sighting.seen + std::time::Duration::from_secs(8_269),
                sighting: Some(&notice.sighting),
            };
            assert_eq!(notice.lifts_at, Some(reset.now));
            assert!(
                screen_block_parts(agy, &live, &definition::footer_text(&live), "", reset)
                    .is_none()
            );

            let later = live.replacen("\n─", "\n> try again\n\n  Hello!\n─", 1);
            assert_eq!(
                detect_state("antigravity", &later, ""),
                Some(DetectedAgentState::Idle)
            );
            assert!(!blocked_screen_outranks_reports(agy, &later, ""));
        }

        let no_reset = pro.replace(
            "Google AI Pro quota limit. Resets in 2h17m49s.",
            "quota limit.",
        );
        let blocker = observe(&catalog, agy, &no_reset, "").blocker.unwrap();
        assert!(blocker.is_usage_limit());
        assert_eq!(blocker.reset, None);
    }

    /// Narrow panes wrap Codex's warning, composer, and status chrome past the 8-row footer and
    /// split tokens across physical rows (`try ag\nain at`, `20\n26`, `8:\n11`, column-0 status
    /// continuations). Rejoining terminal soft-wrapped rows recovers the exact reset time across
    /// every width, and explicit word-wrapping at 30 and 40 columns stays readable without soft
    /// wraps too.
    #[test]
    fn codex_usage_limit_matches_across_narrow_pane_widths() {
        let catalog = AgentCatalog::builtin();
        let codex = catalog.by_id("codex").unwrap();

        let captured = "\
    + 458 lines (^t to expand)\r\n\
\r\n\
■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at Nov 25th, 2026 8:11 PM.\r\n\
\r\n\
\r\n\
› Ask Codex to do anything\r\n\
\r\n\
  GPT-6.2-Sol medium · ~/Projects/rozi-worktrees/fix-request-parent-await-race · Fix parent await race\r\n\
  ← for agents · ? for shortcuts   ⚠ 2 warnings · f2 to view";
        let later = captured.replace(
            "› Ask Codex",
            "› Continue\r\n\r\n• Done.\r\n\r\n› Ask Codex",
        );

        let assert_live = |label: &str, observed: AgentObservation, outranks: bool| {
            assert_eq!(
                observed.state,
                Some(DetectedAgentState::Blocked),
                "{label} should detect the usage limit"
            );
            let blocker = observed
                .blocker
                .as_deref()
                .unwrap_or_else(|| panic!("{label} missing blocker"));
            assert_eq!(blocker.kind, "usage-limit", "{label}");
            assert_eq!(
                blocker.reset.as_deref(),
                Some("Nov 25th, 2026 8:11 PM"),
                "{label} should keep the exact reset time"
            );
            assert!(outranks, "{label} should outrank reports");
        };

        let assert_historical = |label: &str, observed: AgentObservation, outranks: bool| {
            assert_eq!(
                observed.state,
                Some(DetectedAgentState::Idle),
                "{label} should ignore a historical warning after a later turn"
            );
            assert!(!outranks);
        };

        // Direct output at every width from 20 to 120 columns, hitting mid-word splits in
        // `usage limit`, `try again at`, `Nov 25th`, `2026`, and `8:11`.
        for cols in 20..=120u16 {
            let mut terminal = tui_lipan::TerminalScreen::new(60, cols, 0);
            terminal.process_bytes(captured.as_bytes());
            let snapshot = terminal.render_snapshot();
            assert_live(
                &format!("{cols}-col direct"),
                observe_snapshot(&catalog, codex, &snapshot, "", LimitClock::now()),
                screen_block_snapshot(codex, &snapshot, "", LimitClock::now()).is_some(),
            );

            let mut later_terminal = tui_lipan::TerminalScreen::new(60, cols, 0);
            later_terminal.process_bytes(later.as_bytes());
            let later_snapshot = later_terminal.render_snapshot();
            assert_historical(
                &format!("{cols}-col direct"),
                observe_snapshot(&catalog, codex, &later_snapshot, "", LimitClock::now()),
                screen_block_snapshot(codex, &later_snapshot, "", LimitClock::now()).is_some(),
            );
        }

        // Reflowing a wide screen whose prompt sits at the bottom down to each narrow width
        // preserves soft-wrap markers too.
        let bottom_captured = format!("{}{captured}", "\r\n".repeat(40));
        for cols in 20..=80u16 {
            let mut resized = tui_lipan::TerminalScreen::new(60, 120, 100);
            resized.process_bytes(bottom_captured.as_bytes());
            resized.resize(60, cols);
            let snapshot = resized.render_snapshot();
            assert_live(
                &format!("{cols}-col reflow"),
                observe_snapshot(&catalog, codex, &snapshot, "", LimitClock::now()),
                screen_block_snapshot(codex, &snapshot, "", LimitClock::now()).is_some(),
            );
        }

        // Explicit word-wrapped 40- and 30-column screens (no terminal soft-wrap flags), where the
        // warning still starts above the 8-row footer and status lines wrap onto column 0.
        let word_wrapped_40 = "\
    + 458 lines (^t to expand)

■ You’ve hit your usage limit. Upgrade
to Pro (https://chatgpt.com/explore/pro),
visit https://chatgpt.com/settings/usage
to purchase more credits or try again
at Nov 25th, 2026 8:11 PM.


› Ask Codex to do anything

  GPT-6.2-Sol medium · ~/Projects/rozi-w
orktrees/fix-request-parent-await-race ·
 Fix parent await race
  ← for agents · ? for shortcuts
        ⚠ 2 warnings · f2 to view";

        let word_wrapped_30 = "\
    + 458 lines (^t to expand)

■ You’ve hit your usage limit.
Upgrade to Pro
(https://chatgpt.com/explore/pro),
visit
https://chatgpt.com/settings/usage
to purchase more credits or
try again at Nov 25th, 2026
8:11 PM.


› Ask Codex to do anything

  GPT-6.2-Sol medium · ~/Proje
cts/rozi-worktrees/fix-request
-parent-await-race · Fix paren
t await race
  ← for agents · ? for shortcu
ts
                            ⚠
2 warnings · f2 to view";

        for (width, screen) in [(40, word_wrapped_40), (30, word_wrapped_30)] {
            assert_live(
                &format!("{width}-col word-wrapped"),
                observe(&catalog, codex, screen, ""),
                blocked_screen_outranks_reports(codex, screen, ""),
            );
            let later_wrapped =
                screen.replace("› Ask Codex", "› Continue\n\n• Done.\n\n› Ask Codex");
            assert_historical(
                &format!("{width}-col word-wrapped"),
                observe(&catalog, codex, &later_wrapped, ""),
                blocked_screen_outranks_reports(codex, &later_wrapped, ""),
            );
        }
    }

    /// Rejoining terminal soft-wraps must not shrink a long wrapped paragraph into one logical line
    /// and pull an older dialog back inside the 8-row footer window; live footer text wrapped
    /// within those 8 physical rows still matches whole.
    #[test]
    fn historical_trust_prompt_stays_outside_footer_after_long_wrapped_output() {
        let catalog = AgentCatalog::builtin();
        let cursor = catalog.by_id("cursor").unwrap();

        // One single logical line that soft-wraps across 10 physical rows at 30 columns: enough
        // physical rows to push the answered trust prompt out of the 8-row footer, even though it
        // collapses to one logical line when unwrapped.
        let long_paragraph = "word ".repeat(60);
        let screen_bytes = format!(
            "Do you trust the contents of this directory?\r\n{long_paragraph}\r\n› ready\r\n"
        );
        let mut terminal = tui_lipan::TerminalScreen::new(30, 30, 0);
        terminal.process_bytes(screen_bytes.as_bytes());
        let snapshot = terminal.render_snapshot();

        assert_eq!(
            observe_snapshot(&catalog, cursor, &snapshot, "", LimitClock::now()).state,
            Some(DetectedAgentState::Idle),
            "long soft-wrapped output must keep the historical trust prompt outside the 8-row footer"
        );

        // Inside those 8 physical rows, a soft-wrapped live footer warning still matches whole.
        let claude = catalog.by_id("claude").unwrap();
        let claude_bytes = format!(
            "{}\r\n  ⚠ Usage limit reached · limit resets 2pm\r\n  ⏵⏵ bypass permissions on",
            "─".repeat(30)
        );
        let mut claude_terminal = tui_lipan::TerminalScreen::new(12, 30, 0);
        claude_terminal.process_bytes(claude_bytes.as_bytes());
        let claude_snapshot = claude_terminal.render_snapshot();
        let observed = observe_snapshot(&catalog, claude, &claude_snapshot, "", LimitClock::now());
        assert_eq!(observed.state, Some(DetectedAgentState::Blocked));
        assert_eq!(
            observed.blocker.and_then(|blocker| blocker.reset.clone()),
            Some("2pm".into())
        );
    }

    /// When an earlier usage-limit warning remains visible above the live one, the reset time must
    /// come from the warning that triggered the blocked state rather than the older one.
    #[test]
    fn usage_limit_reset_reads_the_live_warning_not_an_earlier_one() {
        let catalog = AgentCatalog::builtin();

        let codex = catalog.by_id("codex").unwrap();
        let codex_screen = "\
■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at Nov 24th, 2026 8:00 PM.

› Continue

■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at Nov 25th, 2026 8:11 PM.


› Ask Codex to do anything

  GPT-6.2-Sol medium · ~/Projects/rozi";
        let observed = observe(&catalog, codex, codex_screen, "");
        assert_eq!(observed.state, Some(DetectedAgentState::Blocked));
        assert_eq!(
            observed.blocker.and_then(|blocker| blocker.reset.clone()),
            Some("Nov 25th, 2026 8:11 PM".into())
        );

        let claude = catalog.by_id("claude").unwrap();
        let claude_screen = "\
● Earlier error: limit resets 1pm
─────────────────────────────────────────────────────────────────
❯
─────────────────────────────────────────────────────────────────
  ⚠ Usage limit reached · limit resets 2pm
    Continuing automatically at 2pm · Esc to cancel
  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        let observed = observe(&catalog, claude, claude_screen, "");
        assert_eq!(observed.state, Some(DetectedAgentState::Blocked));
        assert_eq!(
            observed.blocker.and_then(|blocker| blocker.reset.clone()),
            Some("2pm".into())
        );
    }

    #[test]
    fn claude_background_shell_detection_handles_real_idle_chrome_and_rejects_active_turns() {
        let snapshot = |screen: &str| tui_lipan::TerminalRenderSnapshot {
            text: screen.into(),
            ..Default::default()
        };

        // Idle screens with hints above the divider, prompt suggestions, multi-line footers,
        // no `✻` summary (e.g. after `/clear`), default mode, and historical numbered prompts or
        // ellipsis bullets in the transcript above the live composer.
        for screen in [
            fixtures::captured_screen("claude", "idle-with-background-shell-and-hint"),
            fixtures::captured_screen("claude", "idle-with-background-shell-after-clear"),
            "\
────────────────────────────────────────────────────────────────────────
❯ Try \"check the test results\"
────────────────────────────────────────────────────────────────────────
  1 shell · ↓ to manage
  status line below"
                .to_string(),
            "\
❯ 1. Review the parser

● Done.
* Waiting for build…

✻ Baked for 1s · done 12:38 PM · 1 shell still running

────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on · 1 shell · ↓ to manage"
                .to_string(),
            "\
❯ 1. Review the parser

● Done.

────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on · 1 shell · ↓ to manage"
                .to_string(),
        ] {
            assert_eq!(
                claude_turn_on_screen(&snapshot(&screen), "✳ Project"),
                ClaudeTurn::Finished,
                "expected idle background-shell screen to match:\n{screen}"
            );
        }

        // Active turns, by title, hint, or activity row. A draft never hides the row above it,
        // however tall it grows, and never passes for one.
        let idle = fixtures::captured_screen("claude", "idle-with-background-shell");
        let draft = fixtures::captured_screen("claude", "background-shell-under-a-draft");
        let tall = draft.replace(
            "❯ test",
            "❯ test\n\n  * Waiting for build…\n  3\n  4\n  5\n  6\n  7\n  8\n  9",
        );
        let summary = "✻ Cooked for 4m 29s · done 1:21 PM · 1 shell still running";
        let running = "· Envisioning… (1s · ↓ 35 tokens)\n  └ Tip: Use /btw";
        let with_interrupt = idle.replace(" · ↓ to manage", " · esc to interrupt · ↓ to manage");
        for (screen, title, turn) in [
            (idle, "⠐ Project", ClaudeTurn::Running),
            (with_interrupt, "✳ Project", ClaudeTurn::Running),
            (
                draft.replace(summary, running),
                "✳ Project",
                ClaudeTurn::Running,
            ),
            (
                tall.replace(summary, running),
                "✳ Project",
                ClaudeTurn::Running,
            ),
            (draft, "✳ Project", ClaudeTurn::Unknown),
            (tall, "✳ Project", ClaudeTurn::Unknown),
        ] {
            assert_eq!(
                claude_turn_on_screen(&snapshot(&screen), title),
                turn,
                "{title}:\n{screen}"
            );
        }
    }

    /// Reduced from two live panes: an idle Claude Code pane that read as a run in flight because
    /// its transcript discussed interrupt hints, and the working pane beside it whose footer was
    /// the real thing. The two screens differ only in where the hint sits.
    #[test]
    fn an_interrupt_hint_counts_only_in_the_footer() {
        let transcript = "\
     OpenCode's footer reads esc interrupt, not esc to interrupt. None of the
     existing hints matched it, so detection was riding on the progress bar alone.

     The dead code

     title_spinner matched a braille spinner in the pane title for OpenCode and
     Codex. Neither ever emits one, so the branch could not fire.

     What I changed

     detect_state now returns Option<DetectedAgentState>, where None means the
     agent was recognized but the screen said nothing either way.

     Verify this in a pane before you rely on it.
   ✻ Cogitated for 1h 41m 48s
   ──────────────────────────────────────────────────────────────────────────────
   ❯
   ──────────────────────────────────────────────────────────────────────────────
     ⏵⏵ bypass permissions on (shift+tab to cycle) · ← 1 agent";
        assert_eq!(
            detect_state("claude", transcript, ""),
            Some(DetectedAgentState::Idle),
            "an idle pane that merely writes about interrupt hints is not working"
        );

        let working = transcript.replace(
            "(shift+tab to cycle) · ← 1 agent",
            "(shift+tab to cycle) · esc to interrupt · ← 1 agent",
        );
        assert_eq!(
            detect_state("claude", &working, ""),
            Some(DetectedAgentState::Working),
            "the same hint in the footer is the live one"
        );
    }

    /// Claude's composer stays editable while a turn streams. A draft adds rows below the live
    /// activity, pushing `esc to interrupt` out of the compact status row and eventually pushing
    /// the activity itself off-screen. The former still has positive evidence; the latter has no
    /// evidence and must hold the previous state instead of announcing a false completion.
    #[test]
    fn claude_draft_input_does_not_finish_a_live_turn() {
        let live_screen = |frame| {
            format!(
                "{frame} Jitterbugging… (27m 50s · ↓ 49.3k tokens)\n\
                 ────────────────────────────────────────────────────────────\n\
                 ❯ draft the next instruction\n\
                 ────────────────────────────────────────────────────────────\n\
                   ›› auto mode on (shift+tab to cycle)"
            )
        };
        for frame in ['*', '·', '✢', '✶', '✻', '✽'] {
            assert_eq!(
                detect_state("claude", &live_screen(frame), ""),
                Some(DetectedAgentState::Working),
                "Claude's {frame} activity frame is live working evidence"
            );
        }

        let activity_scrolled_away = "\
────────────────────────────────────────────────────────────
❯ a draft long enough to wrap
  through the input box and push the live activity above the
  visible terminal
────────────────────────────────────────────────────────────
  ›› auto mode on (shift+tab to cycle)";
        assert_eq!(
            detect_state("claude", activity_scrolled_away, ""),
            None,
            "an occupied composer with its live chrome displaced is ambiguous, not idle"
        );

        assert_eq!(
            detect_state(
                "claude",
                &format!("{activity_scrolled_away} · ? for shortcuts"),
                ""
            ),
            Some(DetectedAgentState::Idle),
            "Claude's positive idle hint ends the hold even while a draft remains"
        );
    }

    #[test]
    fn opencodes_subagent_view_reports_no_evidence_rather_than_idle() {
        // Captured from opencode 1.18.16 (`ctrl+x down` from a session). The composer and the
        // status line - the only places the run's progress bar and interrupt hint are drawn - are
        // both replaced, so nothing on this screen speaks for the parent run still in flight.
        let subagent = "\
     ✓ Researcher Task — Audit src/widgets for unused exports
       ↳ 2 toolcalls · 12.0s

  ┃
  ┃  Subagent (1 of 1) 100 (0%)                     Parent up  Prev left  Next right
  ┃";
        assert_eq!(
            detect_state("opencode", subagent, "OC | audit the widget layer"),
            None,
            "a subagent view knows nothing about the parent run and must not read as idle"
        );

        // The parent view of the same session, idle: composer and status line are back, so the
        // absence of working evidence is now a real observation.
        let parent = "\
  ┃
  ┃  Coder · GPT-4o OpenAI
  ╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀
   /mock/project                                    tab agents  ctrl+p commands";
        assert_eq!(
            detect_state("opencode", parent, "OC | audit the widget layer"),
            Some(DetectedAgentState::Idle)
        );
    }

    /// The startup splash is not a run, and the frame after it is not a finished one.
    ///
    /// The fixture corpus carries the real screens; this pins the consequence, which is the thing
    /// anyone actually noticed: a launch used to walk `working` -> `idle` with no agent having done
    /// anything, and Rozi treats that edge as a completed run - it banks an elapsed time, pulses
    /// the finished dot, plays a cue and posts a notification. Every launch announced a completion.
    #[test]
    fn opencodes_startup_screens_are_not_a_run_that_finished() {
        for status in [
            "⠙ Starting opencode server...",
            "⠋ Waiting for opencode server...",
            "⠦ Server is still starting, waiting for /global/health...",
            "⠧ Loading startup data...",
        ] {
            let splash = format!("        opencode\n\n            {status}");
            assert_eq!(
                detect_state("opencode", &splash, "OpenCode"),
                None,
                "a program that has not started yet is not a run in flight: {status:?}"
            );
        }

        // Prose is not the splash. The status wording is ordinary English an agent could write, so
        // the rule is footer-scoped and a transcript quoting it must still read as the pane's own
        // state - here, a live run.
        let transcript = "\
● I am waiting for opencode server logs before retrying, and will report back.
  line
  line
  line
  line
  line
  line
  line
  ⬝■■■■■■⬝  esc interrupt";
        assert_eq!(
            detect_state("opencode", transcript, ""),
            Some(DetectedAgentState::Working),
            "the splash wording quoted in a transcript does not silence the live chrome"
        );
    }

    #[test]
    fn a_transcript_mentioning_subagents_is_not_the_subagent_view() {
        let transcript = "\
● The subagent finished. Opening it is `ctrl+x down`, and the navigator
  offers Parent up to return to this session.";
        assert_eq!(
            detect_state("opencode", transcript, ""),
            Some(DetectedAgentState::Idle),
            "prose naming one navigator hint is not the navigator itself"
        );
    }

    /// A pane is read by exactly one definition's rules, never the whole catalog's.
    ///
    /// Detection resolves the foreground process to a single [`AgentDefinition`] first and only
    /// then reads the screen, so declaring more agents costs name comparisons - not another pass
    /// of every screen regex over every pane, at the 250 ms runtime poll rate, per pane.
    mod candidate_gating {
        use super::*;
        use crate::agent_detection::definition::PATTERN_EVALUATIONS;

        /// `count` decoy definitions that all claim to recognize a *blocked* screen. None of them
        /// matches the process under test, so none of their rules may ever run.
        fn decoys(count: usize) -> Vec<AgentDefinition> {
            let mut warnings = Vec::new();
            let specs = (0..count)
                .map(|index| {
                    toml::from_str::<spec::AgentsFile>(&format!(
                        r#"
                        [[agents]]
                        id = "decoy-{index}"
                        match = {{ names = ["decoy-{index}"] }}
                        [[agents.states]]
                        state = "blocked"
                        screen = {{ regex = true, any_of = ["thinking", "^.*decoy.*$", "[a-z]+"] }}
                        [[agents.states]]
                        state = "working"
                        title = {{ any_of = ["anything"] }}
                        "#
                    ))
                    .expect("decoy parses")
                    .agents
                    .remove(0)
                })
                .collect();
            let built = build_definitions(specs, AgentOrigin::Config, &[], &mut warnings);
            assert!(warnings.is_empty(), "{warnings:?}");
            built
        }

        /// Every needle a set of rules owns: the ceiling on what evaluating them can cost.
        fn patterns_in(rules: &[AgentStateRule]) -> usize {
            rules
                .iter()
                .map(|rule| rule.all_of.len() + rule.any_of.len() + rule.none_of.len())
                .sum()
        }

        fn mycoolagent() -> Vec<AgentDefinition> {
            let mut warnings = Vec::new();
            let built = build_definitions(
                toml::from_str::<spec::AgentsFile>(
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
                .agents,
                AgentOrigin::Config,
                &[],
                &mut warnings,
            );
            assert!(warnings.is_empty(), "{warnings:?}");
            built
        }

        /// Detect one `mca` pane against a catalog carrying `decoy_count` unrelated definitions,
        /// returning the verdict and how many patterns were evaluated getting there.
        fn detect_with_decoys(decoy_count: usize) -> (AgentObservation, usize) {
            let mut definitions = mycoolagent();
            definitions.extend(decoys(decoy_count));
            let catalog = AgentCatalog::with_definitions(definitions);
            let pane = job(7, vec![process(7, "mca", &["mca"], None)]);

            PATTERN_EVALUATIONS.with(|count| count.set(0));
            let observed = detect(&catalog, Some(&pane), "  thinking…", "a title")
                .expect("the pane's own agent is detected");
            let evaluated = PATTERN_EVALUATIONS.with(|count| count.get());
            (observed, evaluated)
        }

        #[test]
        fn screen_work_does_not_scale_with_how_many_agents_are_declared() {
            let (few, few_evaluations) = detect_with_decoys(5);
            let (many, many_evaluations) = detect_with_decoys(500);

            assert_eq!(few.state, Some(DetectedAgentState::Working));
            assert_eq!(many.state, Some(DetectedAgentState::Working));
            assert_eq!(few.agent.id, "mycoolagent");
            assert_eq!(many.agent.id, "mycoolagent");

            // A threshold-free statement of the property: a hundredfold larger catalog costs the
            // pane exactly the same amount of screen matching.
            assert_eq!(
                few_evaluations, many_evaluations,
                "500 unrelated definitions evaluated {} patterns against this pane, 5 evaluated {}",
                many_evaluations, few_evaluations
            );
            // And the work that did happen fits inside the matched definition's own rules plus the
            // shared base - derived from the catalog rather than hardcoded, so this stays exact if
            // the built-in base vocabulary grows.
            let mut definitions = mycoolagent();
            definitions.extend(decoys(5));
            let catalog = AgentCatalog::with_definitions(definitions);
            let budget = patterns_in(catalog.base())
                + patterns_in(&catalog.by_id("mycoolagent").expect("declared").states);
            assert!(
                few_evaluations <= budget,
                "evaluated {few_evaluations} patterns; only the matched definition's {budget} are reachable"
            );
            assert!(few_evaluations > 0, "the pane's own rules did run");
        }

        /// The complement: a pane whose process matches *nothing* reads no screens at all, rather
        /// than falling through to whichever definition happens to recognize its output.
        #[test]
        fn an_unrecognized_process_evaluates_no_patterns_and_is_not_an_agent() {
            let catalog = AgentCatalog::with_definitions(decoys(50));
            let pane = job(7, vec![process(7, "bash", &["bash"], None)]);

            PATTERN_EVALUATIONS.with(|count| count.set(0));
            let observed = detect(&catalog, Some(&pane), "thinking about decoys", "");
            let evaluated = PATTERN_EVALUATIONS.with(|count| count.get());

            assert!(observed.is_none(), "a shell is not an agent");
            assert_eq!(
                evaluated, 0,
                "no definition matched the process, so no screen work should have happened"
            );
        }
    }

    /// The detectors this format replaced, reimplemented verbatim as an oracle.
    ///
    /// Spot-check tests pin the screens someone thought to write down. This pins the *decision
    /// function*: every screen in the corpus below is read by both the old hand-written logic and
    /// the declarative built-ins, and they must agree everywhere. An edit to `builtin.toml` that
    /// quietly widens or narrows an agent's reading fails here even if no existing assertion
    /// happened to cover the screen it changed.
    mod legacy_equivalence {
        use super::*;

        const INTERRUPT_HINTS: &[&str] = &[
            "esc to interrupt",
            "esc again to interrupt",
            "press esc to interrupt",
            "ctrl+c to interrupt",
            "esc interrupt",
        ];

        fn footer_says(screen: &str, needles: &[&str]) -> bool {
            screen
                .lines()
                .filter(|line| !line.trim().is_empty())
                .rev()
                .take(8)
                .any(|line| needles.iter().any(|needle| line.contains(needle)))
        }

        fn generic_working(screen: &str) -> bool {
            footer_says(screen, INTERRUPT_HINTS)
        }

        fn generic_blocked(screen: &str, title: &str) -> bool {
            [
                "permission required",
                "action required",
                "do you want to proceed?",
                "waiting for permission",
                "allow command?",
                "[y/n]",
                "yes (y)",
            ]
            .iter()
            .any(|pattern| screen.contains(pattern))
                || title.contains("action required")
        }

        fn claude_choice_dialog(screen: &str) -> bool {
            screen.lines().any(|line| {
                let Some(option) = line.trim_start().strip_prefix('❯') else {
                    return false;
                };
                let option = option.trim_start();
                let index: String = option.chars().take_while(char::is_ascii_digit).collect();
                !index.is_empty() && option[index.len()..].starts_with(". ")
            })
        }

        fn opencode_question_dialog(screen: &str) -> bool {
            screen.contains("esc dismiss")
                && ["enter submit", "enter toggle", "enter confirm"]
                    .iter()
                    .any(|hint| screen.contains(hint))
        }

        fn opencode_progress_bar(screen: &str) -> bool {
            screen
                .chars()
                .fold((0usize, false), |(run, found), ch| {
                    let run = if matches!(ch, '■' | '⬝') {
                        run + 1
                    } else {
                        0
                    };
                    (run, found || run >= 4)
                })
                .1
        }

        fn opencode_subagent_view(screen: &str) -> bool {
            screen.contains("parent up")
                && (screen.contains("prev left") || screen.contains("next right"))
        }

        /// `detect_state` as it was written before definitions, lowercased inputs and all.
        fn legacy_detect_state(id: &str, screen: &str, title: &str) -> Option<DetectedAgentState> {
            let screen = screen.to_lowercase();
            let title = title.to_lowercase();
            match id {
                "claude" => {
                    if claude_choice_dialog(&screen) {
                        return Some(DetectedAgentState::Blocked);
                    }
                    let title_spinner = title
                        .chars()
                        .next()
                        .is_some_and(|ch| ('\u{2800}'..='\u{28ff}').contains(&ch));
                    if title_spinner || generic_working(&screen) {
                        Some(DetectedAgentState::Working)
                    } else {
                        Some(DetectedAgentState::Idle)
                    }
                }
                "opencode" => {
                    if generic_blocked(&screen, &title) || opencode_question_dialog(&screen) {
                        return Some(DetectedAgentState::Blocked);
                    }
                    if generic_working(&screen) || opencode_progress_bar(&screen) {
                        return Some(DetectedAgentState::Working);
                    }
                    if opencode_subagent_view(&screen) {
                        return None;
                    }
                    Some(DetectedAgentState::Idle)
                }
                // Codex and every catalog-only agent shared the generic detector.
                _ => {
                    if generic_blocked(&screen, &title) {
                        Some(DetectedAgentState::Blocked)
                    } else if generic_working(&screen) {
                        Some(DetectedAgentState::Working)
                    } else {
                        Some(DetectedAgentState::Idle)
                    }
                }
            }
        }

        /// Screens chosen so every branch of the old logic fires, and so the branches that
        /// *disagree* between agents are represented: approval prose (blocked for the generic
        /// detector, deliberately not for Claude), the numbered-option cursor, footer versus
        /// transcript placement of an interrupt hint, and the subagent navigator.
        fn corpus() -> Vec<(&'static str, &'static str)> {
            vec![
                ("", ""),
                ("plain screen with nothing on it", ""),
                ("Do you want to proceed?", ""),
                ("permission required", ""),
                ("waiting for permission", "codex ⠹ working"),
                ("Allow command?", ""),
                ("continue? [y/n]", ""),
                ("Yes (y) / No (n)", ""),
                ("nothing here", "action required"),
                ("esc to interrupt", ""),
                ("  ■■■⬝⬝⬝⬝⬝  esc interrupt", ""),
                ("status  ■⬝■⬝■", ""),
                ("press esc to interrupt", ""),
                ("ctrl+c to interrupt", ""),
                ("esc again to interrupt", ""),
                ("", "⠋ Working"),
                ("", "⠹ thinking"),
                ("❯ 1. Yes, and bypass permissions\n  2. No", ""),
                ("  ❯ 2. Yes, manually approve edits", "⠋ Investigate"),
                ("❯ Do you want to proceed with the commit?", "⠋ Fix it"),
                ("❯ 1.no space after the dot", ""),
                (
                    "Choose a target\nType your own answer\n↑↓ select  enter submit  esc dismiss",
                    "",
                ),
                ("Select checks\nenter toggle  esc dismiss", ""),
                ("Question 1  Confirm\nenter confirm  esc dismiss", ""),
                ("enter submit", ""),
                ("log output quoting `esc dismiss`", ""),
                (
                    "  ┃  Subagent (1 of 1) 100 (0%)   Parent up  Prev left  Next right",
                    "OC | audit",
                ),
                ("The navigator offers Parent up to return.", ""),
                (
                    "quoting esc to interrupt high up\nline\nline\nline\nline\nline\nline\nline\nline\ntail",
                    "",
                ),
                (
                    "  ⏵⏵ bypass permissions on (shift+tab to cycle) · esc to interrupt · ← 1 agent",
                    "",
                ),
            ]
        }

        /// The one rule today's vocabulary has that the old detectors did not: a braille spinner at
        /// the front of the terminal title means working for *every* agent, where it used to count
        /// only for Claude.
        ///
        /// Grok is why. It animates one there and gives a pane nothing else to go on - its footer
        /// reads `Esc:cancel` whether a turn is in flight or not - so under the old rule a Grok
        /// pane read idle for the whole of every run. See `tests/fixtures/agents/grok.toml`.
        fn title_spinner(title: &str) -> bool {
            title
                .chars()
                .next()
                .is_some_and(|ch| ('\u{2800}'..='\u{28ff}').contains(&ch))
        }

        /// The second: chooser chrome means blocked for every agent, where it used to be read only
        /// for OpenCode.
        ///
        /// An agent asking a question waits exactly as long as one asking permission, and six of
        /// them were caught mid-question reading as idle or working. See the `[[base]]` blocked
        /// rules and `tests/fixtures/agents/*.toml`.
        fn chooser_chrome(screen: &str) -> bool {
            let footer = footer_text(screen);
            ["type your own answer", "type a response", "type to answer"]
                .iter()
                .any(|hint| footer.contains(hint))
                || (footer.contains("esc dismiss")
                    && ["enter submit", "enter toggle", "enter confirm"]
                        .iter()
                        .any(|hint| footer.contains(hint)))
        }

        fn footer_text(screen: &str) -> String {
            let mut lines: Vec<&str> = screen
                .lines()
                .filter(|line| !line.trim().is_empty())
                .rev()
                .take(8)
                .collect();
            lines.reverse();
            lines.join("\n")
        }

        #[test]
        fn declarative_builtins_read_every_screen_the_way_the_old_detectors_did() {
            let catalog = catalog();
            // Every agent that had a named detector, plus one that only ever had the generic one.
            for id in ["claude", "opencode", "codex", "goose"] {
                for (screen, title) in corpus() {
                    // Claude opts out of the shared vocabulary, so the shared divergence below is
                    // not its to inherit - its question dialogs need a rule of its own, which
                    // nobody has captured a screen for yet.
                    let shares_base = catalog.by_id(id).is_some_and(|agent| agent.base);
                    let legacy = match legacy_detect_state(id, screen, title) {
                        Some(DetectedAgentState::Idle)
                            if shares_base && chooser_chrome(&screen.to_lowercase()) =>
                        {
                            Some(DetectedAgentState::Blocked)
                        }
                        Some(DetectedAgentState::Idle) if title_spinner(&title.to_lowercase()) => {
                            Some(DetectedAgentState::Working)
                        }
                        // A blank screen observes nothing, where the old detectors called it idle.
                        Some(DetectedAgentState::Idle) if screen.trim().is_empty() => None,
                        other => other,
                    };
                    assert_eq!(
                        detect_state(id, screen, title),
                        legacy,
                        "{id} disagrees on screen {screen:?} title {title:?}"
                    );
                }
                assert!(catalog.by_id(id).is_some(), "{id} is in the catalog");
            }
        }

        /// The same equivalence over process identity: every name, alias, and package marker the
        /// old `kind_from_name` / `kind_from_path` tables carried still resolves to the agent it
        /// used to, through whatever launcher wraps it.
        #[test]
        fn declarative_builtins_identify_every_process_the_old_catalog_did() {
            let catalog = catalog();
            for (name, id) in [
                ("pi", "pi"),
                ("pi-coding-agent", "pi"),
                ("claude", "claude"),
                ("claude-code", "claude"),
                ("codex", "codex"),
                ("codex-cli", "codex"),
                ("gemini", "gemini"),
                ("gemini-cli", "gemini"),
                ("cursor", "cursor"),
                ("cursor-agent", "cursor"),
                ("devin", "devin"),
                ("devin-cli", "devin"),
                ("agy", "antigravity"),
                ("antigravity", "antigravity"),
                ("antigravity-cli", "antigravity"),
                ("cline", "cline"),
                ("omp", "omp"),
                ("mastracode", "mastracode"),
                ("mastra-code", "mastracode"),
                ("opencode", "opencode"),
                ("open-code", "opencode"),
                ("opencode-tui", "opencode"),
                ("copilot", "github-copilot"),
                ("github-copilot", "github-copilot"),
                ("ghcs", "github-copilot"),
                ("kimi", "kimi"),
                ("kimi-code", "kimi"),
                ("kiro", "kiro"),
                ("kiro-cli", "kiro"),
                ("droid", "droid"),
                ("amp", "amp"),
                ("amp-local", "amp"),
                ("grok", "grok"),
                ("grok-build", "grok"),
                ("hermes", "hermes"),
                ("hermes-agent", "hermes"),
                ("kilo", "kilo"),
                ("kilo-code", "kilo"),
                ("qoder", "qoder-cli"),
                ("qodercn", "qoder-cli"),
                ("qodercli", "qoder-cli"),
                ("qoderclicn", "qoder-cli"),
                ("maki", "maki"),
                ("aider", "aider"),
                ("aider-chat", "aider"),
                ("goose", "goose"),
                ("goose-cli", "goose"),
            ] {
                assert_eq!(
                    catalog.by_name(name).map(|agent| agent.id()),
                    Some(id),
                    "bare name {name}"
                );
                // The suffix stripping the old `normalized_name` did, still applied.
                for suffix in [".exe", ".cmd", ".js", ".py"] {
                    assert_eq!(
                        catalog
                            .by_name(&format!("/opt/bin/{name}{suffix}"))
                            .map(|agent| agent.id()),
                        Some(id),
                        "{name}{suffix} behind a path"
                    );
                }
            }
            for (token, id) in [
                ("@anthropic-ai/claude-code", "claude"),
                ("@openai/codex", "codex"),
                ("opencode-ai", "opencode"),
                ("/opencode/", "opencode"),
                ("@google/gemini-cli", "gemini"),
                ("@github/copilot", "github-copilot"),
                ("pi-coding-agent", "pi"),
            ] {
                assert_eq!(
                    catalog
                        .by_path(&format!("/lib/node_modules/{token}/cli.js"))
                        .map(|agent| agent.id()),
                    Some(id),
                    "package marker {token}"
                );
            }
            for name in ["bash", "vim", "cargo", "ssh", "top"] {
                assert!(catalog.by_name(name).is_none(), "{name} is not an agent");
            }
        }
    }

    #[test]
    fn a_user_definition_detects_a_tool_rozi_ships_nothing_for() {
        let mut warnings = Vec::new();
        let user = build_definitions(
            toml::from_str::<spec::AgentsFile>(
                r#"
                [[agents]]
                id = "mycoolagent"
                label = "My Cool Agent"
                match = { names = ["mca"], paths = ["@acme/mca"] }

                [[agents.states]]
                state = "blocked"
                screen = { all_of = ["esc dismiss"], any_of = ["enter submit"] }

                [[agents.states]]
                state = "working"
                scope = "footer"
                screen = { any_of = ["thinking…"] }
                "#,
            )
            .expect("parses")
            .agents,
            AgentOrigin::Config,
            &[],
            &mut warnings,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let catalog = AgentCatalog::with_definitions(user);

        let observed = detect(
            &catalog,
            Some(&job(
                7,
                vec![process(7, "node", &["node", "/lib/@acme/mca/cli.js"], None)],
            )),
            "  thinking…",
            "",
        )
        .expect("the user's agent is detected through a node wrapper");
        assert_eq!(observed.agent.id, "mycoolagent");
        assert_eq!(observed.agent.label, "My Cool Agent");
        assert_eq!(observed.state, Some(DetectedAgentState::Working));

        // The shared base vocabulary applies to a definition that did not opt out.
        assert_eq!(
            detect(
                &catalog,
                Some(&job(7, vec![process(7, "mca", &["mca"], None)])),
                "continue? [y/n]",
                "",
            )
            .expect("detected")
            .state,
            Some(DetectedAgentState::Blocked)
        );
    }
}
