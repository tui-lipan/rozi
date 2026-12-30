//! What the global Agents view lists, as a pure projection of `State`.
//!
//! Kept apart from the overlay that draws it because two sources feed it and the rule joining them
//! is the interesting part: foreground and connected parked sessions publish live pane state,
//! while other sessions contribute semantic summaries, placed in their projects by
//! the same monitors' project summaries. The overlay renders whatever comes out; this is where the
//! boundary between the two is decided.

use crate::session::protocol::pane_status;
use crate::state::{AgentLocation, AgentPickerFilter, AgentPickerTab, AgentSection, State};

/// The Git checkout an agent works in, as its session server placed it: what the Agents tab groups
/// by and Projects counts under. Paths, not names, so two repositories that share a directory name
/// stay apart; the host is the row's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentCheckout {
    /// The checkout's root: the primary checkout, or a linked worktree.
    pub root: String,
    /// The primary checkout `root` belongs to, `root` itself when it is the primary one.
    pub repository: String,
    /// The branch checked out at `root`, or a short commit when `HEAD` is detached.
    pub branch: Option<String>,
    /// How the host that owns these paths compares them. Windows shells can report one directory
    /// in different casings, so `C:\Work\rozi` and `c:\work\rozi` are the same checkout there.
    pub family: crate::platform::paths::PathFamily,
}

impl AgentCheckout {
    /// A checkout at `root`, compared by the rules its path's own shape says its host uses.
    pub(crate) fn new(root: String, repository: Option<String>, branch: Option<String>) -> Self {
        let family = crate::platform::paths::PathFamily::of_path(&root);
        Self {
            repository: repository.unwrap_or_else(|| root.clone()),
            root,
            branch,
            family,
        }
    }

    fn from_summary(summary: &crate::session::protocol::ProjectSummary) -> Self {
        Self::new(
            summary.root.clone(),
            Some(summary.repository_root().to_string()),
            summary.branch.clone(),
        )
    }

    /// Whether `root` is this checkout, by its host's rules.
    pub fn is_at(&self, root: &str) -> bool {
        self.family.paths_equal(&self.root, root)
    }

    /// The checkout's identity: equal for every spelling its host treats as the same directory.
    pub fn root_key(&self) -> String {
        self.key(&self.root)
    }

    /// The repository's identity, as [`Self::root_key`] is the checkout's.
    pub fn repository_key(&self) -> String {
        self.key(&self.repository)
    }

    fn key(&self, path: &str) -> String {
        self.family.identity(path)
    }
}

/// One row of the global Agents view: an agent, where it is running, and what it is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GlobalAgentRow {
    pub location: AgentLocation,
    /// Which agent definition this is (`claude`, `codex`): what runs of one program cluster by.
    /// Never shown; [`Self::agent`] is its name.
    pub agent_id: String,
    /// The checkout it works in, when it works in one.
    pub checkout: Option<AgentCheckout>,
    /// The agent's own name (`Codex`, `Claude Code`). Several runs of one program share it.
    pub agent: String,
    /// What a person calls this run: [`Self::agent`], numbered by its handle beside another run
    /// of its kind in its session (`Codex 2`).
    pub name: crate::view::agent_names::AgentName,
    /// The agent's handle (`codex-2`), which a search finds it by too.
    pub handle: Option<String>,
    /// What the agent works on, when it named its work (`Fix SSH reconnect`): what tells one run of
    /// a program from another.
    pub task: Option<String>,
    /// What the agent's terminal title names, for a run that named no task. See
    /// [`crate::session::protocol::agent_title::screen_title`].
    pub screen_title: Option<String>,
    /// The machine it is on, `None` for this one.
    pub host: Option<String>,
    pub session: String,
    /// The status exactly as reported. Rendered through the Agents tab's own vocabulary, so the two
    /// surfaces never spell the same state two ways.
    pub status: String,
    /// Why the agent is in its state, as it said (`Permission required`).
    pub reason: Option<String>,
    /// A blocker recognized in the live screen.
    pub blocker: Option<std::sync::Arc<crate::session::protocol::AgentBlocker>>,
    /// The agent finished a run this client has not looked at. See
    /// [`crate::state::AgentAttention`].
    pub finished_unseen: bool,
    /// The replies it rests for, while it waits on its own requests. See
    /// [`crate::session::protocol::AgentRuntime::awaited_replies`].
    pub awaited_replies: Option<u32>,
    /// Another agent's request started its current or latest run.
    pub helper: bool,
    pub follow_ups: Option<bool>,
    /// The time the row shows, by the Agents tab's rule: how long a working or blocked state has
    /// held, what a finished run cost, and nothing for an idle agent. See
    /// [`crate::view::sidebar::agents::elapsed`].
    ///
    /// Live panes only. Local and remote summaries expose a change time, but the UI has no
    /// maintained elapsed timer for them; remote clocks may also differ from this client's.
    pub elapsed: Option<std::time::Duration>,
    /// The repository the agent works in, named after its primary checkout when the agent works in
    /// a linked worktree.
    pub project: Option<String>,
    /// The branch checked out where the agent works.
    pub branch: Option<String>,
    /// Which of several rows this is that would otherwise read exactly the same - one program's
    /// untitled runs in one checkout - and `None` for every row that reads apart on its own.
    pub ordinal: Option<usize>,
    /// A run its client keeps behind the one it shows. See
    /// [`crate::view::sidebar::agents::is_background_run`]. Another session's summary does not say,
    /// so its rows are never marked.
    pub background: bool,
    /// Which host to ask about the checkout's pull request, and as what repository: the session's
    /// own host. `None` outside a checkout, and for one reached through an SSH shell in a pane,
    /// whose paths belong to a machine rozi has no channel to.
    pub pull_request_source: Option<PullRequestSource>,
    /// The pull request of the branch checked out where the agent works, once its host has said.
    pub pull_request: Option<crate::state::AgentPullRequest>,
}

/// A repository whose pull requests a host can look up, named by that host's path for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PullRequestSource {
    pub host: Option<crate::session::remote::RemoteTarget>,
    pub repository: String,
}

