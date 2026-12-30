use serde::{Deserialize, Serialize};
use tui_lipan::prelude::*;
use tui_lipan::{TerminalColorPalette, TerminalCommandPhase};

use crate::layout::shared::ClientId;
use crate::pane::id::PaneId;

fn boxed_strings_are_empty(values: &[String]) -> bool {
    values.is_empty()
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct WirePalette {
    // Framework colors are opaque to the schema; the golden wire corpus pins their JSON shape.
    #[cfg_attr(feature = "schema-gen", schemars(with = "Option<serde_json::Value>"))]
    pub foreground: Option<Color>,
    #[cfg_attr(feature = "schema-gen", schemars(with = "Option<serde_json::Value>"))]
    pub background: Option<Color>,
    #[cfg_attr(feature = "schema-gen", schemars(with = "[serde_json::Value; 16]"))]
    pub ansi: [Color; 16],
}

impl From<TerminalColorPalette> for WirePalette {
    fn from(palette: TerminalColorPalette) -> Self {
        Self {
            foreground: palette.foreground,
            background: palette.background,
            ansi: palette.ansi,
        }
    }
}

impl From<WirePalette> for TerminalColorPalette {
    fn from(palette: WirePalette) -> Self {
        Self {
            foreground: palette.foreground,
            background: palette.background,
            ansi: palette.ansi,
        }
    }
}

/// The grid a shared pane has while one client borrows it, such as a phone that needs its programs
/// to wrap at a readable width. See `dev/pane-fit.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneFit {
    /// The client that borrows the pane.
    pub client: ClientId,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneMeta {
    /// Retained history capacity selected when the server created this pane.
    pub scrollback: usize,
    pub pane_id: PaneId,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<super::AgentRecord>,
    pub cols: u16,
    pub rows: u16,
    /// Who borrows this pane's grid, when `cols` and `rows` are theirs. Additive and optional: an
    /// older server never sends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit: Option<PaneFit>,
    pub pid: Option<u32>,
    /// What the pane shows as its title: the program's own, else the name the user gave it.
    pub title: Option<String>,
    /// The title the program set, absent when it set none. A client reads it only under
    /// [`super::Capability::PaneProgramTitle`]; an older server never sends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_title: Option<String>,
    /// Account that owns the session server and launched the pane's original shell. Additive and
    /// optional so protocol-12/13 peers that predate this field remain compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_user: Option<String>,
    pub exited: Option<i32>,
    pub logging: bool,
    /// Authoritative pane runtime state: CWD, command lifecycle,
    /// and foreground executable, as tracked server-side from shell-integration OSC reports and
    /// native process-inspection fallbacks. Present in every `Attached`/`SpawnResult`-adjacent
    /// pane listing so a freshly attached client starts with current state rather than waiting for
    /// the next [`super::ServerMessage::PaneRuntimeChanged`].
    pub runtime: PaneRuntimeState,
}

#[cfg(test)]
impl PaneMeta {
    pub(crate) fn for_test(pane_id: PaneId, generation: u64, scrollback: usize) -> Self {
        Self {
            pane_id,
            generation,
            scrollback,
            agents: Vec::new(),
            cols: 80,
            rows: 24,
            fit: None,
            pid: None,
            title: None,
            program_title: None,
            original_user: None,
            exited: None,
            logging: false,
            runtime: PaneRuntimeState::default(),
        }
    }
}

/// Which precedence tier produced [`PaneRuntimeState::cwd`].
///
/// Tier order, most to least authoritative: a remote [`ShellReport`](Self::ShellReport), then the
/// directory a program the shell is running was started in
/// ([`ProcessInspector`](Self::ProcessInspector)), then a
/// local `OSC 7`/`OSC 9;9` [`ShellReport`](Self::ShellReport), then the shell's own directory
/// ([`ProcessInspector`](Self::ProcessInspector), native `/proc` or `libproc` inspection) ->
/// [`LaunchDirectory`](Self::LaunchDirectory) (the directory the pane was
/// spawned with). A configured-fallback fourth tier from the plan's precedence table collapses
/// into `LaunchDirectory` here: the launch cwd a pane starts with is already itself resolved from
/// config/profile defaults, so there is no separate value a fourth tier could contribute once
/// launch has happened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum PaneCwdSource {
    ShellReport,
    ProcessInspector,
    LaunchDirectory,
    /// Also what a source from a newer peer decodes as.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Mirrors [`TerminalCommandPhase`] on the wire (that framework type has no `serde` impls, since
/// it is UI-agnostic runtime state rather than persisted/transmitted data).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(tag = "phase", rename_all = "kebab-case")]
pub enum PaneCommandPhase {
    Prompt,
    Input,
    Executing,
    Completed {
        exit_status: Option<i32>,
    },
    /// Also what a phase from a newer peer decodes as.
    #[default]
    #[serde(other)]
    Unknown,
}

pub mod pane_status {
    pub const WORKING: &str = "working";
    pub const BLOCKED: &str = "blocked";
    pub const DONE: &str = "done";
    pub const IDLE: &str = "idle";
    pub const ERROR: &str = "error";
}

/// Whether a status ends an agent's run: it stopped, successfully (`idle`, `done`) or not
/// (`error`). Anything else, a publisher's own word included, is a run still going.
pub fn status_ends_run(value: Option<&str>) -> bool {
    status_is_quiescent(value)
        || value.is_some_and(|value| value.trim().eq_ignore_ascii_case(pane_status::ERROR))
}

/// Whether a status describes a quiescent agent rather than an active run.
pub fn status_is_quiescent(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        value.trim().eq_ignore_ascii_case(pane_status::IDLE)
            || value.trim().eq_ignore_ascii_case(pane_status::DONE)
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneStatus {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub set_at: u64,
}

/// Who a detected agent is.
///
/// Open rather than an enum of the tools Rozi happens to know: `id` and `label` both come from the
/// [`AgentDefinition`](crate::agent_detection::AgentDefinition) that matched, and a definition
/// declared in `config.toml` or shipped by an extension produces one of these exactly as a built-in
/// does. Nothing downstream may branch on a known set of ids - the sidebar renders `label`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentIdentity {
    /// Stable definition id, such as `claude` or `git-tools.mycoolagent`.
    pub id: String,
    /// Display name, as the definition declared it.
    pub label: String,
}

impl AgentIdentity {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum DetectedAgentState {
    Idle,
    Working,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct DetectedAgent {
    /// Shared rather than owned: one definition's identity describes every pane running that
    /// agent, and this rides inside [`PaneRuntimeState`], which is recomputed per pane at the
    /// runtime poll rate and sits in the largest `Msg`/`ServerMessage` variants. Two inline
    /// `String`s here cost 48 bytes in each of them and an allocation per sweep.
    pub agent: std::sync::Arc<AgentIdentity>,
    #[serde(deserialize_with = "super::tolerant::deserialize")]
    #[cfg_attr(feature = "schema-gen", schemars(with = "DetectedAgentState"))]
    pub state: DetectedAgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<std::sync::Arc<AgentBlocker>>,
}

/// A reason the visible agent is waiting for input or capacity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentBlocker {
    /// The category the matching rule assigned, such as `trust` or `usage-limit`.
    pub kind: String,
    /// The reset time as the agent displayed it, in its own timezone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<String>,
}

impl AgentBlocker {
    /// The kind of a notice that the agent cannot work until its usage limit resets.
    pub const USAGE_LIMIT: &str = "usage-limit";

    /// Whether this is a usage limit: a notice, not a dialog, so typing still reaches the
    /// composer, but no turn can run until the limit resets.
    pub fn is_usage_limit(&self) -> bool {
        self.kind == Self::USAGE_LIMIT
    }

    /// Whether the agent cannot start until someone answers this: a question about the folder or the
    /// account, asked before any turn. Unlike an approval, it is not part of work already under way,
    /// so there is nothing for a wait to wait out.
    pub fn stops_startup(&self) -> bool {
        matches!(self.kind.as_str(), "trust" | "login")
    }

    pub fn reason(&self) -> String {
        match self.kind.as_str() {
            "approval" => "Approval required".into(),
            "trust" => "Trust required".into(),
            "question" => "Waiting for an answer".into(),
            "login" => "Sign-in required".into(),
            "usage-limit" => self.reset.as_ref().map_or_else(
                || "Usage limit reached".into(),
                |reset| format!("Usage limit reached · resets {reset}"),
            ),
            kind => kind.to_string(),
        }
    }
}

pub(crate) fn detected_agent_status(detected: &DetectedAgent) -> &'static str {
    match detected.state {
        DetectedAgentState::Idle => pane_status::IDLE,
        DetectedAgentState::Working => pane_status::WORKING,
        DetectedAgentState::Blocked => pane_status::BLOCKED,
    }
}

/// What a publisher declares itself to be when its stream opens.
///
/// An activity is something happening; an agent is something doing work. Every published row
/// appears in Activity, but only an agent publisher's rows are agents: listed by `rozi agents`,
/// targetable by `agents prompt`, counted by `keep_awake_while_agents_work`, and authoritative over
/// the pane's screen detection. Declared, never inferred from what detection happens to see.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum PublisherKind {
    Agent,
    #[default]
    Activity,
}

