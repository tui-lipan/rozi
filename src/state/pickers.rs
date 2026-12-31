use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;

use tui_lipan::rank_search_palette_indices_with_mode;
use tui_lipan::{ItemDescription, OverlayId, SearchItem, SearchMatchMode, TextInput};

use crate::config::ProfileEntry;
use crate::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};

use crate::control::pick::{PickAction, PickRow, PickTab};
use crate::pane::id::PaneId;

pub struct SaveProfileState {
    pub input: TextInput,
    pub pending_overwrite: bool,
}

pub struct ProfilePickerState {
    pub entries: Vec<ProfileEntry>,
    pub input: TextInput,
    /// Index into [`Self::entries`] for the highlighted profile.
    pub selected: usize,
    /// Entry index awaiting a second Ctrl+D to confirm deletion.
    pub pending_delete: Option<usize>,
    pub pending_open: Option<usize>,
    pub running: HashMap<String, DiscoveredSessionStatus>,
    pub pending_apply: Option<usize>,
    pub apply_mode: bool,
}

/// A repository picker scoped to the host and project root of the pane that opened it.
pub struct WorktreePickerState {
    pub cwd: String,
    /// Primary checkout supplied by the pane before the first Git list returns.
    pub repository: String,
    pub target: Option<crate::session::remote::RemoteTarget>,
    pub entries: Vec<crate::git::worktrees::WorktreeInfo>,
    pub sessions: Vec<DiscoveredSession>,
    pub input: TextInput,
    pub selected: usize,
    pub pending_list: Option<u64>,
    pub pending_status: Option<u64>,
    /// Coalesce manual refreshes received while a shared status lookup is running.
    pub forced_status_refresh: bool,
    pub list_refresh: WorktreeReadRefresh,
    pub status_refresh: WorktreeReadRefresh,
    pub statuses: crate::git::pull_requests::WorktreeStatuses,
    /// A checkout whose removal waits for a second Ctrl+K.
    pub pending_remove: Option<PendingWorktreeRemove>,
    pub form: Option<WorktreeFormState>,
    pub error: Option<String>,
    /// Opened from the sidebar straight into the new-worktree form: there is no list behind the
    /// form, so closing or submitting it closes the whole overlay.
    pub standalone_form: bool,
}

impl WorktreePickerState {
    /// The same searchable fields for palette ranking and action selection validation.
    pub(crate) fn search_item(&self, index: usize) -> Option<SearchItem<usize>> {
        let tree = self.entries.get(index)?;
        let description = crate::view::vocabulary::checkout_description(tree, &self.statuses);
        Some(
            SearchItem::new(
                crate::view::vocabulary::checkout_branch(tree).into_owned(),
                index,
            )
            .aliases([tree.path.clone()])
            .description(ItemDescription::new().right(format!("  {description}"))),
        )
    }

    pub(crate) fn selected_entry(&self) -> Option<&crate::git::worktrees::WorktreeInfo> {
        let item = self.search_item(self.selected)?;
        (!rank_search_palette_indices_with_mode(
            &[item],
            self.input.text(),
            SearchMatchMode::Hybrid,
            |_, _, score| score as f64,
        )
        .is_empty())
        .then(|| &self.entries[self.selected])
    }

    pub fn new(cwd: String, target: Option<crate::session::remote::RemoteTarget>) -> Self {
        Self {
            repository: cwd.clone(),
            cwd,
            target,
            entries: Vec::new(),
            sessions: Vec::new(),
            input: TextInput::new(""),
            selected: 0,
            pending_list: None,
            pending_status: None,
            forced_status_refresh: false,
            list_refresh: Default::default(),
            status_refresh: Default::default(),
            statuses: Default::default(),
            pending_remove: None,
            form: None,
            error: None,
            standalone_form: false,
        }
    }
}

/// Retry deadlines belong to a visible repository, so closing or changing scope retires them.
#[derive(Clone, Debug, Default)]
pub struct WorktreeReadRefresh {
    pub due: Option<Instant>,
    pub failures: usize,
}

impl WorktreeReadRefresh {
    pub fn completed(&mut self, failed: bool, retryable: bool) {
        use std::time::Duration;
        let delay = if failed {
            self.failures = self.failures.saturating_add(1);
            retryable.then(|| [1, 3, 10, 60][self.failures.saturating_sub(1).min(3)])
        } else {
            self.failures = 0;
            Some(60)
        };
        self.due = delay.map(|seconds| Instant::now() + Duration::from_secs(seconds));
    }

    pub fn ready(&self) -> bool {
        self.due.is_some_and(|due| due <= Instant::now())
    }
}

/// A checkout armed for removal in the Worktrees picker, and what the confirming press adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingWorktreeRemove {
    pub path: String,
    pub kind: PendingWorktreeRemoveKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingWorktreeRemoveKind {
    /// The first press on a removable checkout; the next press removes it.
    Clean,
    /// Removal requires force; the next press confirms it.
    Force,
    /// The checkout's lock is stale; the next press lifts it and removes the checkout.
    StaleLock,
}

/// The last checkouts listed for each repository, per host, so the Worktrees picker opens with
/// rows while it refreshes them in the background rather than drawing an empty loading list.
#[derive(Clone, Debug, Default)]
pub struct WorktreeListCache {
    lists: Vec<(
        Option<crate::session::remote::RemoteTarget>,
        String,
        Vec<crate::git::worktrees::WorktreeInfo>,
    )>,
}

impl WorktreeListCache {
    /// Repositories remembered at once; the least recently listed is dropped first.
    const CAPACITY: usize = 8;

    pub fn get(
        &self,
        target: Option<&crate::session::remote::RemoteTarget>,
        cwd: &str,
    ) -> Option<&[crate::git::worktrees::WorktreeInfo]> {
        self.lists
            .iter()
            .find(|(host, repo, _)| host.as_ref() == target && repo == cwd)
            .map(|(_, _, list)| list.as_slice())
    }

    /// The list of the repository `cwd` belongs to: its own entry, or a list that has `cwd` as one
    /// of its checkouts. Every checkout of a repository lists the same worktrees, so moving into a
    /// sibling checkout needs no new request before it can show them.
    pub fn get_repository(
        &self,
        target: Option<&crate::session::remote::RemoteTarget>,
        cwd: &str,
    ) -> Option<&[crate::git::worktrees::WorktreeInfo]> {
        self.get(target, cwd).or_else(|| {
            self.lists
                .iter()
                .find(|(host, _, list)| {
                    host.as_ref() == target && list.iter().any(|tree| tree.path == cwd)
                })
                .map(|(_, _, list)| list.as_slice())
        })
    }

    pub fn put(
        &mut self,
        target: Option<crate::session::remote::RemoteTarget>,
        cwd: String,
        list: Vec<crate::git::worktrees::WorktreeInfo>,
    ) {
        self.forget(target.as_ref(), &cwd);
        self.lists.insert(0, (target, cwd, list));
        self.lists.truncate(Self::CAPACITY);
    }

    pub fn repository_label(
        &self,
        target: Option<&crate::session::remote::RemoteTarget>,
        cwd: &str,
        entries: &[crate::git::worktrees::WorktreeInfo],
    ) -> String {
        use crate::platform::paths::{path_leaf, path_segments};
        let root = entries
            .iter()
            .find(|tree| !tree.linked)
            .map_or(cwd, |tree| tree.path.as_str());
        let name = path_leaf(root).unwrap_or(root);
        let others: Vec<_> = self
            .lists
            .iter()
            .filter(|(host, _, _)| host.as_ref() == target)
            .filter_map(|(_, _, trees)| trees.iter().find(|tree| !tree.linked))
            .filter(|tree| tree.path != root && path_leaf(&tree.path) == Some(name))
            .map(|tree| path_segments(&tree.path))
            .collect();
        let parts = path_segments(root);
        for length in 1..=parts.len() {
            let suffix = &parts[parts.len() - length..];
            if others.iter().all(|other| !other.ends_with(suffix)) {
                return suffix.join("/");
            }
        }
        // A root that is itself a suffix of another needs its absolute spelling.
        root.to_string()
    }

    pub fn forget(&mut self, target: Option<&crate::session::remote::RemoteTarget>, cwd: &str) {
        self.lists
            .retain(|(host, repo, _)| !(host.as_ref() == target && repo == cwd));
    }
}

#[derive(Default)]
pub struct WorktreeStatusCache {
    entries: Vec<WorktreeStatusEntry>,
}

struct WorktreeStatusEntry {
    target: Option<crate::session::remote::RemoteTarget>,
    cwd: String,
    statuses: crate::git::pull_requests::WorktreeStatuses,
}

