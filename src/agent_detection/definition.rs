//! The declarative agent-definition format.
//!
//! An agent definition says two things: which foreground process *is* this agent, and what its
//! screen looks like in each state. Both are data. The built-in agents in
//! [`super::catalog::BUILTIN_AGENTS`] are written in exactly this format and parsed through
//! exactly this path, so a user-declared agent is never a second-class citizen of a plugin API -
//! there is only one detector, and everything it knows came from a definition.

use regex_lite::Regex;

use crate::session::protocol::{AgentIdentity, DetectedAgentState};

/// How far above the last written row an agent's status chrome can sit.
///
/// The distinction this constant exists for: an agent's transcript quotes its own footer hints
/// constantly ("press esc to interrupt" written *about* interrupting), and only the live chrome at
/// the bottom of the screen speaks for the run.
pub const FOOTER_ROWS: usize = 8;

/// What one matched state rule concludes.
///
/// Variant order is declaration order for the parser's benefit; evaluation walks
/// [`Self::PRECEDENCE`], which is not the same thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentStateOutcome {
    Blocked,
    Working,
    Idle,
    /// Recognized the agent, learned nothing about its state.
    ///
    /// Not "idle": the caller holds the pane's previous state across this. It is what a view that
    /// replaces the agent's own status chrome - OpenCode's subagent navigator, or its startup
    /// splash - has to report, since nothing on such a screen speaks for the run behind it.
    Unknown,
}

impl AgentStateOutcome {
    /// Precedence order, highest first. Evaluation walks this, not declaration order.
    ///
    /// `Unknown` leads because it is the one outcome that is a claim *about the screen* rather
    /// than about the run: this view does not report the agent's state at all. That has to
    /// outrank whatever the shared vocabulary happens to read off the same pixels, or the rule
    /// can only ever fire where nothing else matched - which is to say, where it changes nothing.
    ///
    /// OpenCode's startup splash is the screen that forced it. The splash centers
    /// `⠋ Waiting for opencode server...` on an otherwise empty screen, which is character for
    /// character the shape of Pi's `⠦ Working...`, so the shared spinner rule read a program that
    /// had not started yet as a run in flight - and the moment the app finished loading, the pane
    /// announced a completion that never happened.
    ///
    /// Below that, `blocked` outranks `working` because an agent drawing a spinner *and* an
    /// approval dialog is waiting on you either way.
    pub const PRECEDENCE: [Self; 4] = [Self::Unknown, Self::Blocked, Self::Working, Self::Idle];

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "blocked" => Some(Self::Blocked),
            "working" => Some(Self::Working),
            "idle" => Some(Self::Idle),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    fn resolve(self) -> Option<DetectedAgentState> {
        match self {
            Self::Blocked => Some(DetectedAgentState::Blocked),
            Self::Working => Some(DetectedAgentState::Working),
            Self::Idle => Some(DetectedAgentState::Idle),
            Self::Unknown => None,
        }
    }
}

/// Which pane observation a rule reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MatchSource {
    #[default]
    Screen,
    Title,
}

impl MatchSource {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "screen" => Some(Self::Screen),
            "title" => Some(Self::Title),
            _ => None,
        }
    }
}

/// How much of the screen a rule reads. Meaningless for [`MatchSource::Title`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MatchScope {
    #[default]
    All,
    /// The last [`FOOTER_ROWS`] non-empty lines, which is where agents draw live status chrome.
    Footer,
}

impl MatchScope {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "footer" => Some(Self::Footer),
            _ => None,
        }
    }
}

/// One needle. Matched against text that has already been lowercased, so a literal is lowercased
/// when the definition is built and a regex is documented as seeing lowercase input.
#[derive(Clone, Debug)]
pub enum Pattern {
    Literal(String),
    Regex(Regex),
}

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Literal(a), Self::Literal(b)) => a == b,
            (Self::Regex(a), Self::Regex(b)) => a.as_str() == b.as_str(),
            _ => false,
        }
    }
}

impl Eq for Pattern {}