impl PublisherKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Activity => "activity",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "agent" => Some(Self::Agent),
            "activity" => Some(Self::Activity),
            _ => None,
        }
    }
}

/// A published row's identity within its pane: the publisher that owns it and the id it chose.
///
/// Row ids are the publisher's own, so two publishers in one pane may pick the same one. Everything
/// keyed by a row - run clocks, finish edges, activation, agent slots - keys by this pair.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct RowKey {
    pub publisher: String,
    pub id: String,
}

impl RowKey {
    pub fn new(publisher: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            publisher: publisher.into(),
            id: id.into(),
        }
    }
}

/// A row's publisher as the session server stores it: the identity a UI client gave the stream,
/// qualified by that client.
///
/// A publish stream lives in one UI client, so the same identity from two attached clients is two
/// publishers: neither can replace or withdraw the other's rows, and a client's rows go when it
/// leaves. UI publisher identities never contain `/`.
/// The namespace of the publishers a session server holds itself, for panes with no UI to publish
/// through. Client ids start at 1, so it never meets a client's own publishers.
pub const SESSION_PUBLISHER_NAMESPACE: crate::layout::shared::ClientId = 0;

/// Longest `--name` a publisher may give itself.
pub const MAX_PUBLISHER_NAME: usize = 64;

/// Whether `name` is an acceptable publisher name: the same alphabet as extension ids.
pub fn publisher_name_is_valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_PUBLISHER_NAME
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