impl WorktreeStatusCache {
    pub fn get(
        &self,
        target: Option<&crate::session::remote::RemoteTarget>,
        cwd: &str,
    ) -> crate::git::pull_requests::WorktreeStatuses {
        self.entries
            .iter()
            .find(|entry| {
                entry.target.as_ref() == target
                    && (entry.cwd == cwd || entry.statuses.checkouts.contains_key(cwd))
            })
            .map(|entry| entry.statuses.clone())
            .unwrap_or_default()
    }

    pub fn put(
        &mut self,
        target: Option<crate::session::remote::RemoteTarget>,
        cwd: String,
        statuses: crate::git::pull_requests::WorktreeStatuses,
    ) {
        self.entries
            .retain(|entry| entry.target != target || entry.cwd != cwd);
        self.entries.insert(
            0,
            WorktreeStatusEntry {
                target,
                cwd,
                statuses,
            },
        );
        self.entries.truncate(8);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeFormField {
    Branch,
    Base,
    Path,
}

impl WorktreeFormField {
    pub const ORDER: [Self; 3] = [Self::Branch, Self::Base, Self::Path];

    pub fn label(self) -> &'static str {
        match self {
            Self::Branch => "Branch",
            Self::Base => "Base",
            Self::Path => "Path",
        }
    }
}

pub struct WorktreeFormState {
    pub choosing_branch: bool,
    pub branches: Vec<crate::git::worktrees::WorktreeBranch>,
    pub branch_query: TextInput,
    pub branch_selected: usize,
    pub pending_branches: Option<u64>,
    pub branch: TextInput,
    pub base: TextInput,
    pub path: TextInput,
    pub focus: WorktreeFormField,
    pub path_edited: bool,
    pub preview_revision: u64,
    pub pending_preview: Option<u64>,
    /// The repository's top-level directory the previewed path would add, when Git does not
    /// ignore it.
    pub unignored: Option<String>,
    pub pending_exclude: Option<u64>,
    pub error: Option<String>,
}

impl WorktreeFormState {
    pub fn new() -> Self {
        Self {
            choosing_branch: false,
            branches: Vec::new(),
            branch_query: TextInput::new(""),
            branch_selected: 0,
            pending_branches: None,
            branch: TextInput::new(""),
            base: TextInput::new("HEAD"),
            path: TextInput::new(""),
            focus: WorktreeFormField::Branch,
            path_edited: false,
            preview_revision: 0,
            pending_preview: None,
            unignored: None,
            pending_exclude: None,
            error: None,
        }
    }

    pub fn input(&self, field: WorktreeFormField) -> &TextInput {
        match field {
            WorktreeFormField::Branch => &self.branch,
            WorktreeFormField::Base => &self.base,
            WorktreeFormField::Path => &self.path,
        }
    }

    pub fn input_mut(&mut self, field: WorktreeFormField) -> &mut TextInput {
        match field {
            WorktreeFormField::Branch => &mut self.branch,
            WorktreeFormField::Base => &mut self.base,
            WorktreeFormField::Path => &mut self.path,
        }
    }

    pub fn cycle_focus(&mut self, forward: bool) {
        let position = Self::field_index(self.focus);
        let next = if forward {
            (position + 1) % 3
        } else {
            (position + 2) % 3
        };
        self.focus = WorktreeFormField::ORDER[next];
    }

    fn field_index(field: WorktreeFormField) -> usize {
        WorktreeFormField::ORDER
            .iter()
            .position(|item| *item == field)
            .unwrap()
    }
}

impl Default for WorktreeFormState {
    fn default() -> Self {
        Self::new()
    }
}

/// Shared by the sidebar and picker. A warning can change the next prompt,
/// never authorize a removal by itself. A new connection starts clean.
pub(crate) struct WorktreeRemovalWarning {
    pub message: String,
    pub connection: crate::session::client::ConnectionToken,
    pub cwd: String,
    pub branch: Option<String>,
}

/// Git work continues when the picker closes; completion is still delivered as a toast.
pub struct WorktreeOperation {
    pub request_id: u64,
    /// The attachment that sent the request, which need not still be the foreground one.
    pub epoch: u64,
    /// The connection the reply will come back on. Once that attachment is gone or has
    /// reconnected, no reply can arrive.
    pub connection: crate::session::client::ConnectionToken,
    pub cwd: String,
    pub kind: WorktreeOperationKind,
    /// The request, held until every operation started before this one has finished. `None` once
    /// it has been sent.
    pub queued: Option<crate::session::protocol::WorktreeRequest>,
    /// Open the new checkout's session when the create finishes, as long as its attachment is
    /// still in front. Set when the create was submitted from a form nothing else stays open for.
    pub open_when_done: bool,
}

pub enum WorktreeOperationKind {
    Create {
        branch: String,
    },
    Remove {
        path: String,
        force: bool,
        branch: Option<String>,
        /// Separate advisory request, relevant only while the mutation is queued.
        check: Option<u64>,
        /// A late warning must never replace a more recent confirmation.
        confirm_epoch: u64,
    },
    Unlock {
        path: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionPickerTab {
    All,
    /// The sessions of one machine, `None` for this one.
    Host(Option<crate::session::remote::RemoteTarget>),
    /// The known remote hosts themselves, to open or manage.
    Hosts,
}

impl Default for SessionPickerTab {
    fn default() -> Self {
        Self::Host(None)
    }
}

impl SessionPickerTab {
    pub fn remote_target(&self) -> Option<&crate::session::remote::RemoteTarget> {
        match self {
            Self::Host(target) => target.as_ref(),
            Self::All | Self::Hosts => None,
        }
    }
    pub fn label(&self, state: &super::State) -> String {
        match self {
            Self::All => "All".into(),
            Self::Hosts => "Hosts".into(),
            Self::Host(None) => "Local".into(),
            Self::Host(Some(target)) => state.remote_target_label(target),
        }
    }
}

pub struct SessionPickerState {
    pub entries: Vec<DiscoveredSession>,
    pub input: TextInput,
    pub selected: usize,
    /// Entry index awaiting a second Ctrl+K to confirm its kill. The armed state is shown inline on
    /// the row itself (struck through in the error color with `again to kill`), so no separate
    /// confirm toast is needed.
    pub pending_kill: Option<usize>,
    /// Entry index awaiting a second Ctrl+E to confirm its restart (warning highlight, no strike).
    pub pending_restart: Option<usize>,
    /// The selected host scope, used for both browsing and search.
    pub tab: SessionPickerTab,
    /// A host explicitly opened in this picker, retained while browsing other tabs.
    pub opened_host: Option<crate::session::remote::RemoteTarget>,
    pub browse_selected: Option<(String, Option<crate::session::remote::RemoteTarget>)>,
    /// The row each tab was left on, by identity because a refresh reorders rows.
    pub tab_selected: Vec<(SessionPickerTab, SessionIdentity)>,
    /// The host row under the highlight, which is on [`Self::selected`] when there is none.
    pub host: Option<crate::session::remote::RemoteTarget>,
    /// The host awaiting a second `Ctrl+K` to be forgotten.
    pub pending_forget: Option<crate::session::remote::RemoteTarget>,
    /// The *Add host* / *Edit host* form, drawn in place of the list while it is open.
    pub host_form: Option<HostFormState>,
    /// Where the host whose tab is showing was opened from, so calling off its connection goes
    /// back to the search that led there.
    pub visit: Option<HostVisit>,
}

/// A host's tab opened by picking the host, and the view it was picked from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostVisit {
    pub target: crate::session::remote::RemoteTarget,
    pub from: SessionPickerTab,
    pub query: String,
    /// The launcher's scope before the visit, which opening the host moved to it.
    pub launcher_scope: Option<crate::session::remote::RemoteTarget>,
}

/// A session's name and host, which stay the same as its row moves.
pub type SessionIdentity = (String, Option<crate::session::remote::RemoteTarget>);

/// Where one row of the global Agents view points, and therefore what opening it has to do.
///
/// The session in front of the user is *here*: its panes are live, and landing on one is a focus
/// change. Another session is known through a local or remote semantic summary and must be opened
/// before its pane can be focused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentLocation {
    Here {
        pane: PaneId,
        /// The published row within the pane, for a program running several agents.
        row: Option<crate::session::protocol::RowKey>,
    },
    OtherSession {
        target: Option<crate::session::remote::RemoteTarget>,
        session: String,
        pane: PaneId,
        row: Option<crate::session::protocol::RowKey>,
    },
}

impl AgentLocation {
    /// The pane this row lands on, once whatever owns it is on screen.
    pub fn pane(&self) -> PaneId {
        match self {
            Self::Here { pane, .. } | Self::OtherSession { pane, .. } => *pane,
        }
    }