// Pattern evaluations performed on this thread, for the candidate-gating test.
//
// Thread-local rather than global so it is not polluted by tests running in parallel. Counts the
// screen/title work only - the part whose cost must not scale with how many agents are declared.
#[cfg(test)]
thread_local! {
    pub(crate) static PATTERN_EVALUATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

impl Pattern {
    pub fn matches(&self, haystack: &str) -> bool {
        #[cfg(test)]
        PATTERN_EVALUATIONS.with(|count| count.set(count.get() + 1));
        match self {
            Self::Literal(needle) => haystack.contains(needle),
            Self::Regex(regex) => regex.is_match(haystack),
        }
    }

    pub fn source(&self) -> &str {
        match self {
            Self::Literal(needle) => needle,
            Self::Regex(regex) => regex.as_str(),
        }
    }

    fn last_match_start(&self, haystack: &str) -> Option<usize> {
        match self {
            Self::Literal(needle) => haystack.rfind(needle),
            Self::Regex(regex) => regex.find_iter(haystack).last().map(|found| found.start()),
        }
    }
}

/// One state rule: a set of needles over one observation, and what a match concludes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentStateRule {
    pub state: AgentStateOutcome,
    pub blocker: Option<String>,
    pub source: MatchSource,
    pub scope: MatchScope,
    /// Every one of these must match.
    pub all_of: Vec<Pattern>,
    /// At least one of these must match. An empty list imposes no requirement.
    pub any_of: Vec<Pattern>,
    /// None of these may match.
    pub none_of: Vec<Pattern>,
    /// A live screen blocker that overrides reports for automated prompts and requests.
    pub outranks_reports: bool,
}

impl AgentStateRule {
    /// Whether this rule reads a usage-limit notice, which stops counting once its reset passes.
    pub(super) fn is_usage_limit(&self) -> bool {
        self.blocker.as_deref() == Some(crate::session::protocol::AgentBlocker::USAGE_LIMIT)
    }

    fn matches(&self, screen: &str, footer: &str, title: &str) -> bool {
        let haystack = match (self.source, self.scope) {
            (MatchSource::Title, _) => title,
            (MatchSource::Screen, MatchScope::All) => screen,
            (MatchSource::Screen, MatchScope::Footer) => footer,
        };
        self.all_of.iter().all(|pattern| pattern.matches(haystack))
            && (self.any_of.is_empty()
                || self.any_of.iter().any(|pattern| pattern.matches(haystack)))
            && !self.none_of.iter().any(|pattern| pattern.matches(haystack))
    }

    /// The original-case screen text from the start of this rule's live match to the end of its
    /// scope, so metadata such as a usage-limit reset time comes from the matching warning rather
    /// than an earlier one still visible in the same window.
    pub(super) fn matched_screen_tail(
        &self,
        screen: &str,
        footer: &str,
        lower_screen: &str,
        lower_footer: &str,
    ) -> Option<String> {
        if self.source != MatchSource::Screen {
            return None;
        }
        let (original, lower) = match self.scope {
            MatchScope::All => (screen, lower_screen),
            MatchScope::Footer => (footer, lower_footer),
        };
        let start = if !self.any_of.is_empty() {
            self.any_of
                .iter()
                .filter_map(|pattern| pattern.last_match_start(lower))
                .max()?
        } else {
            self.all_of
                .iter()
                .filter_map(|pattern| pattern.last_match_start(lower))
                .min()?
        };
        let start_line = lower[..start].bytes().filter(|&byte| byte == b'\n').count();
        let lines: Vec<&str> = original.lines().skip(start_line).collect();
        Some(lines.join("\n"))
    }
}