/// Where to ask about `checkout`'s pull request when it is on `host`, and what that host has said.
fn pull_request_of(
    state: &State,
    host: Option<&crate::session::remote::RemoteTarget>,
    checkout: Option<&AgentCheckout>,
) -> (
    Option<PullRequestSource>,
    Option<crate::state::AgentPullRequest>,
) {
    let Some(checkout) = checkout else {
        return (None, None);
    };
    (
        Some(PullRequestSource {
            host: host.cloned(),
            repository: checkout.repository.clone(),
        }),
        state.agent_pull_requests.find(
            host,
            &checkout.root,
            checkout.branch.as_deref(),
            checkout.family,
        ),
    )
}

impl GlobalAgentRow {
    /// The host and session identity a tab uses, including the attached session's target.
    pub fn session_tab(&self, state: &State) -> AgentPickerTab {
        let target = match &self.location {
            AgentLocation::Here { .. } => state.current().remote_target.clone(),
            AgentLocation::OtherSession { target, .. } => target.clone(),
        };
        AgentPickerTab::Session {
            target,
            session: self.session.clone(),
        }
    }

    /// Like the mobile inbox, collect equally named projects across sessions and hosts.
    pub fn project_tab_name(&self) -> &str {
        self.project.as_deref().unwrap_or(&self.session)
    }

    /// Follows the attention order of [`Self::rank`], so each section is one run of rows.
    pub fn section(&self) -> AgentSection {
        use crate::session::protocol::ActivityState;
        if self.needs_attention() {
            return AgentSection::NeedsYou;
        }
        match ActivityState::from_status(self.display_status()) {
            ActivityState::Working | ActivityState::Custom => AgentSection::Working,
            _ => AgentSection::Idle,
        }
    }

    pub fn in_tab(&self, state: &State, tab: &AgentPickerTab) -> bool {
        match tab {
            AgentPickerTab::All => true,
            AgentPickerTab::Session { .. } => self.session_tab(state) == *tab,
            AgentPickerTab::Project(name) => self.project_tab_name() == name,
            AgentPickerTab::Status(section) => self.section() == *section,
        }
    }

    /// The status this agent presents in the UI: `done` while a finish is unseen, `idle` once
    /// looked at, `working` while it waits for replies to its own requests, and the raw status
    /// otherwise.
    pub fn display_status(&self) -> &str {
        crate::view::sidebar::agents::waiting_display_status(
            self.raw_status(),
            self.finished_unseen,
            self.awaited_replies,
        )
    }

    /// The status as the agent reported it, `idle` when it reported none.
    pub fn raw_status(&self) -> &str {
        match self.status.trim() {
            "" => pane_status::IDLE,
            status => status,
        }
    }

    /// How much this row wants the user, lowest first. See
    /// [`crate::session::protocol::ActivityState::attention_rank`].
    pub fn rank(&self) -> u8 {
        crate::session::protocol::ActivityState::from_status(self.display_status())
            .attention_rank(self.finished_unseen)
    }

    /// Whether this agent wants the user: waiting on them, failed, or finished a run nobody has
    /// looked at. What `focus-next-agent-needing-attention` steps through.
    pub fn needs_attention(&self) -> bool {
        self.rank() <= crate::session::protocol::ActivityState::Done.attention_rank(true)
    }

    pub fn is_here(&self) -> bool {
        matches!(self.location, AgentLocation::Here { .. })
    }

    /// Whether this is the agent on screen: in the focused pane of the session on screen and, for
    /// one of several agents a program runs there, the one it shows. Focusing a pane reveals only
    /// that one.
    pub fn is_on_screen(&self, state: &State) -> bool {
        let AgentLocation::Here { pane, row } = &self.location else {
            return false;
        };
        state.current().focused_pane == Some(*pane)
            && row.as_ref().is_none_or(|key| {
                state
                    .current()
                    .workspaces
                    .iter()
                    .flat_map(|workspace| &workspace.panes)
                    .find(|candidate| candidate.id == *pane)
                    .is_some_and(|pane| {
                        pane.terminal
                            .effective_rows()
                            .iter()
                            .any(|row| row.has_key(key) && row.active)
                    })
            })
    }

    /// What the agent works on: the task it named, else what its terminal title says. `None` for a
    /// run known only by its agent's name.
    pub fn work(&self) -> Option<&str> {
        self.task.as_deref().or(self.screen_title.as_deref())
    }

    /// What the row is called: its work when it names some, else the agent, numbered only when
    /// another row would otherwise read the same. As Activity names each run of a cluster.
    pub fn title(&self) -> String {
        let title = self.work().map_or_else(|| self.name.text(), str::to_string);
        match self.ordinal {
            Some(number) => format!("{title} #{number}"),
            None => title,
        }
    }

    /// `rozi (fix-login)`: the project and the branch checked out there.
    pub fn place(&self) -> Option<String> {
        let project = self.project.as_deref()?;
        Some(match self.branch.as_deref() {
            Some(branch) => format!("{project} ({branch})"),
            None => project.to_string(),
        })
    }

    /// The state word the row shows, `Done` for a finished run nobody has looked at, and `Idle`
    /// once looked at.
    pub fn status_label(&self) -> String {
        crate::view::sidebar::agents::row_status_label(self.display_status(), self.finished_unseen)
    }

    /// `Fix SSH reconnect · Codex · backend@workbox` — what, who, then where, on one searchable
    /// line. The place belongs in the label rather than the description because it is the half a
    /// user types.
    pub fn label(&self) -> String {
        crate::view::vocabulary::fields(
            std::iter::once(self.title())
                .chain(self.work().is_some().then(|| self.name.text()))
                .chain([crate::view::vocabulary::session_at(
                    &self.session,
                    self.host.as_deref(),
                )]),
        )
    }

    /// What else a search should find a row by: its host's spec, the project and branch it works
    /// in, and why it is in its state.
    pub fn search_aliases(&self, state: &State) -> Vec<String> {
        let target = match &self.location {
            AgentLocation::Here { .. } => state.current().remote_target.as_ref(),
            AgentLocation::OtherSession { target, .. } => target.as_ref(),
        };
        target
            .map(|target| target.to_spec())
            .into_iter()
            .chain(self.handle.clone())
            .chain(self.place())
            .chain(self.reason.clone())
            .chain(
                self.pull_request
                    .as_ref()
                    .map(|pull_request| format!("#{}", pull_request.number)),
            )
            .collect()
    }