    pub fn row(&self) -> Option<&crate::session::protocol::RowKey> {
        match self {
            Self::Here { row, .. } | Self::OtherSession { row, .. } => row.as_ref(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentPickerFilter {
    #[default]
    Session,
    Project,
    Status,
}

impl AgentPickerFilter {
    pub fn next(self) -> Self {
        match self {
            Self::Session => Self::Project,
            Self::Project => Self::Status,
            Self::Status => Self::Session,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentSection {
    NeedsYou,
    Working,
    Idle,
}

impl AgentSection {
    pub fn title(self) -> &'static str {
        use crate::view::vocabulary::{AGENTS_IDLE, AGENTS_NEED_YOU, AGENTS_WORKING};
        match self {
            Self::NeedsYou => AGENTS_NEED_YOU,
            Self::Working => AGENTS_WORKING,
            Self::Idle => AGENTS_IDLE,
        }
    }
}

/// A stable identity as live reports change the order and counts of tabs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AgentPickerTab {
    #[default]
    All,
    Session {
        target: Option<crate::session::remote::RemoteTarget>,
        session: String,
    },
    Project(String),
    Status(AgentSection),
}

impl AgentPickerTab {
    pub fn label(&self, state: &super::State) -> String {
        match self {
            Self::All => "All".into(),
            Self::Project(name) => name.clone(),
            Self::Status(section) => section.title().into(),
            Self::Session { target, session } => {
                let host = target
                    .as_ref()
                    .map(|target| state.remote_target_label(target));
                crate::view::vocabulary::session_at(session, host.as_deref())
            }
        }
    }
}

/// The global Agents view: every agent this client knows about, wherever it is running.
pub struct AgentPickerState {
    pub tab: AgentPickerTab,
    pub input: TextInput,
    /// The highlighted row, held by location rather than by index. Rows are rebuilt from live pane
    /// state and from host-monitor polls that land on their own schedule, so an index would move
    /// the cursor onto a different agent between one frame and the next — which is how a jump ends
    /// up somewhere the user never selected.
    pub selected: Option<AgentLocation>,
    /// The row each tab was left on.
    pub tab_selected: Vec<(AgentPickerTab, AgentLocation)>,
}

/// The conversations between the session's agents: a list of them, or one read as a transcript.
pub struct AgentConversationsState {
    pub input: TextInput,
    /// The highlighted conversation, by id: rows are rebuilt whenever the server reports a change.
    pub selected: Option<String>,
    /// The conversation read as a transcript, by id; `None` shows the list.
    pub open: Option<String>,
    /// The highlighted message in the transcript.
    pub message: Option<TranscriptMessage>,
    /// Request id waiting for retained history before opening its conversation transcript.
    pub pending_request: Option<String>,
    /// The session server's retained request summaries, fetched independently of the capped
    /// broadcast summaries while this view is open. `None` until the first fetch answers.
    pub history: Option<Vec<crate::control::AgentRequestSummary>>,
    /// Whether a fetch of the retained request summaries is currently in flight.
    pub history_in_flight: bool,
    /// Whether a broadcast update landed since the last retained-history fetch started.
    pub history_stale: bool,
    /// What each request said, fetched from the session server while the view is open. Requests
    /// arrive without their text, which only a client allowed to read agent content may fetch.
    pub texts: HashMap<String, RequestText>,
    /// The `updated_at_unix_ms` of each request whose text fetch is currently in flight, kept
    /// separately from `texts` so a refresh keeps the loaded text on screen without sending
    /// duplicate requests.
    pub in_flight: HashMap<String, u64>,
    /// Long messages read in full; the rest show their first lines.
    pub expanded: HashSet<TranscriptMessage>,
}

impl AgentConversationsState {
    pub fn new(selected: Option<String>) -> Self {
        Self {
            input: TextInput::new(""),
            selected,
            open: None,
            message: None,
            pending_request: None,
            history: None,
            history_in_flight: false,
            history_stale: false,
            texts: HashMap::new(),
            in_flight: HashMap::new(),
            expanded: HashSet::new(),
        }
    }

    /// Whether request `id` already has a current text or an in-flight fetch covering `updated_at`.
    pub fn has_current_or_in_flight(&self, id: &str, updated_at: u64) -> bool {
        self.texts
            .get(id)
            .is_some_and(|text| text.is_current(updated_at))
            || self
                .in_flight
                .get(id)
                .is_some_and(|&requested_at| requested_at >= updated_at)
    }
}

/// One message in a transcript: a request as asked, or what came back for it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TranscriptMessage {
    pub request: String,
    /// The answer, or how the request ended, rather than the request itself.
    pub reply: bool,
}

/// A request's text as this client has it.
#[derive(Clone, Debug)]
pub enum RequestText {
    Loading,
    // Lazy rows share the loaded prompt and response across view rebuilds.
    Loaded(std::sync::Arc<crate::control::AgentRequestInfo>),
    /// The server would not give it, saying why.
    Unavailable(String),
}

impl RequestText {
    /// Whether this displayed text already covers a request last changed at `updated_at`. Later,
    /// because the text can be fresher than the list it was fetched for.
    pub fn is_current(&self, updated_at: u64) -> bool {
        match self {
            Self::Loading => false,
            Self::Loaded(info) => info.updated_at_unix_ms >= updated_at,
            // Asking again would only be refused again.
            Self::Unavailable(_) => true,
        }
    }
}

impl AgentPickerState {
    pub fn new(selected: Option<AgentLocation>) -> Self {
        Self {
            tab: AgentPickerTab::All,
            input: TextInput::new(""),
            selected,
            tab_selected: Vec::new(),
        }
    }

    /// Show `tab`, on the row it was left on if it has one.
    pub fn switch_tab(&mut self, tab: AgentPickerTab) {
        let previous = std::mem::replace(&mut self.tab, tab);
        self.tab_selected.retain(|(tab, _)| *tab != previous);
        if let Some(location) = self.selected.take() {
            self.tab_selected.push((previous, location));
        }
        self.selected = self
            .tab_selected
            .iter()
            .find(|(tab, _)| *tab == self.tab)
            .map(|(_, location)| location.clone());
    }
}

/// Whether the host editor is creating a durable host entry or correcting one that already exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostFormMode {
    Add,
    /// Editing the host that currently has this exact identity. Submitting rewrites it in place.
    Edit(crate::session::remote::RemoteTarget),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostFormField {
    Host,
    User,
    Port,
}

impl HostFormField {
    pub const ORDER: [Self; 3] = [Self::Host, Self::User, Self::Port];

    pub fn label(self) -> &'static str {
        match self {
            Self::Host => "Host",
            Self::User => "Username",
            Self::Port => "Port",
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Host => "host / alias / ssh://…",
            Self::User => "leave empty to let SSH decide",
            Self::Port => "22",
        }
    }
}

/// The *Add host* / *Edit host* form: host, login, port, always all three.
///
/// The host line is allowed to answer more than its own question. `adam@workbox` is how people
/// write an SSH endpoint, and typing it fills the login in and takes that line out of the user's
/// hands rather than leaving two places that disagree about who logs in. Clearing the `user@`
/// hands the line back with whatever they had typed there still in it — the field they own and the
/// value derived from the host are kept apart precisely so switching between them loses nothing.
///
/// No password lives here. SSH asks for one when it needs one, through the askpass modal, and rozi
/// never stores it.
pub struct HostFormState {
    pub mode: HostFormMode,
    pub host: TextInput,
    /// The login the user typed on its own line. Shadowed, never overwritten, while the host line
    /// carries one of its own.
    pub user: TextInput,
    pub port: TextInput,
    pub focus: HostFormField,
    pub error: Option<String>,
}

impl HostFormState {
    pub fn add(initial: impl AsRef<str>) -> Self {
        Self {
            mode: HostFormMode::Add,
            host: TextInput::new(initial.as_ref()),
            user: TextInput::new(""),
            port: TextInput::new(""),
            focus: HostFormField::Host,
            error: None,
        }
    }

    pub fn edit(target: &crate::session::remote::RemoteTarget) -> Self {
        Self {
            mode: HostFormMode::Edit(target.clone()),
            host: TextInput::new(target.host()),
            user: TextInput::new(target.user().unwrap_or_default()),
            port: TextInput::new(
                target
                    .port()
                    .map(|port| port.to_string())
                    .unwrap_or_default(),
            ),
            focus: HostFormField::Host,
            error: None,
        }
    }

    pub fn title(&self) -> &'static str {
        match self.mode {
            HostFormMode::Add => "Add host",
            HostFormMode::Edit(_) => "Edit host",
        }
    }

    pub fn input(&self, field: HostFormField) -> &TextInput {
        match field {
            HostFormField::Host => &self.host,
            HostFormField::User => &self.user,
            HostFormField::Port => &self.port,
        }
    }

    pub fn input_mut(&mut self, field: HostFormField) -> &mut TextInput {
        match field {
            HostFormField::Host => &mut self.host,
            HostFormField::User => &mut self.user,
            HostFormField::Port => &mut self.port,
        }
    }

    /// The login the host line spells out, if it spells one out.
    ///
    /// Parses first so `ssh://adam@box:22` is understood as well as `adam@box`, and falls back to
    /// the text before `@` for a line still being typed — `adam@` is not a valid target yet, but it
    /// has already said who logs in.
    pub fn host_login(&self) -> Option<&str> {
        let text = self.host.text().trim();
        if crate::session::remote::parse_remote_target(text).is_ok() {
            let (login, _) = text.rsplit_once('@')?;
            let login = login.rsplit_once("//").map_or(login, |(_, rest)| rest);
            return (!login.is_empty()).then_some(login);
        }
        text.split_once('@')
            .map(|(login, _)| login)
            .filter(|login| !login.is_empty())
    }

    /// Whether the *Username* line is the host line's to fill. Read-only while it is, so the two
    /// can never disagree about who logs in.
    pub fn user_is_locked(&self) -> bool {
        self.host_login().is_some()
    }

    /// The lines the cursor can reach, in the order they are drawn. A *Username* the host line
    /// already answered is skipped: there is nothing to type into it.
    pub fn reachable_fields(&self) -> Vec<HostFormField> {
        HostFormField::ORDER
            .into_iter()
            .filter(|field| !(*field == HostFormField::User && self.user_is_locked()))
            .collect()
    }

    /// Move the cursor one line on, wrapping.
    ///
    /// The form moves its own cursor rather than leaving it to `Tab` traversal: the framework's
    /// traversal order is its own, and on this dialog it ran host → port → username, which is not
    /// the order the three lines are read in.
    pub fn cycle_focus(&mut self, forward: bool) {
        let fields = self.reachable_fields();
        let Some(index) = fields.iter().position(|field| *field == self.focus) else {
            self.focus = HostFormField::Host;
            return;
        };
        let len = fields.len();
        let step = if forward { 1 } else { len - 1 };
        self.focus = fields[(index + step) % len];
    }

    /// What the *Username* line shows: the host line's login while that governs, else the user's own.
    pub fn shown_user(&self) -> &str {
        self.host_login().unwrap_or_else(|| self.user.text())
    }

    /// Build the target the form describes, or say what is wrong with it.
    ///
    /// The host line wins wherever it is specific, since that is the line the user just spelled the
    /// endpoint into; the other two fill in what it left open.
    pub fn target(&self) -> Result<crate::session::remote::RemoteTarget, String> {
        let parsed = crate::session::remote::parse_remote_target(self.host.text())?;
        let port = match self.port.text().trim() {
            "" => parsed.port(),
            raw => Some(
                raw.parse::<u16>()
                    .ok()
                    .filter(|port| *port != 0)
                    .ok_or_else(|| format!("invalid port `{raw}`"))?,
            ),
        };
        let user = parsed
            .user()
            .or_else(|| Some(self.user.text().trim()).filter(|user| !user.is_empty()));
        crate::session::remote::RemoteTarget::from_parts(parsed.host(), user, port)
    }
}

/// The open *Collaborators* dialog: the roster of everyone else on the session. The
/// session-wide controls it sits beside (request control, input lock, takeover) are ordinary
/// command-palette entries, not part of this dialog.
pub struct CollaborationState {
    pub selected: usize,
    /// The client awaiting a second key press to confirm its removal, held by id rather than by
    /// roster position: the roster is server-pushed and can reorder under an armed row, and a
    /// confirmation that lands on whoever slid into that slot is the one mistake this arming exists
    /// to prevent. Cleared by moving the highlight or closing the dialog.
    pub pending_kick: Option<crate::layout::shared::ClientId>,
    /// The live filter text. Mirrored out of the palette so the dialog can rank the roster the same
    /// way the widget does and refuse to act on a client the filter has hidden — a `ctrl+k` that
    /// removed somebody scrolled off by a query would be indefensible.
    pub query: String,
}

impl CollaborationState {
    pub fn new() -> Self {
        Self {
            selected: 0,
            pending_kick: None,
            query: String::new(),
        }
    }
}

impl Default for CollaborationState {
    fn default() -> Self {
        Self::new()
    }
}

/// Which sharing-picker request is awaiting its [`crate::control::ShareState`] reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharingRequestKind {
    List,
    GrantFromQuery,
    CycleRole,
    Revoke,
}

/// The open *Sharing* dialog: OS accounts granted access to this session and their roles.
pub struct SharingState {
    pub query: String,
    /// Bumped whenever [`Self::query`] is cleared programmatically so `SearchPalette` resets its
    /// internal input state to match.
    pub query_epoch: u64,
    pub grants: Vec<crate::control::ShareGrantInfo>,
    pub loading: bool,
    pub selected_uid: Option<u32>,
    /// Account awaiting a second `Ctrl+K` press to revoke its grant, keyed by uid so a live
    /// refresh cannot shift the arming onto a different account.
    pub pending_revoke: Option<u32>,
}

impl SharingState {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            query_epoch: 0,
            grants: Vec::new(),
            loading: true,
            selected_uid: None,
            pending_revoke: None,
        }
    }
}