/// One agent: how to recognize its process, and how to read its screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentDefinition {
    /// Public identity, built once here and shared with every pane this definition matches, so a
    /// detection sweep clones a pointer rather than the id and label.
    pub identity: std::sync::Arc<AgentIdentity>,
    /// Normalized executable basenames (see [`normalized_name`]).
    pub names: Vec<String>,
    /// Lowercased `/`-separated substrings of an executable path or argv token, for an agent whose
    /// binary name says nothing - a package path such as `@anthropic-ai/claude-code`.
    pub paths: Vec<String>,
    /// Executables that start this agent, tried in order.
    pub launch: Vec<String>,
    /// Whether the shared base rules apply when none of this agent's own rules match.
    pub base: bool,
    pub states: Vec<AgentStateRule>,
    /// Argument vector used to resume an explicitly reported native session. The opaque session
    /// value replaces one whole `{session}` element; no shell parses it.
    pub resume_argv: Option<Vec<String>>,
    /// What reaches a conversation `resume_argv` refuses because it is still running elsewhere.
    /// `{session}` is the whole reference and `{short_session}` its first eight characters.
    pub attach_argv: Option<Vec<String>>,
    /// What reopens a conversation the agent's own hooks reported, when that differs from
    /// `resume_argv`. Such a conversation belongs to the client that reported it, and reopening it
    /// has to leave hooks able to keep reporting.
    pub reported_resume_argv: Option<Vec<String>>,
    /// Whether Rozi may scroll this agent's alternate-screen transcript with synthetic wheel input
    /// to read it. On unless the definition opts out.
    pub history: AgentHistory,
    /// How to tell a launch that carries a prompt, whose first work is a run from the start.
    pub launch_prompt: Option<LaunchPrompt>,
    /// Text typed in while the agent works reaches it as a follow-up rather than being lost or
    /// interrupting it, so rozi may type queued messages in mid-turn.
    pub follow_ups: bool,
}

/// Which launch arguments carry a prompt.
///
/// Read conservatively: an option the rule does not know might take a value, and that value would
/// look like a prompt, so an unknown option means no prompt. Missing a prompt costs one run's
/// clock and finish; inventing one reports a loading screen as a finished run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchPrompt {
    /// First positional arguments that name a subcommand rather than a prompt.
    pub subcommands: Vec<String>,
    /// Options that take no value.
    pub flags: Vec<String>,
    /// Options followed by exactly one value.
    pub options: Vec<String>,
}

impl LaunchPrompt {
    /// Whether `args`, the agent's arguments after its own program, start with a prompt.
    pub fn matches(&self, args: &[String]) -> bool {
        let known = |list: &[String], option: &str| list.iter().any(|known| known == option);
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                return args.next().is_some_and(|prompt| !prompt.is_empty());
            }
            if !arg.starts_with('-') || arg == "-" {
                return !arg.is_empty() && !known(&self.subcommands, arg);
            }
            let (option, inline_value) = match arg.split_once('=') {
                Some((option, _)) => (option, true),
                None => (arg.as_str(), false),
            };
            if known(&self.options, option) {
                if !inline_value && args.next().is_none() {
                    return false;
                }
            } else if inline_value || !known(&self.flags, option) {
                return false;
            }
        }
        false
    }
}

/// How, if at all, Rozi may read an alternate-screen agent's rendered transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentHistory {
    /// Rozi never sends input to read this agent's history.
    None,
    /// Rozi may scroll the transcript with the mouse wheel. A downward probe first proves the
    /// transcript sits at its bottom, and the read only returns text once the original viewport is
    /// restored.
    #[default]
    MouseScroll,
}

/// Put the session reference into the whole-argument placeholders of `argv`.
fn fill_session(argv: &[String], session: &str) -> Vec<String> {
    argv.iter()
        .map(|argument| match argument.as_str() {
            "{session}" => session.to_string(),
            "{short_session}" => session.chars().take(8).collect(),
            _ => argument.clone(),
        })
        .collect()
}

impl AgentDefinition {
    /// Stable id: `[a-z0-9_-]+`, or `<extension>.<id>` for one an extension ships.
    pub fn id(&self) -> &str {
        &self.identity.id
    }

    /// What the sidebar shows. Defaults to the id when a definition omits it.
    pub fn label(&self) -> &str {
        &self.identity.label
    }

    pub fn resume_command(&self, session: &str) -> Option<Vec<String>> {
        self.resume_argv
            .as_ref()
            .map(|argv| fill_session(argv, session))
    }

    /// [`Self::resume_command`] for a conversation the agent's own hooks reported.
    pub fn reported_resume_command(&self, session: &str) -> Option<Vec<String>> {
        self.reported_resume_argv
            .as_ref()
            .map(|argv| fill_session(argv, session))
            .or_else(|| self.resume_command(session))
    }

    pub fn attach_command(&self, session: &str) -> Option<Vec<String>> {
        self.attach_argv
            .as_ref()
            .map(|argv| fill_session(argv, session))
    }