/// The stable identity a publisher has within its pane, before the server qualifies it.
pub fn publisher_id(extension: Option<&str>, name: Option<&str>) -> String {
    match (extension, name) {
        (Some(extension), None) => extension.to_string(),
        (Some(extension), Some(name)) => format!("{extension}.{name}"),
        (None, name) => format!("publish:{}", name.unwrap_or("default")),
    }
}

pub fn qualified_publisher(client: crate::layout::shared::ClientId, publisher: &str) -> String {
    format!("{client}/{publisher}")
}

/// The client and the client's own identity of a server-qualified publisher.
pub fn publisher_owner(qualified: &str) -> Option<(crate::layout::shared::ClientId, &str)> {
    let (client, publisher) = qualified.split_once('/')?;
    Some((client.parse().ok()?, publisher))
}

/// One logical agent or activity inside a pane that publishes several.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PublishedRow {
    /// Publisher-chosen identity, opaque to rozi and stable across updates. Unique only within
    /// its publisher; see [`RowKey`].
    ///
    /// Never a position: tabs are reordered and closed, and an index-keyed run clock would hand
    /// one tab's elapsed time to whichever tab slid into its place.
    pub id: String,
    /// Server-owned identity of the stream that published this row. Whatever a publisher sends
    /// here is overwritten.
    #[serde(default)]
    pub publisher: String,
    /// Server-owned copy of the kind the publisher declared when its stream opened. Whatever a
    /// publisher sends here is overwritten.
    #[serde(default, deserialize_with = "super::tolerant::deserialize")]
    #[cfg_attr(feature = "schema-gen", schemars(with = "PublisherKind"))]
    pub kind: PublisherKind,
    pub title: String,
    /// Same vocabulary and same sanitization as [`PaneStatus::value`].
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The row the publisher is currently displaying; at most one is true.
    ///
    /// This is what lets a finish on a *background* row raise an alert even while the pane is
    /// focused - looking at the pane only ever acknowledges the row on screen.
    #[serde(default)]
    pub active: bool,
    /// Server-owned run start, mirroring [`PaneRuntimeState::work_started_at`] per row. Whatever
    /// a publisher sends here is overwritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_started_at: Option<u64>,
    /// Absolute directory this row's work happens in, on the pane's host. A program running
    /// several sessions behind one terminal often runs each in its own Git worktree, so the pane's
    /// own cwd says nothing about where any one of them is. Absent means the pane's cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Server-owned project of [`Self::cwd`]. Whatever a publisher sends here is overwritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<RowProject>,
    /// The agent's own conversation id for this row, when the row is one: what `--resume` takes.
    ///
    /// It ties the row to the pane's [`AgentIntegrationReport`]: the hook-driven report speaks
    /// for the row whose native session it names, unless the row names a
    /// [`Self::live_session`] instead, so several conversations behind one client
    /// stay listed while the one the hooks follow keeps their fresher state. It is also what
    /// resurrection resumes when this row is the active one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session: Option<String>,
    /// The session id the process running this row reports its hooks under, when that is not
    /// [`Self::native_session`].
    ///
    /// A conversation can move to another process under a new id while it is still resumed by its
    /// first one, as Claude Code does when it sends a conversation to the background. Hook reports
    /// then name the new id, and only a report naming it speaks for the row; the first process's
    /// last report no longer does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_session: Option<String>,
    /// Whether a hook report, rather than the publisher, set this row's status and reason.
    /// Server-owned: whatever a publisher sends here is overwritten.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reported: bool,
}