impl Default for SharingState {
    fn default() -> Self {
        Self::new()
    }
}

/// What the user can do about attaching to a session another client is actively driving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowChoice {
    /// Stay attached as a follower: same panes and layout, view synchronized to the controller.
    Follow,
    /// Request the layout-control lease. This asks the controller under cooperative policy and
    /// takes the lease immediately when session takeover is enabled.
    AskForControl,
    /// Leave the session alone and go back where we came from.
    Cancel,
}

impl FollowChoice {
    pub const ALL: [Self; 3] = [Self::Follow, Self::AskForControl, Self::Cancel];

    pub fn label(self, allow_takeover: bool) -> &'static str {
        match self {
            Self::Follow => "Follow",
            Self::AskForControl if allow_takeover => "Take control",
            Self::AskForControl => "Ask for control",
            Self::Cancel => "Cancel",
        }
    }

    pub fn description(self, allow_takeover: bool) -> &'static str {
        match self {
            Self::Follow => "no layout control",
            Self::AskForControl if allow_takeover => "control moves to you",
            Self::AskForControl => "send a request",
            Self::Cancel => "go back",
        }
    }
}

/// Raised when an attach lands on a session another client is actively controlling. Following is a
/// deliberate choice, never something that happens silently to a client for being second.
pub struct FollowPromptState {
    pub session: String,
    /// How the controlling client identifies itself in the roster.
    pub controller_label: String,
    pub allow_takeover: bool,
    pub selected: usize,
}

/// One prompt OpenSSH raised on a connection this client owns, waiting on the user.
pub struct AskpassPrompt {
    /// Identifies the waiting helper process. The answer is routed by id, so a reply can never
    /// reach the ssh that asked a different question.
    pub id: u64,
    /// The ssh invocation asking. All three of one connection's retries share it; the next
    /// connection carries a different one.
    pub session: String,
    /// Reconnect attachment that owns this prompt. Used to dismiss a prompt already on screen when
    /// that attempt is cancelled or reaches its deadline.
    pub attach_epoch: Option<u64>,
    /// The connection the user asked for that raised this prompt, by its epoch.
    pub connect_epoch: Option<u64>,
    pub kind: crate::session::remote::AskpassKind,
    /// Verbatim prompt text from ssh, multi-line for host-key verification.
    pub prompt: String,
    /// Why the previous answer to this same question was not accepted. `ssh` re-asks in silence,
    /// so without this the modal reappears looking like it was never submitted.
    pub error: Option<String>,
}

/// What became of the last ssh prompt, which is the only way to read the next one.
///
/// OpenSSH re-asks the *same question* three times after a wrong answer **and** after a refusal —
/// declining is not "no" to ssh, it is "that answer was wrong" — and it says nothing about which
/// it is. A probe runs several ssh invocations back to back, each with its own three. What
/// separates them is the connection asking: a repeat from the same connection means the answer was
/// rejected, and a prompt from a connection whose prompt was refused is the refusal being ignored.
///
/// Keying on the connection rather than on elapsed time is what keeps a fresh attempt at the same
/// host from inheriting the last one's verdict — the user retrying a host they just cancelled must
/// get a prompt, not a silent refusal.
#[derive(Default)]
pub struct AskpassHistory {
    /// Connections whose prompts are declined unasked, because one of them already was.
    refused: Vec<String>,
    /// The question each connection was last answered, so its repeat can be recognized.
    answered: Vec<(String, String)>,
}