    /// `Blocked · Permission required · 4m00s · rozi (fix-login)`: the state, why, for how long,
    /// and in which checkout.
    pub fn description(&self) -> String {
        let mut parts = vec![self.status_label()];
        parts.extend(self.reason.clone());
        parts.extend(self.elapsed.map(crate::view::sidebar::agents::format_age));
        parts.extend(self.place());
        crate::view::vocabulary::fields(parts)
    }
}

/// Tab identities are stable when the counts and attention markers change. Always derive them
/// from the full list, so typing a query does not move or remove tabs.
pub(crate) fn picker_tabs(state: &State, rows: &[GlobalAgentRow]) -> Vec<(AgentPickerTab, String)> {
    let Some(picker) = &state.agent_picker else {
        return Vec::new();
    };
    let mut tabs = match state.agent_picker_filter {
        AgentPickerFilter::Session => {
            let mut sessions = Vec::new();
            for row in rows {
                let tab = row.session_tab(state);
                if !sessions.contains(&tab) {
                    sessions.push(tab);
                }
            }
            if picker.tab != AgentPickerTab::All && !sessions.contains(&picker.tab) {
                sessions.push(picker.tab.clone());
            }
            sessions.sort_by_key(|tab| {
                (
                    matches!(
                        tab,
                        AgentPickerTab::Session {
                            target: Some(_),
                            ..
                        }
                    ),
                    tab.label(state),
                )
            });
            sessions
                .into_iter()
                .map(|tab| {
                    let label = tab.label(state);
                    (tab, label)
                })
                .collect::<Vec<_>>()
        }
        AgentPickerFilter::Project => {
            let mut projects = std::collections::BTreeMap::new();
            for row in rows {
                let (count, attention) =
                    projects.entry(row.project_tab_name()).or_insert((0, false));
                *count += 1;
                *attention |= row.needs_attention();
            }
            if let AgentPickerTab::Project(name) = &picker.tab {
                projects.entry(name).or_default();
            }
            let mut projects = projects.into_iter().collect::<Vec<_>>();
            projects.sort_by_key(|(name, (_, attention))| (!attention, name.to_lowercase()));
            projects
                .into_iter()
                .map(|(name, (count, attention))| {
                    let marker = if attention { "● " } else { "" };
                    (
                        AgentPickerTab::Project(name.to_owned()),
                        format!("{marker}{name} {count}"),
                    )
                })
                .collect()
        }
        AgentPickerFilter::Status => [
            AgentSection::NeedsYou,
            AgentSection::Working,
            AgentSection::Idle,
        ]
        .into_iter()
        .map(|section| {
            let count = rows.iter().filter(|row| row.section() == section).count();
            (
                AgentPickerTab::Status(section),
                format!("{} {count}", section.title()),
            )
        })
        .collect(),
    };
    tabs.push((AgentPickerTab::All, AgentPickerTab::All.label(state)));
    tabs
}

/// The repository an Activity row works in, named after its primary checkout when it is a linked
/// worktree, and the branch it has checked out.
fn row_project(row: &crate::view::sidebar::agents::AgentRow) -> (Option<String>, Option<String>) {
    let path = row
        .repository
        .as_deref()
        .or(row.project_root.as_deref())
        .or(row.cwd.as_deref());
    (path.map(project_name), row.branch.clone())
}

fn project_name(path: &str) -> String {
    crate::platform::paths::path_segments(path)
        .last()
        .map_or_else(|| path.to_string(), |name| (*name).to_string())
}

/// A summary's row: the agent another session reports, placed in the checkout its session's project
/// summaries put it in.
fn summary_row(
    state: &State,
    agent: &crate::session::protocol::AgentSummary,
    target: Option<&crate::session::remote::RemoteTarget>,
    projects: &[crate::session::protocol::ProjectSummary],
) -> GlobalAgentRow {
    let checkout =
        crate::session::protocol::checkout_of(projects, &agent.session, agent.pane(), agent.row());
    let (pull_request_source, pull_request) = pull_request_of(
        state,
        target,
        checkout.map(AgentCheckout::from_summary).as_ref(),
    );
    GlobalAgentRow {
        location: AgentLocation::OtherSession {
            target: target.cloned(),
            session: agent.session.clone(),
            pane: agent.pane(),
            row: agent.row().cloned(),
        },
        agent_id: agent.agent.clone(),
        checkout: checkout.map(AgentCheckout::from_summary),
        agent: agent.label.clone(),
        name: crate::view::agent_names::AgentName::from_summary(agent),
        handle: agent.handle.clone(),
        task: agent
            .task
            .as_deref()
            .and_then(|task| crate::session::protocol::agent_title::task_title(task, &agent.label)),
        screen_title: agent.screen_title.clone(),
        host: target.map(|target| state.remote_target_label(target)),
        session: agent.session.clone(),
        status: agent.state.as_str().to_string(),
        reason: crate::view::sidebar::agents::awaited_replies_note(agent.awaited_replies())
            .or_else(|| agent.reason.clone()),
        blocker: agent.blocker.clone(),
        finished_unseen: state.agent_attention.summary_finished_unseen(agent),
        awaited_replies: agent.awaited_replies(),
        helper: agent.helper,
        follow_ups: agent.follow_ups,
        elapsed: None,
        project: checkout.map(|checkout| project_name(checkout.repository_root())),
        branch: checkout.and_then(|checkout| checkout.branch.clone()),
        ordinal: None,
        background: false,
        pull_request_source,
        pull_request,
    }
}

/// Where a row sits, for numbering rows that would otherwise read the same: its pane, then its
/// place among that pane's agents. Stable while states change, and the order Activity numbers the
/// same runs in, so one run carries one number everywhere.
type Seat = (crate::pane::id::PaneId, usize);

/// Number the rows that would otherwise read exactly the same - same title, same agent beside a
/// task, same session and host, same project and branch - by where they sit. Every other row stays
/// unnumbered.
fn number_twins(rows: &mut [(GlobalAgentRow, Seat)]) {
    // What a row shows: its title, the agent beside a task, and where it runs. Two programs with
    // the same task already read apart by the agent's name, as they do in Activity.
    let key = |row: &GlobalAgentRow| {
        (
            row.title(),
            row.work().is_some().then(|| row.name.text()),
            row.session.clone(),
            row.host.clone(),
            row.place(),
        )
    };
    let keys: Vec<_> = rows.iter().map(|(row, _)| key(row)).collect();
    let ordinals: Vec<Option<usize>> = (0..rows.len())
        .map(|index| {
            let mut twins: Vec<usize> = (0..rows.len())
                .filter(|other| keys[*other] == keys[index])
                .collect();
            if twins.len() < 2 {
                return None;
            }
            twins.sort_by_key(|other| rows[*other].1);
            twins
                .iter()
                .position(|other| *other == index)
                .map(|at| at + 1)
        })
        .collect();
    for ((row, _), ordinal) in rows.iter_mut().zip(ordinals) {
        row.ordinal = ordinal;
    }
}