impl PublishedRow {
    pub fn key(&self) -> RowKey {
        RowKey::new(self.publisher.clone(), self.id.clone())
    }

    pub fn has_key(&self, key: &RowKey) -> bool {
        self.publisher == key.publisher && self.id == key.id
    }

    pub fn is_agent(&self) -> bool {
        self.kind == PublisherKind::Agent
    }
}

/// The Git project a published row's `cwd` lies in, as the session server resolved it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct RowProject {
    /// Project root containing the row's `cwd`: a linked worktree's own root, not its repository.
    pub root: String,
    /// Primary checkout `root` is a linked worktree of; see [`PaneRuntimeState::repository`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Branch checked out at `root`, or a short commit id when `HEAD` is detached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// The single state a pane shows for a set of published rows.
///
/// Severity order rather than recency: pane chrome answers "is anything in here demanding
/// attention", so one blocked row outranks any number of working ones, and any working row
/// outranks the ones that have finished. Returns `None` for an empty set, which is a pane that
/// publishes nothing rather than a pane whose agents are all idle.
pub fn aggregate_row_state(rows: &[PublishedRow]) -> Option<DetectedAgentState> {
    let mut state = None;
    for row in rows {
        let value = row.status.trim();
        if value.eq_ignore_ascii_case(pane_status::BLOCKED) {
            return Some(DetectedAgentState::Blocked);
        }
        // A custom status is an active run by the same rule `status_ends_run` uses elsewhere.
        if !status_ends_run(Some(value)) {
            state = Some(DetectedAgentState::Working);
        } else if state.is_none() {
            state = Some(DetectedAgentState::Idle);
        }
    }
    state
}