impl AskpassHistory {
    /// Several hosts can connect at once, and each raises at most a handful of prompts.
    const KEPT: usize = 16;

    /// Whether this connection has already been refused, so the prompt should be declined unasked.
    pub fn refuses(&self, session: &str) -> bool {
        self.refused.iter().any(|refused| refused == session)
    }

    pub fn refused(&mut self, session: &str) {
        self.answered.retain(|(answered, _)| answered != session);
        if !self.refuses(session) {
            self.refused.push(session.to_string());
        }
        if self.refused.len() > Self::KEPT {
            self.refused.remove(0);
        }
    }

    pub fn answered(&mut self, session: &str, prompt: &str) {
        self.refused.retain(|refused| refused != session);
        self.answered.retain(|(answered, _)| answered != session);
        self.answered
            .push((session.to_string(), prompt.to_string()));
        if self.answered.len() > Self::KEPT {
            self.answered.remove(0);
        }
    }

    /// Whether `prompt` is one connection asking again for something already answered — that is,
    /// whether the answer was rejected.
    pub fn is_retry_of(&self, session: &str, prompt: &str) -> bool {
        self.answered
            .iter()
            .any(|(last_session, last_prompt)| last_session == session && last_prompt == prompt)
    }
}

/// The modal standing in for the terminal prompt `ssh` would otherwise write over the UI.
///
/// Two ssh processes can be in flight at once (a host probe alongside an attach), so a second
/// prompt queues behind the one on screen rather than replacing it — replacing would leave the
/// first ssh waiting on an answer nobody can give any more.
pub struct AskpassState {
    pub current: AskpassPrompt,
    pub input: TextInput,
    pub queued: std::collections::VecDeque<AskpassPrompt>,
}

impl AskpassState {
    pub fn new(current: AskpassPrompt) -> Self {
        Self {
            current,
            input: TextInput::new(""),
            queued: std::collections::VecDeque::new(),
        }
    }

    /// Move to the next queued prompt, if any, with a cleared field. Returns `false` when the
    /// queue is empty and the modal should close.
    pub fn advance(&mut self) -> bool {
        match self.queued.pop_front() {
            Some(next) => {
                self.current = next;
                self.input = TextInput::new("");
                true
            }
            None => false,
        }
    }

    /// Drop `id` wherever it sits. Returns `true` when it was the prompt on screen, so the caller
    /// knows to [`Self::advance`].
    pub fn discard(&mut self, id: u64) -> bool {
        if self.current.id == id {
            return true;
        }
        self.queued.retain(|prompt| prompt.id != id);
        false
    }
}

/// The dialog a nested one was raised from, so cancelling (or finishing) the child returns there
/// instead of dropping the user back on the terminal. A picker is rebuilt rather than un-hidden —
/// opening a child drops the picker's state — so its origin carries the query, highlighted row,
/// and scope the rebuild has to restore. See [`crate::ops::overlay_return`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayOrigin {
    Settings,
    TutorialSetup,
    ProfilePicker {
        query: String,
        selected: usize,
        apply_mode: bool,
    },
    SessionPicker {
        query: String,
        selected_session: Option<(String, Option<crate::session::remote::RemoteTarget>)>,
        tab: SessionPickerTab,
        opened_host: Option<Box<crate::session::remote::RemoteTarget>>,
        browse_selected: Option<Box<SessionIdentity>>,
        tab_selected: Vec<(SessionPickerTab, SessionIdentity)>,
        host: Option<Box<crate::session::remote::RemoteTarget>>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingDestructive {
    ClosePane(PaneId),
    KillWorkspace(usize),
    KillSession,
    RestartSession,
    UpgradeSession,
    NewTemporarySession,
}

pub struct PendingDestructiveConfirmation {
    pub action: PendingDestructive,
    pub armed_at: Instant,
    pub toast_id: OverlayId,
}

/// A named toast slot, for state whose *newest* value should supersede the previous one even
/// though the text differs. Everything else de-duplicates on its content instead and needs no
/// entry here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ToastChannel {
    InputState,
    LayoutControl,
    /// The active workspace layout, so cycling through the modes reports the newest one in place
    /// rather than leaving a column of superseded names.
    LayoutMode,
    PreferenceSave,
    /// Session attach/reconnect outcomes, so repeated lifecycle failures replace one another.
    SessionLifecycle,
    /// The newer release this client offers, so a newer one replaces it and starting the update
    /// puts it away.
    UpdateNotice,
    /// The part of the tour a user left unseen, put away once a tour opens.
    TourReminder,
    /// What an agent's extension adds, the first time that agent is on screen.
    AgentExtension,
}

impl SessionPickerState {
    pub fn new(entries: Vec<DiscoveredSession>) -> Self {
        Self {
            entries,
            input: TextInput::new(""),
            selected: 0,
            pending_kill: None,
            pending_restart: None,
            tab: SessionPickerTab::default(),
            opened_host: None,
            browse_selected: None,
            tab_selected: Vec::new(),
            host: None,
            pending_forget: None,
            host_form: None,
            visit: None,
        }
    }

    /// Explicitly open on `tab`, retaining its host tab and highlighting its first row.
    pub fn on_tab(mut self, tab: Option<crate::session::remote::RemoteTarget>) -> Self {
        self.opened_host = tab.clone();
        self.tab = SessionPickerTab::Host(tab);
        self.keep_selection_in_tab();
        self
    }

    /// Whether `entry` is listed under the active tab.
    pub fn in_tab(&self, entry: &DiscoveredSession) -> bool {
        match &self.tab {
            SessionPickerTab::All => true,
            SessionPickerTab::Host(target) => &entry.remote_target == target,
            SessionPickerTab::Hosts => false,
        }
    }

    /// The highlighted session's index and row, on a tab that lists it. Row actions go through
    /// here: `selected` keeps its last value while a host is highlighted.
    pub fn selected_entry(&self) -> Option<(usize, &DiscoveredSession)> {
        if self.host.is_some() {
            return None;
        }
        self.entries
            .get(self.selected)
            .filter(|entry| self.in_tab(entry))
            .map(|entry| (self.selected, entry))
    }

    /// Index of the active tab's first row.
    pub fn first_in_tab(&self) -> Option<usize> {
        self.entries.iter().position(|entry| self.in_tab(entry))
    }

    /// Show `tab`, on the row it was left on, or its first row if that is gone or it is new. Returns
    /// whether it was left on a row that is still there. A search in progress does not count: the tab
    /// is left on the row the search started from.
    pub fn switch_tab(&mut self, tab: SessionPickerTab) -> bool {
        let leaving = self.browse_selected.take().or_else(|| {
            self.selected_entry()
                .map(|(_, entry)| (entry.name.clone(), entry.remote_target.clone()))
        });
        self.host = None;
        self.visit = None;
        let previous = std::mem::replace(&mut self.tab, tab);
        self.tab_selected.retain(|(tab, _)| *tab != previous);
        if let Some(identity) = leaving {
            self.tab_selected.push((previous, identity));
        }
        let remembered = self
            .tab_selected
            .iter()
            .find(|(tab, _)| *tab == self.tab)
            .and_then(|(_, (name, target))| {
                self.entries.iter().position(|entry| {
                    &entry.name == name && &entry.remote_target == target && self.in_tab(entry)
                })
            });
        self.selected = remembered.or_else(|| self.first_in_tab()).unwrap_or(0);
        remembered.is_some()
    }

    /// Move the highlight onto the active tab when a rebuild or a tab change left it elsewhere.
    pub fn keep_selection_in_tab(&mut self) {
        if !self
            .entries
            .get(self.selected)
            .is_some_and(|entry| self.in_tab(entry))
        {
            self.selected = self.first_in_tab().unwrap_or(0);
        }
    }
}

#[cfg(test)]
mod host_form_tests {
    use super::*;
    use crate::session::remote::RemoteTarget;

    fn typed(host: &str, user: &str, port: &str) -> HostFormState {
        let mut form = HostFormState::add(host);
        form.user = TextInput::new(user);
        form.port = TextInput::new(port);
        form
    }

    /// The host line is allowed to answer the login question, and while it does the *Username* line
    /// is not the user's to contradict.
    #[test]
    fn a_login_in_the_host_line_fills_and_locks_the_username() {
        let form = typed("adam@10.0.0.5", "", "");
        assert_eq!(form.host_login(), Some("adam"));
        assert!(form.user_is_locked());
        assert_eq!(form.shown_user(), "adam");

        let bare = typed("workbox", "", "");
        assert!(!bare.user_is_locked());
        assert_eq!(bare.host_login(), None);
    }