    /// Whether `value` names this agent's executable.
    pub fn matches_name(&self, normalized: &str) -> bool {
        self.names.iter().any(|name| name == normalized)
    }

    /// Whether `value` - an already lowercased, `/`-separated path or argv token - contains one of
    /// this agent's package markers.
    pub fn matches_path(&self, normalized: &str) -> bool {
        self.paths.iter().any(|path| normalized.contains(path))
    }
}

/// Reduce an executable name to the form [`AgentDefinition::names`] is declared in: lowercase, no
/// directory, no launcher extension.
pub fn normalized_name(value: &str) -> String {
    let mut value = path_basename(value.trim()).to_ascii_lowercase();
    for suffix in [".exe", ".cmd", ".bat", ".ps1", ".js", ".mjs", ".py"] {
        if value.ends_with(suffix) {
            value.truncate(value.len() - suffix.len());
            break;
        }
    }
    value
}

/// The last component of a path written with either separator.
pub fn path_basename(value: &str) -> &str {
    value
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(value)
}

/// Reduce a path or argv token to the form [`AgentDefinition::paths`] is declared in.
pub fn normalized_path(value: &str) -> String {
    value
        .trim_matches(|ch| matches!(ch, '\'' | '"' | ';' | '&'))
        .replace('\\', "/")
        .to_ascii_lowercase()
}

/// The observations one detection sweep hands the rules, already lowercased.
#[derive(Clone, Copy, Debug)]
pub struct AgentDetectionInput<'a> {
    pub screen: &'a str,
    pub title: &'a str,
}

/// Read one definition's rules against one pane observation.
///
/// `base` is appended to the agent's own rules within each precedence tier rather than after all
/// of them, so an agent that adds a `working` rule does not thereby outrank the shared `blocked`
/// vocabulary. `None` is [`AgentStateOutcome::Unknown`]; a screen that matches nothing is idle,
/// because only a positively observed prompt is idle and a definition whose rules all fail has
/// observed its agent sitting at one. A blank screen observes nothing, so it is unknown: an agent
/// that has not drawn yet is not reading input either.
#[cfg(test)]
pub fn evaluate(
    definition: &AgentDefinition,
    base: &[AgentStateRule],
    input: AgentDetectionInput<'_>,
) -> Option<DetectedAgentState> {
    let footer = footer_text(input.screen);
    evaluate_with_blocker(definition, base, input, &footer, false).0
}

/// The state the first matching rule assigns, and the rule that names its blocker. With
/// `skip_usage_limit`, usage-limit rules are passed over: their notice has lifted.
pub(super) fn evaluate_with_blocker<'a>(
    definition: &'a AgentDefinition,
    base: &'a [AgentStateRule],
    input: AgentDetectionInput<'_>,
    footer: &str,
    skip_usage_limit: bool,
) -> (Option<DetectedAgentState>, Option<&'a AgentStateRule>) {
    let base = if definition.base { base } else { &[] };
    for outcome in AgentStateOutcome::PRECEDENCE {
        let mut matching = definition.states.iter().chain(base).filter(|rule| {
            rule.state == outcome
                && !(skip_usage_limit && rule.is_usage_limit())
                && rule.matches(input.screen, footer, input.title)
        });
        if let Some(first) = matching.next() {
            let blocker = first
                .blocker
                .is_some()
                .then_some(first)
                .or_else(|| matching.find(|rule| rule.blocker.is_some()));
            return (outcome.resolve(), blocker);
        }
    }
    if input.screen.trim().is_empty() {
        return (None, None);
    }
    (Some(DetectedAgentState::Idle), None)
}

/// The rules matching the live screen whose blocker takes precedence over a report.
pub(super) fn outranking_rules<'a>(
    definition: &'a AgentDefinition,
    input: AgentDetectionInput<'a>,
    footer: &'a str,
) -> impl Iterator<Item = &'a AgentStateRule> {
    definition.states.iter().filter(move |rule| {
        rule.outranks_reports && rule.matches(input.screen, footer, input.title)
    })
}