/// The agent status shared by clients and the session server.
///
/// Explicit active reports remain authoritative, but a detected blocked prompt elevates over a
/// stale quiescent `idle`/`done` report. This prevents OpenCode permission prompts from reading as
/// completed while preserving reported-only status consumers.
pub fn effective_agent_status<'a>(
    reported: Option<&'a PaneStatus>,
    detected: Option<&'a DetectedAgent>,
) -> Option<&'a str> {
    let reported = reported.map(|status| status.value.as_str());
    if detected.is_some_and(|agent| agent.state == DetectedAgentState::Blocked)
        && status_is_quiescent(reported)
    {
        return Some(pane_status::BLOCKED);
    }
    reported.or_else(|| detected.map(detected_agent_status))
}

impl From<TerminalCommandPhase> for PaneCommandPhase {
    fn from(phase: TerminalCommandPhase) -> Self {
        match phase {
            TerminalCommandPhase::Unknown => Self::Unknown,
            TerminalCommandPhase::Prompt => Self::Prompt,
            TerminalCommandPhase::Input => Self::Input,
            TerminalCommandPhase::Executing => Self::Executing,
            TerminalCommandPhase::Completed { exit_status } => Self::Completed { exit_status },
        }
    }
}

/// Authoritative pane runtime state: the server-owned `TerminalPty`/
/// `TerminalScreen` pair is the source of truth for all of this, combining shell-integration OSC
/// reports with native process-inspection fallbacks per [`PaneCwdSource`]'s precedence order.
///
/// `cwd` is always the *best available displayable* path regardless of source; `cwd_host` is set
/// only when that path names a location on a different host than the **session server** (a remote
/// `OSC 7` report over SSH into the server's machine, for instance). Under `--remote`, the server
/// still owns this comparison — paths on the remote session host have `cwd_host = None` even though
/// they are not on the client's machine. Client-local filesystem consumers (file tree, profile
/// save of paths) must therefore also check whether the client is remote-attached before treating
/// a `cwd_host`-free path as local. Spawn requests sent to the session server may still carry the
/// server-relative cwd.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneRuntimeState {
    /// Unique within the server instance, even when a client reuses a generation or
    /// a keep-open pane replaces a command with its shell. Older peers omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_launch: Option<u64>,
    pub cwd: Option<String>,
    pub cwd_host: Option<String>,
    /// Server-computed compact cwd for pane chrome: project-qualified when inside a detected Git
    /// project, otherwise home-relative or absolute. Optional for compatibility with older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_path: Option<String>,
    /// Absolute path of the Git project containing `cwd`, as the session server sees it. Set only
    /// for a server-local `cwd` — a `cwd_host` path names a filesystem the server cannot probe.
    /// This, not `cwd`, is what the sidebar groups agents by, so a pane in `repo/src` lands in the
    /// same project as one in `repo`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Checked-out branch of `project_root`, or a short commit id when `HEAD` is detached. Read
    /// from `HEAD` on a slow tick rather than derived from `cwd`, since a checkout changes it
    /// without the directory moving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// Primary checkout when `project_root` is a linked Git worktree of it. A worktree is its own
    /// project, but named after its directory (`.claude/worktrees/fix-login`) it reads as an
    /// unrelated one; this is what lets it be labelled with the repository it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    pub cwd_source: PaneCwdSource,
    pub command_phase: PaneCommandPhase,
    /// Process group id of the job running in the foreground, on the session server's host:
    /// its leader's pid. Set only while a command runs and where the platform can read it.
    ///
    /// The group, not each member, because a running program spawns and reaps children
    /// constantly while its group stays put. This is what lets a program that enumerates its own
    /// processes tell which of them is the one in this pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_pid: Option<u32>,
    /// Reconciled logical foreground identity as a normalized executable basename, never a path or
    /// command line. Shell intent is retained for interpreted commands; native evidence replaces a
    /// shell alias or function when the platform can prove which executable took over.
    pub foreground_program: Option<String>,
    /// Whether [`Self::foreground_program`] is a shell rather than a program a shell runs: the
    /// pane's own launch shell or a common shell name. Judged by the session server, on the host
    /// that runs the pane - a client's shell configuration says nothing about another machine's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub foreground_shell: bool,
    /// Basename-only identities observed across the PTY's current foreground process group.
    ///
    /// POSIX terminals arbitrate input at process-group granularity, so there is no universally
    /// correct single "input process" for pipelines or wrappers. Split-aware input routing checks
    /// this complete, sampled set and falls back to [`Self::foreground_program`] when native
    /// process inspection is unavailable (notably on Windows).
    #[serde(default, skip_serializing_if = "boxed_strings_are_empty")]
    pub foreground_programs: Box<[String]>,
    /// Absolute path of the foreground executable, set **only** when [`Self::foreground_program`]
    /// does not resolve on the session server's own `PATH`.
    ///
    /// A pane started through a shell alias, a `./target` binary, or anything else off `PATH`
    /// reports a name that no later launch could run, so a client replaying that program (profile
    /// capture) launches this path instead. `None` is the ordinary case and means "the name is
    /// enough" - or that the platform cannot read the path, which is every Windows pane.
    ///
    /// Like [`Self::foreground_arguments`], this describes a command that is running *now*: a pane
    /// at its prompt reports neither, even though [`Self::foreground_program`] still names the
    /// last command it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_executable: Option<String>,
    /// Arguments [`Self::foreground_program`] was launched with, `argv[0]` excluded.
    ///
    /// A name says which program a pane is running; only the arguments say what it is doing with
    /// it, which is why a captured profile replays them - `claude` and `claude
    /// --dangerously-skip-permissions` are the same executable and different panes. Empty while the
    /// pane sits at a prompt with nothing running, when the platform cannot read another process's
    /// arguments (macOS, Windows), when the inspected process is not the program the pane reports
    /// running, or when an argument could not survive being typed back at a prompt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreground_arguments: Vec<String>,
    /// The most recently observed exit status, from either an `OSC 133;D` report or the PTY child
    /// itself exiting. Sticky across the next command's `Prompt`/`Input` phases so callers can
    /// still show "last command exited N" at a fresh prompt.
    pub last_exit_status: Option<i32>,
    #[serde(default)]
    pub status: Option<PaneStatus>,
    #[serde(default)]
    pub detected_agent: Option<DetectedAgent>,
    /// Which launch of the pane's screen-detected agent [`Self::detected_agent`] describes, counted
    /// per pane. A new agent process - a supervisor restarting one under the same name, say - is a
    /// new lifecycle rather than a state change, so a client compares this before reading an edge:
    /// a run that died with its process did not finish, and the restart's loading screen reading
    /// idle must not say it did.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub agent_launch: u64,
    /// Unix timestamp for the current active agent run. It is retained while an agent is blocked
    /// or reports another non-quiescent status, so clients can show one continuous run age after a
    /// block/resume transition and after detach/reattach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_started_at: Option<u64>,
    /// Logical agents or activities this pane's program published for itself; empty for a pane that
    /// publishes nothing - which is nearly all of them, and the path that stays unchanged.
    ///
    /// A pane is one PTY but need not be one agent. A client with its own tab bar runs several
    /// sessions behind one terminal and can only ever *draw* the one in view, so screen detection
    /// sees a single state for several runs and cannot tell which of them it belongs to. A program
    /// that knows all of them reports them here instead, and the server stops scraping that pane.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<PublishedRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<Box<AgentIntegrationReport>>,
    /// Whether the session server is recording this pane with `rozi record`. Clients mark the pane
    /// for as long as it is, so a recording is never invisible.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recording: bool,
    /// What the pane's program registered for drag and drop (OSC 72), so a client knows where a
    /// drag goes before it reaches the pane.
    #[serde(default, skip_serializing_if = "PaneDragAndDrop::is_empty")]
    pub drag_and_drop: PaneDragAndDrop,
    /// The command running in the pane once it is worth listing, or how the last listed one ended
    /// until another starts. A server without it leaves the Activity tab to what programs report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Box<PaneCommand>>,
    /// Monotonic per-pane counter, bumped only when some other field in this struct actually
    /// changed. [`super::ServerMessage::PaneRuntimeChanged`] carries this so a client that received
    /// updates out of order (should not happen on a single ordered connection, but is cheap
    /// insurance) can detect and ignore a stale one.
    pub sequence: u64,
}