    /// A line still being typed has already said who logs in, so it locks before it parses.
    #[test]
    fn a_half_typed_login_locks_too() {
        let form = typed("adam@", "", "");
        assert_eq!(form.host_login(), Some("adam"));
        assert!(form.user_is_locked());
    }

    /// The `ssh://` spelling is the same statement, and reads the same way.
    #[test]
    fn an_ssh_url_login_is_recognized_as_one() {
        let form = typed("ssh://adam@workbox:2222", "", "");
        assert_eq!(form.host_login(), Some("adam"));
        assert_eq!(
            form.target().expect("a valid endpoint"),
            RemoteTarget::Url {
                user: Some("adam".into()),
                host: "workbox".into(),
                port: Some(2222),
            }
        );
    }

    /// Shadowed, never overwritten: clearing the `user@` hands the line back with what was in it.
    #[test]
    fn the_users_own_login_survives_being_shadowed() {
        let mut form = typed("adam@workbox", "bob", "");
        assert_eq!(form.shown_user(), "adam", "the host line governs");
        assert_eq!(
            form.target().expect("valid").user(),
            Some("adam"),
            "and it is what gets saved"
        );

        form.host = TextInput::new("workbox");
        assert!(!form.user_is_locked());
        assert_eq!(form.shown_user(), "bob", "the line comes back as it was");
        assert_eq!(form.target().expect("valid").user(), Some("bob"));
    }

    /// The host line wins where it is specific; the other lines fill in what it left open.
    #[test]
    fn the_host_line_wins_and_the_others_fill_the_gaps() {
        assert_eq!(
            typed("workbox", "adam", "2222").target().expect("valid"),
            RemoteTarget::Url {
                user: Some("adam".into()),
                host: "workbox".into(),
                port: Some(2222),
            }
        );
        assert_eq!(
            typed("adam@workbox:22", "", "").target().expect("valid"),
            RemoteTarget::Url {
                user: Some("adam".into()),
                host: "workbox".into(),
                port: Some(22),
            }
        );
        assert_eq!(
            typed("workbox", "", "").target().expect("valid"),
            RemoteTarget::Alias("workbox".into()),
            "nothing overridden stays an ssh_config alias"
        );
        assert!(typed("workbox", "", "nope").target().is_err());
    }

    /// Tab moves down the lines as they are drawn, wrapping, and Shift+Tab back up.
    #[test]
    fn the_cursor_cycles_the_lines_in_the_order_they_are_read() {
        let mut form = typed("workbox", "", "");
        assert_eq!(form.focus, HostFormField::Host);
        for expected in [
            HostFormField::User,
            HostFormField::Port,
            HostFormField::Host,
        ] {
            form.cycle_focus(true);
            assert_eq!(form.focus, expected);
        }
        form.cycle_focus(false);
        assert_eq!(form.focus, HostFormField::Port, "and back the other way");
    }

    /// A *Username* the host line answered is skipped: there is nothing to type into it.
    #[test]
    fn the_cursor_skips_a_username_the_host_line_owns() {
        let mut form = typed("adam@workbox", "", "");
        assert_eq!(
            form.reachable_fields(),
            vec![HostFormField::Host, HostFormField::Port]
        );
        form.cycle_focus(true);
        assert_eq!(form.focus, HostFormField::Port);
        form.cycle_focus(true);
        assert_eq!(form.focus, HostFormField::Host);
    }

    /// Editing shows what is stored, split back across the three lines.
    #[test]
    fn editing_fills_every_line_from_the_stored_target() {
        let target = RemoteTarget::Url {
            user: Some("adam".into()),
            host: "workbox".into(),
            port: Some(2222),
        };
        let form = HostFormState::edit(&target);
        assert_eq!(form.host.text(), "workbox");
        assert_eq!(form.user.text(), "adam");
        assert_eq!(form.port.text(), "2222");
        assert!(
            !form.user_is_locked(),
            "the host line holds only the host, so the login line is the user's"
        );
        assert_eq!(form.target().expect("valid"), target);
    }
}

impl ProfilePickerState {
    pub fn new(entries: Vec<ProfileEntry>) -> Self {
        Self {
            entries,
            input: TextInput::new(""),
            selected: 0,
            pending_delete: None,
            pending_open: None,
            running: HashMap::new(),
            pending_apply: None,
            apply_mode: false,
        }
    }
}

impl SaveProfileState {
    pub fn new(initial: &str) -> Self {
        Self {
            input: TextInput::new(initial),
            pending_overwrite: false,
        }
    }
}

pub(crate) struct TransferPicker {
    pub source: crate::control::LinkedPaneRef,
    pub sessions: Option<Vec<(String, usize)>>,
    pub query: String,
    pub destination: Option<String>,
    pub follow: bool,
    pub creating: bool,
}

/// The open layout-mode picker. The list is the fixed [`crate::layout::model::LayoutKind::all`] set, so this
/// only tracks the highlighted row — the row set is derived at render time. `selected` lets the
/// `set default` key act on whichever mode is highlighted; `original` is the active workspace's
/// layout when the picker opened, restored if the user leaves without committing (live preview).
pub struct LayoutPickerState {
    pub selected: Option<usize>,
    pub original: crate::layout::model::LayoutKind,
    /// Tiles placed for the first time by a Spatial preview. Discard these on cancel so
    /// the first real switch still spreads out the user's then-current arrangement.
    pub preview_places: HashSet<PaneId>,
}

impl LayoutPickerState {
    pub fn new(selected: usize, original: crate::layout::model::LayoutKind) -> Self {
        Self {
            selected: Some(selected),
            original,
            preview_places: HashSet::new(),
        }
    }
}

/// An open prompt raised by a [`PickAction`], holding the picker underneath it.
pub struct PickPrompt {
    /// Index into [`PickState::actions`].
    pub action: usize,
    pub title: String,
    pub placeholder: String,
    pub masked: bool,
    pub input: TextInput,
}

/// A tab of the Extensions manager.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExtensionsTab {
    Installed,
    Available,
    #[default]
    All,
}

impl ExtensionsTab {
    /// The tab strip's order, shared by the strip, the keyboard cycle, and `ExtensionsTabSelected`.
    pub const ORDER: [Self; 3] = [Self::Installed, Self::Available, Self::All];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Installed => "Installed",
            Self::Available => "Available",
        }
    }

    pub fn index(self) -> usize {
        Self::ORDER
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default()
    }

    pub fn from_index(index: usize) -> Self {
        Self::ORDER.get(index).copied().unwrap_or_default()
    }

    /// The tab `steps` places along the strip, wrapping at both ends.
    pub fn stepped(self, steps: isize) -> Self {
        let count = Self::ORDER.len();
        Self::from_index((self.index() + count.wrapping_add_signed(steps)) % count)
    }
}

pub struct ExtensionsState {
    pub tab: ExtensionsTab,
    pub entries: Vec<crate::config::ExtensionInfo>,
    pub merged: BTreeMap<String, crate::config::ExtensionSettings>,
    /// Selected row of the Installed tab, as an index into `entries`.
    pub selected: usize,
    /// Selected available row, as an index into `catalog_entries`.
    pub catalog_selected: Option<usize>,
    /// Whether All prefers its available section when both sections have matches.
    pub(crate) all_prefers_catalog: bool,
    /// Filters the active tab. Kept here rather than in the widget, so it survives the report and
    /// prompts that replace the picker.
    pub query: TextInput,
    /// Installation path awaiting a second Ctrl+K. The path survives rescans that reorder rows
    /// and distinguishes duplicate manifest ids.
    pub pending_remove: Option<String>,
    pub detail: Option<ExtensionDetailState>,
    pub install_prompt: Option<ExtensionInstallPromptState>,
    pub catalog_entries: Vec<crate::extension_catalog::CatalogEntry>,
    pub catalog_error: Option<String>,
    pub catalog_epoch: u64,
    /// A fetch of the index is running. `catalog_entries` may meanwhile hold the cached index.
    pub catalog_loading: bool,
    pub catalog_detail: Option<CatalogExtensionDetailState>,
    /// The extension whose report opens once the index lists it, for a user who asked for it by
    /// name. Moving to anything else in the meantime drops it.
    pub(crate) report_requested: Option<&'static str>,
    pub(crate) installation_kinds: BTreeMap<String, crate::extension_installation::InstallKind>,
    /// Background update checks of Git installations, by extension id. An id without an entry
    /// has not been checked since the picker opened.
    pub update_checks: BTreeMap<String, ExtensionUpdateCheck>,
    pub update_check_epoch: u64,
    /// Ids from [`crate::state::State::extension_update`] that have not finished. Empty when no
    /// run is active. The picker copies this when it opens; the run itself outlives the picker.
    pub updating: BTreeSet<String>,
    pub(crate) trusted_paths: BTreeSet<String>,
    pub(crate) manifest_entries: BTreeSet<String>,
    pub(crate) removable_entries: BTreeSet<String>,
}