/// Every agent this client knows about, the ones most in need of attention first. Among equally
/// urgent ones, those another agent put to work come last.
///
/// Ordering is by state and then by identity, never by timestamp. The only clock the remote rows
/// carry belongs to the machine that stamped it, so sorting one host's minutes against another's
/// would reshuffle the list whenever two machines disagreed about the time. A stable order is also
/// what lets a monitor poll land while the overlay is open without moving the cursor onto a
/// different agent than the one under it a moment ago.
pub(crate) fn global_agent_rows(state: &State) -> Vec<GlobalAgentRow> {
    let attachments: Vec<_> = state.navigation_attachments().collect();
    let mut rows: Vec<(GlobalAgentRow, Seat)> = attachments
        .iter()
        .flat_map(|attachment| live_attachment_rows(state, attachment))
        .collect();
    rows.extend(monitor_agent_rows(state, &attachments));
    number_twins(&mut rows);
    let mut rows: Vec<GlobalAgentRow> = rows.into_iter().map(|(row, _)| row).collect();
    rows.sort_by(|a, b| {
        a.rank()
            .cmp(&b.rank())
            .then_with(|| a.helper.cmp(&b.helper))
            .then_with(|| b.is_here().cmp(&a.is_here()))
            .then_with(|| a.host.cmp(&b.host))
            .then_with(|| a.session.cmp(&b.session))
            .then_with(|| a.location.pane().cmp(&b.location.pane()))
            .then_with(|| a.location.row().cmp(&b.location.row()))
    });
    rows
}

/// Monitor snapshots only contribute sessions without an authoritative pane-backed source.
fn monitor_agent_rows(
    state: &State,
    attachments: &[&crate::state::Attachment],
) -> Vec<(GlobalAgentRow, Seat)> {
    let local = state.local_agent_snapshot.iter().map(|snapshot| {
        (
            None,
            snapshot.agents.as_slice(),
            snapshot.projects.as_slice(),
        )
    });
    let remote = state.remote.agents.iter().map(|(target, agents)| {
        let projects = state
            .remote
            .projects
            .get(target)
            .map_or(&[][..], Vec::as_slice);
        (Some(target), agents.as_slice(), projects)
    });
    local
        .chain(remote)
        .flat_map(|(target, agents, projects)| {
            agents
                .iter()
                .enumerate()
                .filter(move |(_, agent)| {
                    !attachments.iter().any(|attachment| {
                        attachment.remote_target.as_ref() == target
                            && attachment.session_name.as_deref() == Some(agent.session.as_str())
                    })
                })
                .map(move |(index, agent)| {
                    (
                        summary_row(state, agent, target, projects),
                        (agent.pane(), index),
                    )
                })
        })
        .collect()
}

fn live_attachment_rows(
    state: &State,
    attachment: &crate::state::Attachment,
) -> Vec<(GlobalAgentRow, Seat)> {
    let Some(session) = attachment.session_name.as_deref() else {
        return Vec::new();
    };
    let host = attachment
        .remote_target
        .as_ref()
        .map(|target| state.remote_target_label(target));
    let names = crate::view::agent_names::SessionHandles::live(attachment);
    let mut rows = Vec::new();
    for row in crate::view::sidebar::agents::attachment_agent_rows(state, attachment) {
        let Some(identity) = row.identity.clone() else {
            continue;
        };
        let (project, branch) = row_project(&row);
        let checkout = row
            .project_root
            .clone()
            .map(|root| AgentCheckout::new(root, row.repository.clone(), row.branch.clone()));
        let elapsed = crate::view::sidebar::agents::elapsed(
            row.display_status().unwrap_or(pane_status::IDLE),
            row.finished_unseen,
            row.age,
            row.run,
        )
        .map(|(elapsed, _)| elapsed);
        let seat = (row.pane_id, row.order);
        let background = crate::view::sidebar::agents::is_background_run(&row);
        let (pull_request_source, pull_request) = if row.cwd_host.is_none() {
            pull_request_of(state, attachment.remote_target.as_ref(), checkout.as_ref())
        } else {
            (None, None)
        };
        let global = GlobalAgentRow {
            location: if std::ptr::eq(attachment, state.current()) {
                AgentLocation::Here {
                    pane: row.pane_id,
                    row: row.slot.as_ref().map(|slot| slot.key.clone()),
                }
            } else {
                AgentLocation::OtherSession {
                    target: attachment.remote_target.clone(),
                    session: session.to_string(),
                    pane: row.pane_id,
                    row: row.slot.as_ref().map(|slot| slot.key.clone()),
                }
            },
            task: row.task.as_deref().and_then(|task| {
                crate::session::protocol::agent_title::task_title(task, &identity.label)
            }),
            screen_title: row.screen_title,
            agent_id: identity.id,
            checkout,
            name: names.name(&identity.label, row.handle.as_deref()),
            handle: row.handle,
            agent: identity.label,
            host: host.clone(),
            session: session.to_string(),
            status: row.status.unwrap_or_default(),
            reason: row.reason,
            blocker: row.blocker,
            finished_unseen: row.finished_unseen,
            awaited_replies: row.awaited_replies,
            helper: row.helper,
            follow_ups: row.follow_ups,
            elapsed,
            project,
            branch,
            ordinal: None,
            background,
            pull_request_source,
            pull_request,
        };
        rows.push((global, seat));
    }
    rows
}