/// A command that has run in a pane for a while without anyone using it, such as a build.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneCommand {
    /// The program and, where the platform can read them, its arguments. Untrusted text.
    pub line: String,
    /// Unix timestamp.
    pub started_at: u64,
    /// What the program itself reports (OSC 9;4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<PaneProgress>,
    /// Set once the command has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<CommandResult>,
}

/// Progress a running program reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneProgress {
    /// 0 to 100, unless the program does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    /// Something has failed already, though the program is still running.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failing: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
}

/// How a command ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct CommandResult {
    /// Unix timestamp.
    pub finished_at: u64,
    /// `None` when the shell reported none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<i32>,
}

/// What a pane's program registered for drag and drop (OSC 72).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneDragAndDrop {
    /// Set while the program accepts drops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drops: Option<PaneDropRegistration>,
    /// Set while the program offers drags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drags: Option<PaneDragRegistration>,
}

impl PaneDragAndDrop {
    pub fn is_empty(&self) -> bool {
        self.drops.is_none() && self.drags.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneDropRegistration {
    /// The `i` key the program registered with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<u32>,
    /// Extra MIME types the program asked for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mimes: Vec<String>,
    /// The protocol machine id of the host running the program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PaneDragRegistration {
    /// The `i` key the program registered with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<u32>,
    /// The protocol machine id of the host running the program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
}

impl From<&tui_lipan::dnd::ChildRegistration> for PaneDragAndDrop {
    fn from(registration: &tui_lipan::dnd::ChildRegistration) -> Self {
        Self {
            drops: registration
                .drops
                .as_ref()
                .map(|drops| PaneDropRegistration {
                    client_id: drops.client_id,
                    mimes: drops.mimes.iter().map(|m| m.to_string()).collect(),
                    machine_id: drops.machine_id.as_deref().map(str::to_owned),
                }),
            drags: registration
                .drags
                .as_ref()
                .map(|drags| PaneDragRegistration {
                    client_id: drags.client_id,
                    machine_id: drags.machine_id.as_deref().map(str::to_owned),
                }),
        }
    }
}

impl From<&PaneDragAndDrop> for tui_lipan::dnd::ChildRegistration {
    fn from(registration: &PaneDragAndDrop) -> Self {
        Self {
            drops: registration
                .drops
                .as_ref()
                .map(|drops| tui_lipan::dnd::DropRegistration {
                    client_id: drops.client_id,
                    mimes: drops.mimes.iter().map(|m| m.as_str().into()).collect(),
                    machine_id: drops.machine_id.as_deref().map(Into::into),
                }),
            drags: registration
                .drags
                .as_ref()
                .map(|drags| tui_lipan::dnd::DragRegistration {
                    client_id: drags.client_id,
                    machine_id: drags.machine_id.as_deref().map(Into::into),
                }),
        }
    }
}

/// What a report's `working` becomes if the screen shows the agent has stopped. See
/// [`AgentIntegrationReport::unless_quiet`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct QuietFallback {
    #[serde(deserialize_with = "super::tolerant::deserialize")]
    #[cfg_attr(feature = "schema-gen", schemars(with = "super::AgentState"))]
    pub state: super::AgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The agent has confirmed the turn ended. Without it the fallback is only provisional, so
    /// with no screen to read the report holds `working` until a confirmation arrives.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct AgentIntegrationReport {
    pub integration: String,
    pub identity: AgentIdentity,
    pub reference: super::AgentRef,
    #[serde(deserialize_with = "super::tolerant::deserialize")]
    #[cfg_attr(feature = "schema-gen", schemars(with = "super::AgentState"))]
    pub state: super::AgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session: Option<String>,
    /// Set when the reporter cannot know a later report will follow, such as a hook that another
    /// hook can stop the turn after. Every other report outranks the screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless_quiet: Option<QuietFallback>,
    pub seq: u64,
    pub reported_at_unix_ms: u64,
}

/// Clean and bound display text the way the session server sanitizes pane statuses and row fields.
pub fn clean_pane_text(value: &str, limit: usize) -> Option<String> {
    let value = tui_lipan::utils::sanitize_display_text(value)
        .trim()
        .chars()
        .take(limit)
        .collect::<String>();
    (!value.is_empty()).then_some(value)
}

/// Whether `value` is an acceptable native session reference: an opaque identifier, kept exactly
/// as given, so it is validated rather than cleaned.
pub fn native_session_is_valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
}