/// The last [`FOOTER_ROWS`] non-empty lines, in original order.
#[cfg(test)]
pub(super) fn footer_text(screen: &str) -> String {
    let mut lines: Vec<&str> = screen
        .lines()
        .filter(|line| !line.trim().is_empty())
        .rev()
        .take(FOOTER_ROWS)
        .collect();
    lines.reverse();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(state: AgentStateOutcome, any_of: &[&str]) -> AgentStateRule {
        AgentStateRule {
            state,
            blocker: None,
            source: MatchSource::Screen,
            scope: MatchScope::All,
            all_of: Vec::new(),
            any_of: any_of
                .iter()
                .map(|value| Pattern::Literal((*value).into()))
                .collect(),
            none_of: Vec::new(),
            outranks_reports: false,
        }
    }

    fn definition(states: Vec<AgentStateRule>) -> AgentDefinition {
        AgentDefinition {
            identity: AgentIdentity::new("test", "Test").into(),
            names: vec!["test".into()],
            paths: Vec::new(),
            launch: Vec::new(),
            base: true,
            states,
            resume_argv: None,
            attach_argv: None,
            reported_resume_argv: None,
            history: AgentHistory::None,
            launch_prompt: None,
            follow_ups: false,
        }
    }

    fn input<'a>(screen: &'a str, title: &'a str) -> AgentDetectionInput<'a> {
        AgentDetectionInput { screen, title }
    }

    #[test]
    fn blocked_outranks_working_regardless_of_declaration_order() {
        let definition = definition(vec![
            rule(AgentStateOutcome::Working, &["spinner"]),
            rule(AgentStateOutcome::Blocked, &["approve?"]),
        ]);
        assert_eq!(
            evaluate(&definition, &[], input("spinner approve?", "")),
            Some(DetectedAgentState::Blocked)
        );
    }

    #[test]
    fn base_rules_share_the_agents_precedence_tiers() {
        // The agent adds working evidence; the base supplies the blocked vocabulary. Appending the
        // base wholesale after the agent's rules would let the working rule win here.
        let base = vec![rule(AgentStateOutcome::Blocked, &["[y/n]"])];
        let definition = definition(vec![rule(AgentStateOutcome::Working, &["■■■■"])]);
        assert_eq!(
            evaluate(&definition, &base, input("■■■■ continue? [y/n]", "")),
            Some(DetectedAgentState::Blocked)
        );
    }

    #[test]
    fn base_false_drops_the_shared_vocabulary() {
        let base = vec![rule(AgentStateOutcome::Blocked, &["[y/n]"])];
        let mut definition = definition(Vec::new());
        definition.base = false;
        assert_eq!(
            evaluate(&definition, &base, input("continue? [y/n]", "")),
            Some(DetectedAgentState::Idle)
        );
    }

    #[test]
    fn unknown_reports_no_evidence_and_a_bare_screen_is_idle() {
        let definition = definition(vec![rule(AgentStateOutcome::Unknown, &["parent up"])]);
        assert_eq!(evaluate(&definition, &[], input("parent up", "")), None);
        assert_eq!(
            evaluate(&definition, &[], input("nothing here", "")),
            Some(DetectedAgentState::Idle)
        );
    }

    /// A screen that says it does not report the run outranks anything read off that same screen.
    ///
    /// The point of the ordering: an `unknown` rule that lost to the shared vocabulary could only
    /// ever fire where nothing else matched, which is where it would change nothing. OpenCode's
    /// startup splash is the shipped case - a centered braille status line the working vocabulary
    /// reads as a spinner, on a program that has not started yet.
    #[test]
    fn no_evidence_outranks_evidence_read_off_the_same_screen() {
        let definition = definition(vec![
            rule(AgentStateOutcome::Unknown, &["splash"]),
            rule(AgentStateOutcome::Idle, &["composer"]),
        ]);
        assert_eq!(
            evaluate(&definition, &[], input("splash composer", "")),
            None
        );

        let base = vec![rule(AgentStateOutcome::Working, &["spinner"])];
        assert_eq!(
            evaluate(&definition, &base, input("splash spinner", "")),
            None
        );
        assert_eq!(
            evaluate(&definition, &base, input("spinner", "")),
            Some(DetectedAgentState::Working),
            "the veto is the rule's, not the tier's"
        );
    }

    #[test]
    fn footer_scope_reads_only_the_live_chrome() {
        let mut footer_rule = rule(AgentStateOutcome::Working, &["esc to interrupt"]);
        footer_rule.scope = MatchScope::Footer;
        let definition = definition(vec![footer_rule]);
        let transcript = format!("esc to interrupt{}", "\nfiller".repeat(FOOTER_ROWS));
        assert_eq!(
            evaluate(&definition, &[], input(&transcript, "")),
            Some(DetectedAgentState::Idle),
            "a transcript quoting the hint far above the chrome is not a live run"
        );
        assert_eq!(
            evaluate(
                &definition,
                &[],
                input(&format!("{transcript}\nesc to interrupt"), "")
            ),
            Some(DetectedAgentState::Working)
        );
    }

    #[test]
    fn footer_scope_skips_blank_lines_when_counting_rows() {
        let mut footer_rule = rule(AgentStateOutcome::Working, &["esc to interrupt"]);
        footer_rule.scope = MatchScope::Footer;
        let definition = definition(vec![footer_rule]);
        // A terminal grid pads with blank rows; those must not push the chrome out of the footer.
        let screen = format!("esc to interrupt{}", "\n   ".repeat(40));
        assert_eq!(
            evaluate(&definition, &[], input(&screen, "")),
            Some(DetectedAgentState::Working)
        );
    }

    /// A value taken for a prompt reports a loading screen as a finished run, so anything the rule
    /// cannot place means no prompt.
    #[test]
    fn a_launch_prompt_is_read_conservatively() {
        let rule = LaunchPrompt {
            subcommands: vec!["resume".into()],
            flags: vec!["--search".into()],
            options: vec!["-m".into(), "--model".into()],
        };
        let matches = |args: &[&str]| {
            rule.matches(
                &args
                    .iter()
                    .map(|arg| (*arg).to_string())
                    .collect::<Vec<_>>(),
            )
        };
        assert!(matches(&["fix the tests"]));
        assert!(matches(&["--search", "-m", "o3", "fix the tests"]));
        assert!(matches(&["--model=o3", "fix the tests"]));
        assert!(matches(&["--", "--looks-like-a-flag"]));
        assert!(!matches(&[]));
        assert!(!matches(&["-m", "o3"]), "an option value is not a prompt");
        assert!(!matches(&["--model"]));
        assert!(!matches(&["resume", "019a"]), "a subcommand");
        assert!(!matches(&["--image", "a.png", "fix"]), "an unknown option");
        assert!(!matches(&["--search=yes", "fix"]), "a flag given a value");
    }

    #[test]
    fn all_of_any_of_and_none_of_compose() {
        let composed = AgentStateRule {
            blocker: None,
            state: AgentStateOutcome::Blocked,
            source: MatchSource::Screen,
            scope: MatchScope::All,
            all_of: vec![Pattern::Literal("esc dismiss".into())],
            any_of: vec![
                Pattern::Literal("enter submit".into()),
                Pattern::Literal("enter toggle".into()),
            ],
            none_of: vec![Pattern::Literal("quoted".into())],
            outranks_reports: false,
        };
        let definition = definition(vec![composed]);
        assert_eq!(
            evaluate(&definition, &[], input("esc dismiss enter toggle", "")),
            Some(DetectedAgentState::Blocked)
        );
        assert_eq!(
            evaluate(&definition, &[], input("esc dismiss", "")),
            Some(DetectedAgentState::Idle),
            "all_of alone does not satisfy an any_of requirement"
        );
        assert_eq!(
            evaluate(
                &definition,
                &[],
                input("esc dismiss enter submit quoted", "")
            ),
            Some(DetectedAgentState::Idle),
            "none_of vetoes an otherwise matching rule"
        );
    }

    #[test]
    fn a_title_rule_reads_the_title_and_ignores_scope() {
        let mut title_rule = rule(AgentStateOutcome::Working, &["working"]);
        title_rule.source = MatchSource::Title;
        title_rule.scope = MatchScope::Footer;
        let definition = definition(vec![title_rule]);
        assert_eq!(
            evaluate(&definition, &[], input("", "⠋ working")),
            Some(DetectedAgentState::Working)
        );
        assert_eq!(
            evaluate(&definition, &[], input("working", "")),
            Some(DetectedAgentState::Idle)
        );
    }
}