/// The row the Agents view opens on: the agent on screen, as every picker opens on what you are
/// in, else whichever one most wants attention.
pub(crate) fn initial_agent_location(state: &State) -> Option<AgentLocation> {
    let rows = global_agent_rows(state);
    rows.iter()
        .find(|row| row.is_on_screen(state))
        .or(rows.first())
        .map(|row| row.location.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::pull_requests::WorkStatus;
    use crate::session::protocol::AgentSummary;
    use crate::session::remote::RemoteTarget;

    fn summary(session: &str, pane: crate::pane::id::PaneId, state: &str) -> AgentSummary {
        AgentSummary {
            reference: crate::session::protocol::AgentRef::for_test(pane, 0, None),
            session: session.into(),
            agent: "codex".into(),
            label: "Codex".into(),
            state: crate::session::protocol::AgentState::from_status(state),
            reason: None,
            blocker: None,
            task: None,
            screen_title: None,
            completions: 0,
            answered: 0,
            held: 0,
            awaiting: 0,
            helper: false,
            follow_ups: None,
            seen: None,
            changed_at: 0,
            handle: None,
            numbered: false,
        }
    }

    fn state_with_hosts(hosts: &[(&str, Vec<AgentSummary>)]) -> State {
        let mut state = State::new(
            crate::config::Config::default(),
            tui_lipan::Theme::default(),
        );
        for (alias, agents) in hosts {
            state
                .remote
                .agents
                .insert(RemoteTarget::Alias((*alias).into()), agents.clone());
        }
        state
    }

    #[test]
    fn connected_background_panes_replace_monitor_copies_and_disconnected_ones_do_not() {
        use crate::session::protocol::{DetectedAgent, DetectedAgentState, ProjectSummary};
        use crate::state::{Attachment, ConnectionState, Pane};
        for target in [None, Some(RemoteTarget::Alias("workbox".into()))] {
            let mut state = state_with_hosts(&[("other", vec![summary("dev", 2, "working")])]);
            let mut attachment = Attachment::new();
            attachment.session_name = Some("dev".into());
            attachment.remote_target = target.clone();
            attachment.connection = ConnectionState::Connected;
            let mut pane = Pane::new(1, 100, Default::default());
            pane.terminal.cwd = Some("/srv/live".into());
            pane.terminal.project_root = Some("/srv/live".into());
            pane.terminal.git_branch = Some("main".into());
            pane.terminal.detected_agent = Some(DetectedAgent {
                blocker: None,
                agent: crate::session::protocol::AgentIdentity::new("codex", "Codex").into(),
                state: DetectedAgentState::Blocked,
            });
            attachment.workspaces[0].panes.push(pane);
            state.background.insert(7, attachment);
            let projects = vec![ProjectSummary {
                session: "dev".into(),
                root: "/srv/stale".into(),
                repository: None,
                branch: Some("old".into()),
                panes: vec![1],
                rows: Vec::new(),
            }];
            match &target {
                Some(target) => {
                    state
                        .remote
                        .agents
                        .insert(target.clone(), vec![summary("dev", 1, "error")]);
                    state.remote.projects.insert(target.clone(), projects);
                }
                None => {
                    state.local_agent_snapshot =
                        Some(crate::session::discovery::LocalAgentSnapshot {
                            sessions: Vec::new(),
                            agents: vec![summary("dev", 1, "error")],
                            projects,
                        })
                }
            }
            let location = AgentLocation::OtherSession {
                target: target.clone(),
                session: "dev".into(),
                pane: 1,
                row: None,
            };
            let rows = global_agent_rows(&state);
            assert_eq!(
                rows.len(),
                2,
                "a same-named session on another host remains visible"
            );
            let row = rows.iter().find(|row| row.location == location).unwrap();
            assert_eq!(
                row.status, "blocked",
                "live panes outrank their monitor copy"
            );
            assert_eq!(row.project.as_deref(), Some("live"));
            let key = target
                .as_ref()
                .map_or_else(|| "local".into(), RemoteTarget::to_spec);
            let sections = state.project_sections();
            let section = sections.iter().find(|section| section.key == key).unwrap();
            assert_eq!(
                section
                    .rows
                    .iter()
                    .map(|row| row.content.label.as_str())
                    .collect::<Vec<_>>(),
                ["live", "main", "dev"]
            );
            assert_eq!(
                section.rows[2].target,
                crate::state::RowTarget::Agent(location.clone())
            );
            assert_eq!(
                section.rows[2].content.tone,
                crate::state::SidebarTone::Blocked
            );

            state.background.get_mut(&7).unwrap().connection = ConnectionState::Disconnected;
            let rows = global_agent_rows(&state);
            let row = rows.iter().find(|row| row.location == location).unwrap();
            assert_eq!(
                row.status, "error",
                "disconnected panes must not mask a newer monitor snapshot"
            );
            assert_eq!(row.project.as_deref(), Some("stale"));
            let sections = state.project_sections();
            let section = sections.iter().find(|section| section.key == key).unwrap();
            assert_eq!(section.rows[0].content.label, "stale");
            match &target {
                Some(target) => {
                    state.remote.agents.remove(target);
                    state.remote.projects.remove(target);
                }
                None => state.local_agent_snapshot = None,
            }
            assert_eq!(
                global_agent_rows(&state).len(),
                1,
                "a disconnected attachment is not a live fallback"
            );
            assert!(
                state
                    .project_sections()
                    .iter()
                    .all(|section| section.key != key)
            );
        }
    }

    #[test]
    fn parked_published_agents_keep_their_checkout_task_and_activation_target() {
        use crate::state::{Attachment, ConnectionState, Pane};
        let mut state = state_with_hosts(&[]);
        let target = RemoteTarget::Alias("workbox".into());
        let mut attachment = Attachment::new();
        attachment.session_name = Some("backend".into());
        attachment.remote_target = Some(target.clone());
        attachment.connection = ConnectionState::Connected;
        let mut pane = Pane::new(3, 100, Default::default());
        pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("codex", "Codex").into(),
            state: crate::session::protocol::DetectedAgentState::Idle,
        });
        pane.terminal.cwd = Some("/srv/api".into());
        pane.terminal.project_root = Some("/srv/api".into());
        pane.terminal.git_branch = Some("main".into());
        let published: crate::session::protocol::PublishedRow = serde_json::from_str(
            r#"{
            "publisher":"worker","id":"fix","kind":"agent","title":"Fix reconnect",
            "status":"blocked","reason":"Permission required","cwd":"/srv/api-fix",
            "project":{"root":"/srv/api-fix","repository":"/srv/api","branch":"fix"}
        }"#,
        )
        .unwrap();
        let key = published.key();
        pane.terminal.published_rows.push(published);
        attachment.workspaces[0].panes.push(pane);
        state.background.insert(7, attachment);
        let rows = global_agent_rows(&state);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].task.as_deref(), Some("Fix reconnect"));
        assert_eq!(rows[0].branch.as_deref(), Some("fix"));
        assert_eq!(rows[0].project.as_deref(), Some("api"));
        assert_eq!(rows[0].reason.as_deref(), Some("Permission required"));
        assert_eq!(
            rows[0].location,
            AgentLocation::OtherSession {
                target: Some(target.clone()),
                session: "backend".into(),
                pane: 3,
                row: Some(key.clone()),
            }
        );
        let sections = state.project_sections();
        let checkout = sections[0]
            .rows
            .iter()
            .find(|row| row.content.label == "fix")
            .unwrap();
        assert_eq!(checkout.content.tone, crate::state::SidebarTone::Blocked);
        let session = sections[0]
            .rows
            .iter()
            .find(|row| row.parent.as_deref() == Some("checkout:/srv/api-fix"))
            .unwrap();
        assert_eq!(
            session.target,
            crate::state::RowTarget::Agent(rows[0].location.clone())
        );

        let pane = &mut state.background.get_mut(&7).unwrap().workspaces[0].panes[0];
        let mut record = crate::session::protocol::AgentRecord::from(
            crate::session::protocol::AgentRef::for_test(pane.id, 1, Some(key)),
        );
        record.request_task = Some(std::sync::Arc::new(crate::session::protocol::AgentTask {
            label: "Check the follow-up".into(),
            delivered_at_unix_ms: 7,
        }));
        pane.agents.push(record);
        assert_eq!(
            global_agent_rows(&state)[0].task.as_deref(),
            Some("Check the follow-up")
        );
    }

    /// The whole point of the view: the thing that wants an answer is the thing under the cursor
    /// when it opens, whichever machine it happens to be on.
    #[test]
    fn rows_lead_with_what_wants_attention_across_every_host() {
        let state = state_with_hosts(&[
            ("alpha", vec![summary("dev", 1, "working")]),
            (
                "beta",
                vec![summary("api", 2, "idle"), summary("api", 3, "blocked")],
            ),
        ]);
        let rows = global_agent_rows(&state);
        let order: Vec<_> = rows
            .iter()
            .map(|row| (row.host.as_deref().unwrap(), row.status.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![("beta", "blocked"), ("alpha", "working"), ("beta", "idle")]
        );
        assert_eq!(
            initial_agent_location(&state),
            Some(AgentLocation::OtherSession {
                target: Some(RemoteTarget::Alias("beta".into())),
                session: "api".into(),
                pane: 3,
                row: None,
            })
        );
    }

    /// An agent that ended its turn to wait for its helpers needs nobody yet, and among equally
    /// urgent agents a person's own come before the helpers.
    #[test]
    fn an_agent_awaiting_replies_is_working_and_helpers_come_last() {
        let mut orchestrator = summary("dev", 3, "idle");
        (orchestrator.completions, orchestrator.held) = (1, 1);
        orchestrator.awaiting = 2;
        orchestrator.seen = Some(0);
        let mut helper = summary("dev", 1, "working");
        helper.helper = true;
        let mut state = state_with_hosts(&[(
            "alpha",
            vec![helper, summary("dev", 2, "working"), orchestrator.clone()],
        )]);
        let rows = global_agent_rows(&state);
        let listed: Vec<_> = rows
            .iter()
            .map(|row| (row.location.pane(), row.section()))
            .collect();
        assert_eq!(
            listed,
            [2, 3, 1].map(|pane| (pane, crate::state::AgentSection::Working))
        );
        assert_eq!(rows[1].status, "idle", "what it reported stays as it is");
        assert_eq!(rows[1].description(), "Working · Awaiting 2 replies");

        // Once the server lets go of the finish, it is one to look at.
        (orchestrator.held, orchestrator.awaiting) = (0, 0);
        let target = RemoteTarget::Alias("alpha".into());
        state.remote.agents.insert(target, vec![orchestrator]);
        let rows = global_agent_rows(&state);
        assert_eq!(rows[0].section(), crate::state::AgentSection::NeedsYou);
        assert_eq!(rows[0].description(), "Done");
    }

    /// A row has to say which machine it is on before it says anything else about itself — the
    /// label is what a user searches, and "Codex" alone is the one thing they already know.
    #[test]
    fn a_remote_row_names_its_host_and_session() {
        let state = state_with_hosts(&[("workbox", vec![summary("backend", 1, "blocked")])]);
        let rows = global_agent_rows(&state);
        assert_eq!(rows[0].label(), "Codex · backend@workbox");
        assert_eq!(rows[0].description(), "Blocked");
    }

    /// Several sessions of one program differ only by what each works on and where: the task
    /// leads the searchable label, and the reason, project, and branch fill the description.
    #[test]
    fn a_published_session_names_its_work_and_its_worktree() {
        let row = GlobalAgentRow {
            location: AgentLocation::Here {
                pane: 1,
                row: Some(crate::session::protocol::RowKey::new("sessions", "fix")),
            },
            agent_id: "claude".into(),
            checkout: None,
            agent: "Claude Code".into(),
            name: crate::view::agent_names::AgentName::plain("Claude Code"),
            handle: None,
            awaited_replies: None,
            helper: false,
            follow_ups: None,
            task: Some("fix login redirect".into()),
            screen_title: None,
            host: None,
            session: "dev".into(),
            status: "blocked".into(),
            reason: Some("Permission required".into()),
            blocker: None,
            finished_unseen: false,
            elapsed: Some(std::time::Duration::from_secs(240)),
            project: Some("rozi".into()),
            branch: Some("worktree-fix".into()),
            ordinal: None,
            background: false,
            pull_request_source: None,
            pull_request: None,
        };
        assert_eq!(row.title(), "fix login redirect");
        assert_eq!(row.label(), "fix login redirect · Claude Code · dev");
        assert_eq!(
            row.description(),
            "Blocked · Permission required · 4m00s · rozi (worktree-fix)"
        );

        let agent_row = crate::view::sidebar::agents::AgentRow {
            pane_id: 1,
            workspace_index: 0,
            pane_index: 0,
            title: "Claude Code".into(),
            status: None,
            activity: None,
            age: None,
            run: None,
            cwd: Some("/x/rozi/.claude/worktrees/fix".into()),
            cwd_host: None,
            project_root: Some("/x/rozi/.claude/worktrees/fix".into()),
            subpath: None,
            branch: Some("worktree-fix".into()),
            repository: Some("/x/rozi".into()),
            finished_unseen: false,
            slot: None,
            identity: Some(crate::session::protocol::AgentIdentity::new(
                "claude",
                "Claude Code",
            )),
            task: None,
            reason: None,
            blocker: None,
            order: 0,
            screen_title: None,
            handle: None,
            awaited_replies: None,
            helper: false,
            follow_ups: None,
        };
        assert_eq!(
            row_project(&agent_row),
            (Some("rozi".into()), Some("worktree-fix".into()))
        );
    }

    /// The list is what to look at next: an agent waiting on the user, then a finished run nobody
    /// has read, and only then one still working, which needs nothing from anyone yet.
    #[test]
    fn unread_finishes_outrank_agents_still_working() {
        let mut finished = summary("api", 3, "idle");
        finished.completions = 1;
        let mut state = state_with_hosts(&[(
            "workbox",
            vec![
                summary("api", 1, "working"),
                summary("api", 2, "idle"),
                finished.clone(),
                summary("api", 4, "blocked"),
                summary("api", 5, "done"),
            ],
        )]);
        state.agent_attention.observe(
            &finished.reference,
            0,
            crate::state::FirstSighting::Baseline,
        );
        for agent in &state.remote.agents[&RemoteTarget::Alias("workbox".into())] {
            state.agent_attention.observe(
                &agent.reference,
                agent.completions,
                crate::state::FirstSighting::Baseline,
            );
        }
        let order: Vec<_> = global_agent_rows(&state)
            .iter()
            .map(|row| (row.location.pane(), row.status_label()))
            .collect();
        assert_eq!(
            order,
            vec![
                (4, "Blocked".to_string()),
                (3, "Done".to_string()),
                (1, "Working".to_string()),
                (2, "Idle".to_string()),
                (5, "Idle".to_string()),
            ]
        );
    }

    /// An agent in another session is placed in its project by the same monitor's project
    /// summaries, so the view can say where it works without attaching.
    #[test]
    fn a_summary_is_placed_in_the_checkout_its_session_reports() {
        let mut agent = summary("api", 4, "working");
        agent.task = Some("✳ fix reconnect".into());
        agent.reason = Some("Running tests".into());
        let mut state = state_with_hosts(&[("workbox", vec![agent])]);
        state.remote.projects.insert(
            RemoteTarget::Alias("workbox".into()),
            vec![crate::session::protocol::ProjectSummary {
                session: "api".into(),
                root: "/src/rozi/.worktrees/fix".into(),
                repository: Some("/src/rozi".into()),
                branch: Some("fix-ssh".into()),
                panes: vec![4],
                rows: Vec::new(),
            }],
        );
        // The host answers for the whole repository; the agent's pull request is its worktree's.
        state.agent_pull_requests.hosts.insert(
            Some(RemoteTarget::Alias("workbox".into())),
            [(
                "/src/rozi".to_string(),
                found_pull_requests(&[
                    ("/src/rozi", "main", 1, WorkStatus::Open),
                    ("/src/rozi/.worktrees/fix", "fix-ssh", 7, WorkStatus::Failed),
                ]),
            )]
            .into(),
        );
        let rows = global_agent_rows(&state);
        assert_eq!(rows[0].task.as_deref(), Some("fix reconnect"));
        assert_eq!(rows[0].place().as_deref(), Some("rozi (fix-ssh)"));
        assert_eq!(
            rows[0].pull_request_source,
            Some(PullRequestSource {
                host: Some(RemoteTarget::Alias("workbox".into())),
                repository: "/src/rozi".into(),
            })
        );
        let found = rows[0].pull_request.clone().unwrap();
        assert_eq!(
            crate::view::vocabulary::pull_request_badge(&found),
            "#7 Failed"
        );
        let aliases = rows[0].search_aliases(&state);
        assert!(aliases.contains(&"rozi (fix-ssh)".to_string()));
        assert!(aliases.contains(&"#7".to_string()));

        // A failed lookup keeps what the one before it found, which may no longer be true.
        for statuses in state
            .agent_pull_requests
            .hosts
            .values_mut()
            .flat_map(|repositories| repositories.values_mut())
        {
            statuses.unavailable = true;
        }
        let stale = global_agent_rows(&state)[0].pull_request.clone().unwrap();
        assert_eq!(
            crate::view::vocabulary::pull_request_badge(&stale),
            "#7 Failed · Stale"
        );

        // The checkout moved on to another branch before its host looked again: #7 is not its.
        state
            .remote
            .projects
            .get_mut(&RemoteTarget::Alias("workbox".into()))
            .unwrap()[0]
            .branch = Some("other".into());
        assert_eq!(global_agent_rows(&state)[0].pull_request, None);
    }

    /// What a host found, for each checkout path: the branch it had then, and that branch's pull
    /// request.
    fn found_pull_requests(
        checkouts: &[(&str, &str, u64, WorkStatus)],
    ) -> crate::git::pull_requests::WorktreeStatuses {
        crate::git::pull_requests::WorktreeStatuses {
            checkouts: checkouts
                .iter()
                .map(|(path, _, number, status)| {
                    (
                        path.to_string(),
                        crate::git::pull_requests::PullRequestStatus {
                            number: *number,
                            status: *status,
                        },
                    )
                })
                .collect(),
            branches: checkouts
                .iter()
                .map(|(path, branch, _, _)| (path.to_string(), branch.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    /// An agent in the session on screen gets this machine's answer for its checkout, only while
    /// its pane is still on the branch that answer was for.
    #[test]
    fn a_live_agent_shows_its_branchs_pull_request_until_the_branch_changes() {
        use crate::state::Pane;
        let mut state = state_with_hosts(&[]);
        state.current_mut().session_name = Some("dev".into());
        let mut pane = Pane::new(42, 100, Default::default());
        pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("codex", "Codex").into(),
            state: crate::session::protocol::DetectedAgentState::Working,
        });
        pane.terminal.cwd = Some("/src/rozi".into());
        pane.terminal.project_root = Some("/src/rozi".into());
        pane.terminal.git_branch = Some("feat".into());
        state.current_mut().workspaces[0].panes.push(pane);
        state.agent_pull_requests.hosts.insert(
            None,
            [(
                "/src/rozi".to_string(),
                found_pull_requests(&[("/src/rozi", "feat", 5, WorkStatus::Passed)]),
            )]
            .into(),
        );
        let rows = global_agent_rows(&state);
        assert_eq!(rows[0].pull_request_source.as_ref().unwrap().host, None);
        assert_eq!(rows[0].pull_request.as_ref().map(|pr| pr.number), Some(5));

        let pane = state.current_mut().workspaces[0]
            .panes
            .iter_mut()
            .find(|pane| pane.id == 42)
            .unwrap();
        pane.terminal.git_branch = Some("main".into());
        assert_eq!(global_agent_rows(&state)[0].pull_request, None);
    }

    /// Two untitled runs of one program in one session and checkout read the same, so each is
    /// numbered by where it sits - in the label a search matches too. A row that reads apart on its
    /// own keeps no number.
    #[test]
    fn rows_that_would_read_the_same_are_numbered() {
        let untitled = |pane| {
            let mut agent = summary("api", pane, "idle");
            agent.label = "OpenCode".into();
            agent
        };
        let mut titled = untitled(3);
        titled.task = Some("fix reconnect".into());
        let state = state_with_hosts(&[("workbox", vec![untitled(5), untitled(2), titled])]);
        let mut titles: Vec<_> = global_agent_rows(&state)
            .iter()
            .map(|row| (row.location.pane(), row.title(), row.label()))
            .collect();
        titles.sort();
        assert_eq!(
            titles,
            vec![
                (
                    2,
                    "OpenCode #1".to_string(),
                    "OpenCode #1 · api@workbox".to_string()
                ),
                (
                    3,
                    "fix reconnect".to_string(),
                    "fix reconnect · OpenCode · api@workbox".to_string()
                ),
                (
                    5,
                    "OpenCode #2".to_string(),
                    "OpenCode #2 · api@workbox".to_string()
                ),
            ]
        );
    }

    /// Two programs working on the same task read apart by their names, so neither is numbered.
    #[test]
    fn the_same_task_in_two_programs_is_not_numbered() {
        let working = |pane, label: &str| {
            let mut agent = summary("api", pane, "working");
            agent.label = label.into();
            agent.task = Some("Review PR #183".into());
            agent
        };
        let state = state_with_hosts(&[(
            "workbox",
            vec![working(1, "Claude Code"), working(2, "Codex")],
        )]);
        let rows = global_agent_rows(&state);
        assert!(rows.iter().all(|row| row.ordinal.is_none()));
        assert!(rows.iter().all(|row| row.title() == "Review PR #183"));
    }

    /// An elapsed time is the field a reader trusts without checking, and the only timestamp a
    /// summary carries was stamped by another machine's clock. See [`GlobalAgentRow::elapsed`].
    #[test]
    fn a_remote_row_claims_no_elapsed_time() {
        let state = state_with_hosts(&[("workbox", vec![summary("backend", 1, "working")])]);
        assert_eq!(global_agent_rows(&state)[0].elapsed, None);
    }

    /// The session on screen reports itself through its live panes. A monitor snapshot of the same
    /// session is the staler of the two answers, and listing both would show them side by side.
    #[test]
    fn the_session_on_screen_is_not_listed_twice() {
        let target = RemoteTarget::Alias("workbox".into());
        let mut state = state_with_hosts(&[("workbox", vec![summary("backend", 1, "blocked")])]);
        assert_eq!(global_agent_rows(&state).len(), 1);

        state.current_mut().session_name = Some("backend".into());
        state.current_mut().remote_target = Some(target);
        // No panes in this bare state, so the live half contributes nothing and the snapshot half
        // is suppressed: the row is gone rather than duplicated.
        assert!(global_agent_rows(&state).is_empty());
    }

    /// A different session on the same host is a different agent, and stays listed.
    #[test]
    fn another_session_on_the_attached_host_stays_listed() {
        let target = RemoteTarget::Alias("workbox".into());
        let mut state = state_with_hosts(&[(
            "workbox",
            vec![summary("backend", 1, "blocked"), summary("web", 2, "idle")],
        )]);
        state.current_mut().session_name = Some("backend".into());
        state.current_mut().remote_target = Some(target);
        let rows = global_agent_rows(&state);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session, "web");
    }

    #[test]
    fn other_local_sessions_join_remote_rows_without_repeating_the_current_session() {
        let mut state = state_with_hosts(&[("workbox", vec![summary("dev", 9, "working")])]);
        state.current_mut().session_name = Some("dev".into());
        state.local_agent_snapshot = Some(crate::session::discovery::LocalAgentSnapshot {
            projects: Vec::new(),
            sessions: Vec::new(),
            agents: vec![summary("dev", 1, "idle"), summary("api", 2, "blocked")],
        });
        let rows = global_agent_rows(&state);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label(), "Codex · api");
        assert_eq!(
            rows[0].location,
            AgentLocation::OtherSession {
                target: None,
                session: "api".into(),
                pane: 2,
                row: None,
            }
        );
        assert_eq!(rows[1].label(), "Codex · dev@workbox");
        assert_eq!(rows[0].elapsed, None);
    }

    /// Monitored summaries follow the server's `numbered` decision so a lone live agent that still
    /// shares a conversation with an exited partner keeps its number.
    #[test]
    fn monitored_summaries_follow_the_servers_numbering() {
        let mut solo_numbered = summary("api", 2, "idle");
        solo_numbered.handle = Some("codex-2".into());
        solo_numbered.numbered = true;

        let mut solo_plain = summary("web", 3, "idle");
        solo_plain.handle = Some("codex-2".into());
        solo_plain.numbered = false;

        let state = state_with_hosts(&[("workbox", vec![solo_numbered, solo_plain])]);
        let names: Vec<(crate::pane::id::PaneId, String)> = global_agent_rows(&state)
            .into_iter()
            .map(|row| (row.location.pane(), row.name.text()))
            .collect();
        assert!(names.contains(&(2, "Codex 2".to_string())), "{names:?}");
        assert!(names.contains(&(3, "Codex".to_string())), "{names:?}");
    }
}