/// The cleaned `(status, native_session)` a canonical agent row will install with on the server.
pub fn canonical_row_response_scope(row: &PublishedRow) -> Option<(String, Option<String>)> {
    let status = clean_pane_text(&row.status, super::PANE_STATUS_MAX_LEN)?;
    let native_session = row
        .native_session
        .as_deref()
        .filter(|session| native_session_is_valid(session))
        .map(str::to_string);
    Some((status, native_session))
}

/// The ids that may own a response: rows `sanitize_rows` will install with their id untouched,
/// within [`super::MAX_PANE_ROWS`], and whose cleaned id no other installed row shares. An id that
/// cleaning would change, or that collides after cleaning, is ambiguous and cannot own a response.
pub fn canonical_published_row_ids(rows: &[PublishedRow]) -> std::collections::HashSet<String> {
    let installed: Vec<(&str, String)> = rows
        .iter()
        .filter_map(|row| {
            clean_pane_text(&row.status, super::PANE_STATUS_MAX_LEN)?;
            Some((
                row.id.as_str(),
                clean_pane_text(&row.id, super::PANE_STATUS_MAX_LEN)?,
            ))
        })
        .take(super::MAX_PANE_ROWS)
        .collect();
    installed
        .iter()
        .filter(|(raw, cleaned)| {
            raw == cleaned
                && installed
                    .iter()
                    .filter(|(_, other)| other == cleaned)
                    .count()
                    == 1
        })
        .map(|(_, cleaned)| cleaned.clone())
        .collect()
}