/// Where one Git installation's update check stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtensionUpdateCheck {
    Checking,
    Current,
    Available {
        revision: String,
        /// The version the remote manifest declares, when it declares a usable one.
        version: Option<String>,
    },
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtensionPickerRow {
    Installed(usize),
    Catalog(usize),
}

/// A snapshot of the discovery entry being reviewed. A refresh may reorder or drop catalog rows
/// while the report is open, so the report never refers back to them by position.
pub struct CatalogExtensionDetailState {
    pub entry: crate::extension_catalog::CatalogEntry,
    pub error: Option<String>,
}

pub struct ExtensionInstallPromptState {
    pub input: TextInput,
    pub error: Option<String>,
    pub error_scroll_offset: usize,
    pub error_scroll_max: Option<usize>,
}

/// One update of one or more Git installations.
///
/// It lives on [`crate::state::State`], not on the Extensions picker. The worker keeps writing
/// installations after the picker closes, and a reopened picker must not start a second run or
/// accept the previous run's completion. The run stays until its aggregate result arrives, so
/// the gap after the last per-row result cannot start another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionUpdateRun {
    /// Distinguishes this run's results from a later run's.
    pub id: u64,
    /// Installations this run has not finished.
    pub pending: BTreeSet<String>,
}

/// An extension installation in flight, from a discovery report or the install prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionInstall {
    /// The discovery repository being installed, or `None` for a source typed into the prompt.
    pub repository: Option<String>,
    /// What the dialog's progress row names: the entry's title, or the typed source.
    pub label: String,
    /// What follows the label, such as the commit being installed.
    pub detail: Option<String>,
}

pub struct ExtensionDetailState {
    pub path: String,
    pub(crate) sections: Vec<crate::config::ReportSection>,
}

pub struct PickState {
    pub id: u64,
    pub extension: Option<crate::control::ExtensionProvenance>,
    pub title: String,
    pub placeholder: String,
    /// Producer copy when the row list is empty and the filter is empty. Filter misses use
    /// Rozi's `"No matches"` instead. Omitted leaves the list's ordinary empty appearance.
    pub empty: Option<String>,
    /// Caller-chosen modal width in columns, clamped on the way in.
    pub width: u16,
    pub actions: Vec<PickAction>,
    pub prompt: Option<PickPrompt>,
    /// The `confirm` action awaiting its second press, with the row it was armed on. Held by row
    /// id rather than position: the caller can push a new list under an armed row, and a
    /// confirmation landing on whoever slid into that slot is the mistake arming exists to stop.
    /// Always about the active page; switching tabs disarms it.
    pub pending_action: Option<(usize, String)>,
    /// One page per declared tab, or a single untitled page when the caller declared none. Never
    /// empty, so an untabbed picker is just the one-page case rather than a separate mode.
    pub pages: Vec<PickPage>,
    /// Index into `pages`.
    pub active: usize,
    /// Opened by `prompt`: there is no picker under the prompt to return to, so submitting or
    /// cancelling it ends the stream.
    pub standalone: bool,
    /// The caller asked for the filter text, to send rows that match it.
    pub report_query: bool,
    pub preview: Option<PickPreviewState>,
    pub multi: bool,
    pub reply: PickReply,
}

#[derive(Default)]
pub struct PickPreviewState {
    pub target: Option<(usize, String)>,
    pub revision: u64,
    pub content: Option<crate::control::pick::PickPreview>,
    pub offset: usize,
}

/// Reply lines a picker may queue while the stream's writer waits on a slow reader. Actions and
/// tab switches report without closing, so a burst of them has to fit. Past this the newest
/// ordinary event is dropped. Highlights and the terminal line have their own slots, see [`PickReply`].
pub const PICK_REPLY_BACKLOG: usize = 64;

/// Most tabs one picker keeps. A strip past this is unusable anyway, and tabs are held on the UI
/// thread, so a malformed producer must not get to declare thousands.
pub const MAX_PICK_TABS: usize = 32;

/// The tab ids a picker actually keeps, in order: nonempty, first occurrence only, at most
/// [`MAX_PICK_TABS`]. Shared by the UI and the CLI bridge so both agree on where opening rows go.
pub fn usable_pick_tabs(tabs: &[PickTab]) -> Vec<&PickTab> {
    let mut seen = std::collections::HashSet::new();
    tabs.iter()
        .filter(|tab| !tab.id.is_empty() && seen.insert(tab.id.as_str()))
        .take(MAX_PICK_TABS)
        .collect()
}

/// Where a picker writes to its caller.
///
/// Events that keep the picker open go through a bounded queue and may be dropped when the caller
/// stops reading. The one terminal line - a selection, a cancellation, or a closing action - has
/// a slot of its own, so it is never lost to a full queue: once rozi closes a picker, the caller
/// hears why. The UI thread never blocks on either.
///
/// `Clone` only because it travels inside `Msg`; the one held by `PickState` is the one that
/// reports.
#[derive(Clone)]
pub struct PickReply {
    events: std::sync::mpsc::SyncSender<String>,
    overflow: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    terminal: std::sync::mpsc::SyncSender<String>,
}

/// The stream side of a [`PickReply`], yielding lines in the order they were sent.
pub struct PickReplyReceiver {
    events: std::sync::mpsc::Receiver<String>,
    overflow: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    terminal: std::sync::mpsc::Receiver<String>,
}

impl PickReply {
    pub fn channel() -> (Self, PickReplyReceiver) {
        let (events, events_rx) = std::sync::mpsc::sync_channel(PICK_REPLY_BACKLOG);
        let (terminal, terminal_rx) = std::sync::mpsc::sync_channel(1);
        let overflow = std::sync::Arc::default();
        (
            Self {
                events,
                terminal,
                overflow: std::sync::Arc::clone(&overflow),
            },
            PickReplyReceiver {
                events: events_rx,
                overflow,
                terminal: terminal_rx,
            },
        )
    }

    /// Report something that leaves the picker open. Dropped if the queue is full.
    pub fn event(&self, payload: &serde_json::Value) {
        let line = format!("{payload}\n");
        let mut pending = self.overflow.lock().unwrap();
        // Keep the latest highlight behind earlier events. A full queue guarantees a wakeup.
        let highlight = payload.get("highlighted").is_some();
        if !highlight
            && let Some(waiting) = pending.take()
            && let Err(std::sync::mpsc::TrySendError::Full(waiting)) = self.events.try_send(waiting)
        {
            *pending = Some(waiting);
            return;
        }
        let sent = self.events.try_send(line);
        if highlight {
            *pending = match sent {
                Err(std::sync::mpsc::TrySendError::Full(line)) => Some(line),
                _ => None,
            };
        }
    }

    /// Report how the picker ended. Consumes the reply: nothing can follow a terminal line.
    pub fn finish(self, payload: &serde_json::Value) {
        // Only ever sent once into an empty slot of one, so this cannot find it full.
        let _ = self.terminal.try_send(format!("{payload}\n"));
    }
}

impl PickReplyReceiver {
    /// The next line, blocking. Events drain first; the terminal line follows once the picker has
    /// dropped its [`PickReply`], which is after every event it sent. `None` once both are done.
    pub fn recv(&self) -> Option<String> {
        self.try_recv()
            .or_else(|| self.events.recv().ok())
            .or_else(|| self.terminal.recv().ok())
    }

    /// The next line already sent, without blocking, in the same order as [`Self::recv`].
    pub fn try_recv(&self) -> Option<String> {
        let mut pending = self.overflow.lock().unwrap();
        self.events
            .try_recv()
            .ok()
            .or_else(|| pending.take())
            .or_else(|| self.terminal.try_recv().ok())
    }
}

/// One tab of a picker: its own rows, filter, and highlight.
///
/// The filter is per page on purpose. Tabs are related views rather than one list sorted into
/// buckets, so text typed into Branches is still there after a look at Worktrees.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PickPage {
    /// The caller's tab id, echoed back on selections and actions. `None` only for the implicit
    /// page of a picker that declared no tabs.
    pub tab: Option<String>,
    pub label: String,
    pub rows: Vec<PickRow>,
    pub marked: Vec<String>,
    pub selected: usize,
    /// The live filter text, mirrored out of the palette so a rebuild can restore it.
    pub query: String,
    /// What the rebuilt palette is seeded with. Updated only when the page is about to be
    /// remounted (a prompt covering it, or a tab switch back to it), so it stays stable while
    /// typing - feeding the live mirror back as `initial_query` would change that prop on every
    /// keystroke and risk re-seeding the field mid-edit.
    pub restore_query: String,
    /// How many times this page's filter text has been reported to the caller. Each report
    /// carries the new count, and rows answering an earlier one are dropped.
    pub query_seq: u64,
    /// The `query_seq` of the search answer `rows` came with; unchanged by a snapshot that
    /// answers no search. Rows of different answers are different lists to the palette.
    pub rows_seq: u64,
}