/// Validate a single semantic agent response payload against the protocol limits.
pub fn validate_agent_response_payload(
    response: &crate::control::AgentResponsePayload,
) -> std::result::Result<(), (&'static str, String)> {
    if response.read_requests.len() > 64 || response.read_requests.iter().any(|id| id.len() > 64) {
        return Err((
            "invalid-argument",
            "a response can report at most 64 request ids of at most 64 bytes each".into(),
        ));
    }
    if response.text.len() > super::MAX_AGENT_RESPONSE_BYTES
        || response.turn_id.as_ref().is_some_and(|id| id.len() > 1024)
    {
        return Err((
            "invalid-argument",
            "agent response exceeds the 1 MiB text or 1024 byte turn id limit".into(),
        ));
    }
    Ok(())
}

/// Validate the responses carried by a publisher update against the kind, row ownership, sequence,
/// and per-update size limits. Shared by the session server and the client's replay cache so the
/// client never retains a response the server will reject.
pub fn validate_published_responses(
    kind: super::PublisherKind,
    rows: &[PublishedRow],
    responses: &[crate::control::PublishedAgentResponse],
) -> std::result::Result<(), (&'static str, String)> {
    if responses.is_empty() {
        return Ok(());
    }
    if kind != super::PublisherKind::Agent || responses.len() > super::MAX_RESPONSES_PER_UPDATE {
        return Err((
            "invalid-argument",
            "only agent publishers may publish responses, at most 64 per update".into(),
        ));
    }
    if responses
        .iter()
        .map(crate::control::PublishedAgentResponse::wire_len)
        .sum::<usize>()
        > super::MAX_AGENT_RESPONSES_UPDATE_BYTES
    {
        return Err((
            "invalid-argument",
            "an update's responses exceed the 4 MiB total limit".into(),
        ));
    }
    let canonical = canonical_published_row_ids(rows);
    let mut ids = std::collections::HashSet::new();
    for item in responses {
        validate_agent_response_payload(&item.response)?;
        if item.seq == 0 || !ids.insert(&item.id) || !canonical.contains(&item.id) {
            return Err((
                "invalid-argument",
                "each response needs a unique owned row id and a positive sequence".into(),
            ));
        }
    }
    Ok(())
}