impl PickState {
    pub fn page(&self) -> &PickPage {
        &self.pages[self.active]
    }

    pub fn page_mut(&mut self) -> &mut PickPage {
        &mut self.pages[self.active]
    }

    /// The list keeps its requested width. Leave room for a divider and readable text.
    pub fn preview_width(&self, columns: u16) -> Option<u16> {
        let room = columns.saturating_sub(self.width + 2);
        (self.preview.is_some() && self.prompt.is_none() && room >= 32).then_some(room.min(100))
    }

    /// Whether the caller declared tabs, which is what shows the strip. A single declared tab
    /// still gets one, so a producer that adds pages later does not change the picker's shape.
    pub fn tabbed(&self) -> bool {
        self.pages.first().is_some_and(|page| page.tab.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROMPT: &str = "dev@workbox's password: ";

    /// One Esc has to cover the whole connection: ssh re-raises the same question three times
    /// whatever the helper answers.
    #[test]
    fn a_refusal_covers_every_later_prompt_from_the_same_connection() {
        let mut history = AskpassHistory::default();
        history.refused("ssh-1");

        assert!(history.refuses("ssh-1"));
        assert!(
            !history.refuses("ssh-2"),
            "a fresh connection is asked, not refused"
        );
    }

    /// The bug this replaced a timer to fix: cancelling a host and immediately trying it again is
    /// a new connection, and it has to get a prompt rather than inherit the refusal.
    #[test]
    fn retrying_the_host_after_a_refusal_is_asked_again() {
        let mut history = AskpassHistory::default();
        history.refused("probe-1");
        assert!(!history.refuses("probe-2"));
        assert!(!history.is_retry_of("probe-2", PROMPT));
    }

    /// A repeat of a question already answered is ssh saying the answer was wrong — the only
    /// signal it gives, since the prompt text is identical either way.
    #[test]
    fn a_repeat_of_an_answered_prompt_reads_as_a_rejection() {
        let mut history = AskpassHistory::default();
        history.answered("ssh-1", PROMPT);

        assert!(history.is_retry_of("ssh-1", PROMPT));
        assert!(
            !history.is_retry_of("ssh-1", "dev@other's password: "),
            "a different question is a different question"
        );
        assert!(
            !history.is_retry_of("ssh-2", PROMPT),
            "and the same question from a new connection is a first ask"
        );
    }

    /// The two records are exclusive. Answering ends a refusal (the user changed their mind), and
    /// refusing drops the answered record, so a later dialog cannot open pre-accusing a password
    /// nobody typed.
    #[test]
    fn answering_and_refusing_each_clear_the_other() {
        let mut history = AskpassHistory::default();

        history.refused("ssh-1");
        history.answered("ssh-1", PROMPT);
        assert!(!history.refuses("ssh-1"));

        history.refused("ssh-1");
        assert!(!history.is_retry_of("ssh-1", PROMPT));
    }

    #[test]
    fn pick_prompt_spec_accepts_a_title_string_or_an_object() {
        let string: PickAction = serde_json::from_str(
            r#"{"id":"create","key":"ctrl-n","label":"new","prompt":"Command"}"#,
        )
        .expect("string prompt");
        assert_eq!(
            string.prompt,
            Some(crate::control::pick::PickPromptSpec::Title(
                "Command".into()
            ))
        );

        let object: PickAction = serde_json::from_str(
            r#"{"id":"edit","key":"ctrl-e","label":"edit","prompt":{"title":"Edit command","placeholder":"git status","value":"git status --short","from_query":true,"masked":true}}"#,
        )
        .expect("object prompt");
        let spec = object.prompt.expect("prompt");
        assert_eq!(spec.title(), "Edit command");
        assert_eq!(spec.placeholder(), "git status");
        assert_eq!(spec.value(), "git status --short");
        assert!(spec.from_query());
        assert!(spec.masked());
    }
}

#[cfg(test)]
mod worktree_cache_tests {
    use super::WorktreeListCache;

    fn tree(path: &str) -> crate::git::worktrees::WorktreeInfo {
        crate::git::worktrees::WorktreeInfo {
            path: path.into(),
            branch: None,
            detached: true,
            bare: false,
            prunable: false,
            linked: true,
            lock: None,
        }
    }

    #[test]
    fn the_cache_keeps_recent_repositories_per_host() {
        let mut cache = WorktreeListCache::default();
        let host = crate::session::remote::RemoteTarget::Alias("box".into());
        cache.put(None, "/repo".into(), vec![tree("/repo")]);
        cache.put(Some(host.clone()), "/repo".into(), vec![tree("/remote")]);
        assert_eq!(cache.get(None, "/repo").unwrap()[0].path, "/repo");
        assert_eq!(cache.get(Some(&host), "/repo").unwrap()[0].path, "/remote");

        cache.put(None, "/repo".into(), vec![tree("/repo"), tree("/wt")]);
        assert_eq!(cache.get(None, "/repo").unwrap().len(), 2);
        for index in 0..WorktreeListCache::CAPACITY {
            cache.put(None, format!("/other{index}"), Vec::new());
        }
        assert!(
            cache.get(None, "/repo").is_none(),
            "the oldest repository is dropped"
        );
        cache.forget(None, "/other0");
        assert!(cache.get(None, "/other0").is_none());
    }

    #[test]
    fn a_sibling_checkout_finds_its_repositorys_list() {
        let mut cache = WorktreeListCache::default();
        let host = crate::session::remote::RemoteTarget::Alias("box".into());
        cache.put(
            None,
            "/repo".into(),
            vec![tree("/repo"), tree("/repo-wt/feat")],
        );
        assert_eq!(
            cache.get(None, "/repo-wt/feat"),
            None,
            "not filed under the checkout"
        );
        assert_eq!(
            cache.get_repository(None, "/repo-wt/feat").map(<[_]>::len),
            Some(2)
        );
        assert_eq!(
            cache.get_repository(Some(&host), "/repo-wt/feat"),
            None,
            "another host"
        );
        assert_eq!(cache.get_repository(None, "/elsewhere"), None);
    }
    #[test]
    fn repository_names_extend_to_the_shortest_unique_suffix() {
        let mut cache = WorktreeListCache::default();
        let roots = [
            "/home/alice/projects/rozi",
            "/work/projects/rozi",
            "/home/bob/projects/rozi",
            "/projects/rozi",
        ];
        for root in roots {
            let mut primary = tree(root);
            primary.linked = false;
            cache.put(None, root.into(), vec![primary]);
        }
        for (root, expected) in roots.into_iter().zip([
            "alice/projects/rozi",
            "work/projects/rozi",
            "bob/projects/rozi",
            "/projects/rozi",
        ]) {
            let entries = cache.get(None, root).unwrap();
            assert_eq!(cache.repository_label(None, root, entries), expected);
        }
    }

    #[test]
    fn repository_names_use_primary_checkouts_and_qualify_collisions_per_host() {
        let mut cache = WorktreeListCache::default();
        let mut primary = tree("/work/rozi");
        primary.linked = false;
        let entries = vec![primary, tree("/work/rozi-worktrees/feature")];
        assert_eq!(
            cache.repository_label(None, "/work/rozi-worktrees/feature", &entries),
            "rozi"
        );
        let mut other = tree("/personal/rozi");
        other.linked = false;
        cache.put(None, other.path.clone(), vec![other]);
        assert_eq!(
            cache.repository_label(None, "/work/rozi-worktrees/feature", &entries),
            "work/rozi"
        );
        let host = crate::session::remote::RemoteTarget::Alias("box".into());
        assert_eq!(
            cache.repository_label(Some(&host), "/work/rozi-worktrees/feature", &entries),
            "rozi"
        );
    }
}

/// Snapshot the host or workspace when opening. A session switch while the
/// picker is up must not redirect a deletion to the new session.
pub(crate) enum SavedSource {
    Bookmarks(super::WorkspaceId),
    Devices(Option<crate::session::remote::RemoteTarget>),
}

pub(crate) struct SavedPicker {
    pub source: SavedSource,
    pub rows: Vec<SavedRow>,
    pub query: String,
    pub selected: Option<String>,
    pub armed: Option<String>,
    pub loading: Option<u64>,
}

#[derive(Clone)]
pub struct SavedRow {
    pub id: String,
    pub label: String,
    pub detail: String,
}
