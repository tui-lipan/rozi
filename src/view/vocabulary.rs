//! Rozi's own words for state, and the one place each is written.
//!
//! The sidebar tabs and the pickers describe the same few things — a session's standing with this
//! client, a host's reachability, a checkout and its pull request — so each is spelled, marked, and
//! ordered here once. A user who reads `Restorable` in one view and `restorable` in another, or a
//! hollow ring that means one thing in a picker and another in the sidebar, has to work out that
//! two spellings name one state.
//!
//! Every surface follows the same copy rules:
//!
//! - **A status is capitalized.** A word from a closed Rozi set that says what something *is* —
//!   `Running`, `Stale lock`, `Passed`, `Connected` — starts with a capital wherever it stands,
//!   sidebar or picker. Only its first letter: `Last seen`.
//! - **An action is a lowercase verb.** What a click or a key would *do* — a hover replacement, a
//!   footer hint, an `again to …` cue — reads `attach`, `switch`, `connect`. Case alone separates a
//!   state from an offer, so `Dirty · again to force` reads as one of each.
//! - **A fact is a lowercase phrase.** Counts and provenance continue a row rather than label it:
//!   `2 panes`, `from web`, `shared with 1 other`, `Codex blocked`. Counts come from [`count`].
//! - **Identity is verbatim.** Session, branch, host, agent, and program names, paths, custom agent
//!   statuses, and text an extension supplies keep their own spelling.
//! - **Fields join with ` · `, status first.** [`fields`] drops the empty ones. Notation inside one
//!   field keeps its own punctuation: `session@host`, `repo (branch)`, `+3 -1`.
//! - **Work in progress ends with `…`.** `Creating…` and `Connecting…` will finish; `Running` is a
//!   settled state and does not.
//!
//! The markers are closed sets as well, and within the session and host family a marker means one
//! thing everywhere: a filled dot is something of this client's connected and on screen, a half dot
//! is connected but in the background, a hollow ring is nothing of this client's connected, and a
//! dotted ring is nothing running yet to connect to.
//!
//! A surface with little room may hide part of a state — its word, say, keeping only the marker —
//! but never changes which state it is. A view takes the exact [`SessionPresence`] and decides how
//! much of it to draw; it does not map one presence onto another.

use tui_lipan::ListItemGutter;
use tui_lipan::prelude::*;

use crate::git::pull_requests::{WorkStatus, WorktreeStatuses};
use crate::git::worktrees::WorktreeInfo;
use crate::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};
use crate::session::remote::RemoteTarget;
use crate::state::{ConnectionState, HostStatus, State};
use crate::view::fg_only;

/// Separates the fields of a description.
pub(crate) const KILLING: &str = "Killing…";
pub(crate) const SEPARATOR: &str = " · ";

pub(crate) fn extension_trust_marker(nerd_icons: bool) -> &'static str {
    if nerd_icons {
        "󰳈" // nf-md-shield_check_outline U+F0CC8
    } else {
        "✓"
    }
}

/// Marks an agent run a client keeps behind the one it shows: published for its pane, not on
/// screen there. Layered squares - the run sits under what the pane shows - and no ring, which the
/// session family and the idle agent glyph already use.
pub(crate) const BACKGROUND_RUN: &str = "⧉";

/// Marks requests between agents: one this agent asked and waits on, and one it was asked and owes
/// an answer to. Followed by a count wherever they stand.
pub(crate) const ASKING: &str = "→";
pub(crate) const ANSWERING: &str = "←";

/// After the name of an agent a conversation names that no longer runs in this session.
pub(crate) const AGENT_CLOSED: &str = "closed";

/// A request between agents: queued until it is typed into its agent, then waiting on its answer.
pub(crate) const REQUEST_QUEUED: &str = "Queued";
pub(crate) const REQUEST_CONFIRMING: &str = "Confirming delivery";
pub(crate) const REQUEST_ACTIVE: &str = "Asked";
pub(crate) const REQUEST_LATER: &str = "Answering later";
pub(crate) const REQUEST_ANSWERED: &str = "Answered";
pub(crate) const REQUEST_DELIVERED: &str = "Delivered";
pub(crate) const REQUEST_FAILED: &str = "Failed";
pub(crate) const REQUEST_CANCELLED: &str = "Cancelled";
/// A later exchange of a conversation, as its row says.
pub(crate) const REQUEST_FOLLOW_UP: &str = "follow-up";
/// A request sent with `--no-reply`, which needs no answer.
pub(crate) const REQUEST_MESSAGE: &str = "no reply needed";
/// An answer the agent did not give with `agents reply`, read from its last message or its
/// screen when its turn ended.
pub(crate) const REQUEST_LAST_MESSAGE: &str = "last message";
pub(crate) const REQUEST_FROM_TERMINAL: &str = "from terminal";

/// The one you are in: the session on screen in Sessions, the agent on screen in Agents.
pub(crate) const CURRENT: &str = "Current";

/// The Agents picker's sections, in the order they list: agents waiting on you, failed, or with a
/// finished run nobody has looked at, then the ones still going, then the quiet ones.
pub(crate) const AGENTS_NEED_YOU: &str = "Needs you";
pub(crate) const AGENTS_WORKING: &str = "Working";
pub(crate) const AGENTS_IDLE: &str = "Idle";

/// What happens to a session when this client is restarted on another build. Each says what the
/// session will be afterwards, so it reads as a status, capitalized. A blocked session's reason is
/// its own, and is drawn apart from the word.
pub(crate) fn relaunch_transition(transition: &crate::relaunch::plan::Transition) -> &'static str {
    use crate::relaunch::plan::Transition;
    match transition {
        Transition::Carry { .. } => "Keeps running",
        Transition::Reconnect => "Reconnects",
        Transition::Upgrade => "Upgraded",
        Transition::Blocked { .. } => "Blocked",
    }
}

/// What an upgrade costs, after the sessions it upgrades.
pub(crate) const RELAUNCH_PROGRAMS_END: &str = "programs end";

/// Marks a process this client runs itself, which a restart ends: the quiet marker, since it is
/// nothing of the session family.
pub(crate) const CLIENT_PROCESS_MARKER: &str = MARKER_QUIET;

/// A process that lives in the client itself, which a restart ends.
pub(crate) const RELAUNCH_ENDS: &str = "Ends";

/// The name shown for a temporary session in place of its generated one. Lowercase because it sits
/// in the name column, where it stands for a name rather than a state.
pub(crate) const EPHEMERAL: &str = "ephemeral";

/// Joins description fields with [`SEPARATOR`], skipping empty ones.
pub(crate) fn fields<I, S>(parts: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut joined = String::new();
    for part in parts {
        let part = part.as_ref();
        if part.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push_str(SEPARATOR);
        }
        joined.push_str(part);
    }
    joined
}

/// `1 pane`, `2 panes`: a count with its noun, plural by `s`.
pub(crate) fn count(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// A workspace as text: its number, then its name when it has one (`2:api`).
pub(crate) fn workspace_slot(index: usize, name: Option<&str>) -> String {
    match name.filter(|name| !name.is_empty()) {
        Some(name) => format!("{}:{name}", index + 1),
        None => (index + 1).to_string(),
    }
}

/// A session's display name: [`EPHEMERAL`] for a temporary session, its own name otherwise.
pub(crate) fn session_name(name: &str) -> &str {
    if crate::session::naming::is_ephemeral_session_name(name) {
        EPHEMERAL
    } else {
        name
    }
}

/// `session@host` for a session on another machine, the bare session here. The same notation the
/// session picker, its search aliases, and `rozi sessions attach` use.
pub(crate) fn session_at(session: &str, host: Option<&str>) -> String {
    let session = session_name(session);
    match host {
        Some(host) => format!("{session}@{host}"),
        None => session.to_string(),
    }
}

/// On screen, or reached.
pub(crate) const MARKER_LIVE: &str = "●";
/// Connected, but not the attachment on screen. Distinct from the hollow ring of a session this
/// client holds no connection to, which would read as "this session is offline too".
const MARKER_PARKED: &str = "◐";
/// Nothing of this client's connected: a live session it does not hold, or a host it has not
/// reached.
const MARKER_ABSENT: &str = "○";
/// Nothing running yet: a saved session to restore.
const MARKER_DORMANT: &str = "◌";
/// Held, and the connection was lost.
const MARKER_LOST: &str = "×";
/// Held, and reconnecting, where a spinner cannot be drawn: a text badge.
const MARKER_RECONNECTING: &str = "↻";
/// Known, with nothing more to say: a remembered, busy, or unreadable session.
const MARKER_QUIET: &str = "·";
/// A host the last attempt could not reach, or a held session its host no longer has. Distinct from the plain ring a merely *disconnected*
/// host wears: those are two different pieces of news, and the error colour that used to be the
/// only thing separating them is lost the moment the row is highlighted.
pub(crate) const MARKER_FAILED: &str = "!";

/// How a session stands with this client, strongest first.
///
/// Every surface that lists sessions — the Sessions tab and picker, the sessions using a checkout,
/// a profile's session, a Projects row — takes its marker, its word, and the verb for opening it
/// from here, so one session reads the same in all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SessionPresence {
    /// The session on screen.
    Current,
    /// Held by this client in the background.
    Background,
    /// Held, and reconnecting.
    Reconnecting,
    /// Held, and the connection was lost.
    Offline,
    /// Held, and the host no longer has the session.
    Lost,
    /// A live server this client holds no connection to.
    Running,
    /// Saved, with no server running.
    Restorable,
    /// Saved in a snapshot this build cannot restore, with no server running.
    Unreadable,
    /// Remembered on a host nothing has reached this time.
    LastSeen,
    /// An endpoint that did not answer this poll.
    Busy,
    /// An endpoint that answered with something this client cannot read.
    Unavailable,
}

impl SessionPresence {
    /// From whether the session is on screen and the connection this client holds to it, if any.
    /// A session this client does not hold reads as [`Self::Running`]; [`Self::discovered`] refines
    /// that when discovery knows more.
    pub(crate) fn held(is_current: bool, connection: Option<ConnectionState>) -> Self {
        match connection {
            _ if is_current => Self::Current,
            Some(ConnectionState::Connected) => Self::Background,
            Some(ConnectionState::Connecting | ConnectionState::Reconnecting) => Self::Reconnecting,
            Some(_) => Self::Offline,
            None => Self::Running,
        }
    }

    /// What discovery says of a session this client does not hold. A held session keeps its
    /// standing: this client's own connection is fresher news than a poll.
    pub(crate) fn discovered(self, status: &DiscoveredSessionStatus) -> Self {
        if self.is_held() {
            return self;
        }
        match status {
            DiscoveredSessionStatus::Running { .. } => Self::Running,
            DiscoveredSessionStatus::Restorable => Self::Restorable,
            DiscoveredSessionStatus::Unreadable => Self::Unreadable,
            DiscoveredSessionStatus::LastSeen { .. } => Self::LastSeen,
            DiscoveredSessionStatus::Busy => Self::Busy,
            DiscoveredSessionStatus::Unknown => Self::Unavailable,
        }
    }

    /// Where the Sessions picker lists this standing. The groups are coarse on purpose: a session
    /// reconnecting and then lost stays where it is instead of moving under the user's eye.
    pub(crate) fn picker_group(self) -> u8 {
        match self {
            Self::Current => 0,
            Self::Background | Self::Reconnecting | Self::Offline | Self::Lost => 1,
            Self::Running => 2,
            Self::Restorable => 3,
            Self::Unreadable | Self::LastSeen | Self::Busy | Self::Unavailable => 4,
        }
    }

    /// Whether this client holds a connection to the session, on screen or not.
    pub(crate) fn is_held(self) -> bool {
        matches!(
            self,
            Self::Current | Self::Background | Self::Reconnecting | Self::Offline | Self::Lost
        )
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Current => CURRENT,
            Self::Background => "Background",
            Self::Reconnecting => "Reconnecting",
            Self::Offline => "Offline",
            Self::Lost => "Session lost",
            Self::Running => "Running",
            Self::Restorable => "Restorable",
            Self::Unreadable => "Unreadable",
            Self::LastSeen => "Last seen",
            Self::Busy => "Busy",
            Self::Unavailable => "Unavailable",
        }
    }

    /// The marker as text. A gutter draws [`Self::Reconnecting`] as a spinner instead.
    pub(crate) fn marker(self) -> &'static str {
        match self {
            Self::Current => MARKER_LIVE,
            Self::Background => MARKER_PARKED,
            Self::Reconnecting => MARKER_RECONNECTING,
            Self::Offline => MARKER_LOST,
            Self::Lost => MARKER_FAILED,
            Self::Running => MARKER_ABSENT,
            Self::Restorable => MARKER_DORMANT,
            Self::Unreadable | Self::LastSeen | Self::Busy | Self::Unavailable => MARKER_QUIET,
        }
    }

    pub(crate) fn style(self, styles: SessionStatusStyles) -> Style {
        match self {
            Self::Current => styles.current,
            Self::Background => styles.background,
            Self::Reconnecting => styles.reconnecting,
            Self::Offline | Self::Lost => styles.offline,
            Self::Running
            | Self::Restorable
            | Self::Unreadable
            | Self::LastSeen
            | Self::Busy
            | Self::Unavailable => styles.label,
        }
    }

    /// What opening the session does, as an action verb. `None` for the session already on screen,
    /// and for one this build cannot open.
    pub(crate) fn verb(self) -> Option<&'static str> {
        match self {
            Self::Current | Self::Unreadable => None,
            Self::Background => Some("switch"),
            Self::Lost => Some("open"),
            Self::Reconnecting | Self::Offline | Self::LastSeen => Some("connect"),
            Self::Running | Self::Busy | Self::Unavailable => Some("attach"),
            Self::Restorable => Some("restore"),
        }
    }

    /// Picker left gutter: the marker, spinning while reconnecting.
    pub(crate) fn gutter(self, styles: SessionStatusStyles) -> ListItemGutter {
        let style = self.style(styles);
        match self {
            Self::Reconnecting => picker_circle_spinner_gutter(style),
            _ => picker_marker_gutter(self.marker(), style),
        }
    }
}

/// Theme-derived colors for session status chrome (Send-friendly for palette closures).
#[derive(Clone, Copy)]
pub(crate) struct SessionStatusStyles {
    pub current: Style,
    pub background: Style,
    pub reconnecting: Style,
    pub offline: Style,
    pub label: Style,
}

impl SessionStatusStyles {
    pub(crate) fn from_theme(theme: &Theme) -> Self {
        Self {
            current: Style::new().fg(theme.status.success),
            background: fg_only(&theme.muted),
            reconnecting: Style::new().fg(theme.status.warning),
            offline: Style::new().fg(theme.status.error),
            label: fg_only(&theme.muted),
        }
    }
}

pub(crate) fn picker_circle_spinner(style: Style) -> Spinner {
    Spinner::new()
        .spinner_style(SpinnerStyle::Circle)
        .style(style)
}

pub(crate) fn picker_circle_spinner_gutter(style: Style) -> ListItemGutter {
    ListItemGutter::spinner(picker_circle_spinner(style).gap(0).label(" "))
}

pub(crate) fn picker_marker_gutter(glyph: &str, style: Style) -> ListItemGutter {
    ListItemGutter::from_spans([Span::new(format!("{glyph} ")).style(style)])
}

/// Theme-derived colors for host status chrome, alongside [`SessionStatusStyles`].
#[derive(Clone, Copy)]
pub(crate) struct HostStatusStyles {
    pub connected: Style,
    pub reachable: Style,
    pub connecting: Style,
    pub unreachable: Style,
    pub disconnected: Style,
    pub label: Style,
}

impl HostStatusStyles {
    pub(crate) fn from_theme(theme: &Theme) -> Self {
        Self {
            connected: Style::new().fg(theme.status.success),
            reachable: Style::new().fg(theme.status.info),
            connecting: Style::new().fg(theme.status.info),
            unreachable: Style::new().fg(theme.status.error),
            disconnected: fg_only(&theme.muted),
            label: fg_only(&theme.muted),
        }
    }

    fn for_status(self, status: HostStatus) -> Style {
        match status {
            HostStatus::Connected => self.connected,
            HostStatus::Reachable => self.reachable,
            HostStatus::Connecting | HostStatus::Installing => self.connecting,
            HostStatus::Unreachable => self.unreachable,
            HostStatus::Disconnected | HostStatus::Offline => self.disconnected,
        }
    }
}

/// The display status of one known host, from this client's attachments on it plus its probe state.
///
/// Every surface that names a host's state goes through here, so the sidebar badge, the remote-host
/// picker row, and the session picker's group header can never call the same host three things.
///
/// `has_sessions` only decides the case where nothing has ever probed the host: a surface listing
/// *live* rows for it may pass `true` and read as reachable, but one listing remembered rows must
/// pass `false` — a memory is not evidence that anything answers there now.
pub(crate) fn host_connection_status(
    state: &State,
    target: &RemoteTarget,
    has_sessions: bool,
) -> HostStatus {
    let connections: Vec<ConnectionState> = std::iter::once(state.current())
        .chain(state.background.values())
        .filter(|attachment| attachment.remote_target.as_ref() == Some(target))
        .map(|attachment| attachment.connection)
        .collect();
    state
        .remote
        .hosts
        .status_for(target, connections.iter(), has_sessions)
}

/// The word for a host's state.
pub(crate) fn host_status_label(status: HostStatus) -> &'static str {
    match status {
        HostStatus::Connected => "Connected",
        HostStatus::Reachable => "Reached",
        HostStatus::Connecting => "Connecting…",
        HostStatus::Installing => "Installing…",
        HostStatus::Unreachable => "Unreachable",
        HostStatus::Offline => "Offline",
        HostStatus::Disconnected => "Disconnected",
    }
}

/// [`host_status_label`], saying how far a connection the user asked for has got.
pub(crate) fn host_progress_label(
    state: &State,
    target: &RemoteTarget,
    status: HostStatus,
) -> &'static str {
    use crate::state::ConnectStage;
    match (status, state.remote.connection(target)) {
        (HostStatus::Connecting, Some(connection)) => match connection.stage {
            ConnectStage::Connecting => host_status_label(status),
            ConnectStage::FindingRozi => "Looking for rozi…",
            ConnectStage::ListingSessions => "Listing sessions…",
        },
        _ => host_status_label(status),
    }
}

/// Picker left gutter for a host row.
pub(crate) fn host_status_gutter(status: HostStatus, styles: HostStatusStyles) -> ListItemGutter {
    let style = styles.for_status(status);
    match status {
        HostStatus::Connecting | HostStatus::Installing => picker_circle_spinner_gutter(style),
        HostStatus::Connected | HostStatus::Reachable => picker_marker_gutter(MARKER_LIVE, style),
        HostStatus::Unreachable => picker_marker_gutter(MARKER_FAILED, style),
        HostStatus::Disconnected | HostStatus::Offline => {
            picker_marker_gutter(MARKER_ABSENT, style)
        }
    }
}

/// Sidebar badge for a host row: the same marker the picker draws — a real spinner while
/// connecting, not a static glyph standing in for one — beside `label`.
pub(crate) fn host_status_badge(
    status: HostStatus,
    label: &'static str,
    styles: HostStatusStyles,
) -> Element {
    let style = styles.for_status(status);
    let marker: Element = match status {
        HostStatus::Connecting | HostStatus::Installing => {
            picker_circle_spinner(style).height(Length::Px(1)).into()
        }
        HostStatus::Connected | HostStatus::Reachable => Text::new(MARKER_LIVE)
            .style(style)
            .height(Length::Px(1))
            .into(),
        HostStatus::Unreachable => Text::new(MARKER_FAILED)
            .style(style)
            .height(Length::Px(1))
            .into(),
        HostStatus::Disconnected | HostStatus::Offline => Text::new(MARKER_ABSENT)
            .style(style)
            .height(Length::Px(1))
            .into(),
    };
    HStack::new()
        .gap(1)
        .width(Length::Auto)
        .height(Length::Px(1))
        .child(marker)
        .child(Text::new(label).style(styles.label).height(Length::Px(1)))
        .into()
}

/// Resolve a session on its exact host, including retained attachments. Discovery is not
/// consulted, so a session this client does not hold reads as [`SessionPresence::Running`].
pub(crate) fn session_presence_for(
    state: &State,
    name: &str,
    target: Option<&RemoteTarget>,
) -> SessionPresence {
    let current = state.current().session_name.as_deref() == Some(name)
        && state.current().remote_target.as_ref() == target;
    let attachment = state.attachment_by_identity(name, target);
    match SessionPresence::held(current, attachment.map(|attachment| attachment.connection)) {
        SessionPresence::Offline if attachment.is_some_and(|held| held.remote_session_lost) => {
            SessionPresence::Lost
        }
        presence => presence,
    }
}

/// How a discovered session row stands with this client.
pub(crate) fn session_row_presence(state: &State, entry: &DiscoveredSession) -> SessionPresence {
    session_presence_for(state, &entry.name, entry.remote_target.as_ref()).discovered(&entry.status)
}

/// Counts are relative to the session on screen. A tile in a different workspace of
/// the same session counts once, without implying a second session supplies it.
#[derive(Clone, Copy, Default)]
pub(crate) struct SessionLinks {
    linked: usize,
    shown_here: usize,
    shown_elsewhere: usize,
    from_here: usize,
}

impl SessionLinks {
    pub fn description(self) -> String {
        fields(
            [
                (self.shown_here, "shown here"),
                (self.from_here, "from here"),
                (self.linked, "linked"),
                (self.shown_elsewhere, "shown elsewhere"),
            ]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| format!("{n} {what}")),
        )
    }

    pub fn badge(self, nerd_icons: bool) -> String {
        let total = self.linked + self.shown_here + self.from_here + self.shown_elsewhere;
        if total == 0 {
            String::new()
        } else if nerd_icons {
            format!("󰌷 {total}") // nf-md-link U+F0337
        } else {
            format!("{total} linked")
        }
    }
}

/// Compute once per list, keyed like session discovery so SSH names never collide with local ones.
#[derive(Default)]
pub(crate) struct SessionLinkRows<'a>(
    std::collections::HashMap<(&'a str, Option<&'a RemoteTarget>), SessionLinks>,
);

impl<'a> SessionLinkRows<'a> {
    pub fn new(state: &'a State) -> Self {
        let mut rows = Self::default();
        for (source, destination) in state.session_link_placements() {
            let from_here = std::ptr::eq(source, state.current());
            let shown_here = std::ptr::eq(destination, state.current());
            if let Some(name) = destination.session_name.as_deref() {
                let row = rows
                    .0
                    .entry((name, destination.remote_target.as_ref()))
                    .or_default();
                if from_here && !shown_here {
                    row.from_here += 1;
                } else {
                    row.linked += 1;
                }
            }
            if !std::ptr::eq(source, destination)
                && let Some(name) = source.session_name.as_deref()
            {
                let row = rows
                    .0
                    .entry((name, source.remote_target.as_ref()))
                    .or_default();
                if shown_here {
                    row.shown_here += 1;
                } else {
                    row.shown_elsewhere += 1;
                }
            }
        }
        rows
    }

    pub fn get(&self, entry: &DiscoveredSession) -> SessionLinks {
        self.0
            .get(&(entry.name.as_str(), entry.remote_target.as_ref()))
            .copied()
            .unwrap_or_default()
    }
}

/// What a discovered session row says about the session after its status: its panes, the agents a
/// host monitor reports, who else shares it, and the profile it came from. The agents come before
/// the rest because a description cut short loses its end first, and `Codex blocked` is the part
/// worth going to the session for.
///
/// `others` counts the *other* clients attached — the ones a new attach would join.
pub(crate) fn session_facts(
    entry: &DiscoveredSession,
    agents: Option<&str>,
    others: u32,
    links: SessionLinks,
) -> String {
    let panes = match &entry.status {
        DiscoveredSessionStatus::Running { panes, .. }
        | DiscoveredSessionStatus::LastSeen { panes } => Some(count(*panes, "pane")),
        DiscoveredSessionStatus::Restorable
        | DiscoveredSessionStatus::Unreadable
        | DiscoveredSessionStatus::Busy
        | DiscoveredSessionStatus::Unknown => None,
    };
    let shared = (others > 0).then(|| format!("shared with {}", count(others as usize, "other")));
    let version = session_version_badge(entry);
    let profile = entry
        .origin
        .profile
        .as_ref()
        .map(|profile| format!("from {profile}"));
    fields(
        [
            panes,
            agents.map(str::to_string),
            Some(links.description()),
            shared,
            version,
            profile,
        ]
        .into_iter()
        .flatten(),
    )
}

/// A quiet version badge (`"rozi 0.0.41"`) when a running session's server release differs from
/// this binary's. Same-version sessions stay unbadged.
pub(crate) fn session_version_badge(entry: &DiscoveredSession) -> Option<String> {
    let version = entry.rozi_version()?;
    (version != env!("CARGO_PKG_VERSION")).then(|| format!("rozi {version}"))
}

/// How many clients other than this one, and the other windows of this process, are attached to a
/// running session.
pub(crate) fn other_clients(entry: &DiscoveredSession, presence: SessionPresence) -> u32 {
    match &entry.status {
        DiscoveredSessionStatus::Running { clients, .. } => {
            let own = crate::ops::window_registry::windows_showing(
                &entry.name,
                entry.remote_target.as_ref(),
            )
            .max(u32::from(presence.is_held()));
            clients.saturating_sub(own)
        }
        _ => 0,
    }
}

/// What a host monitor knows about the agents in one session, as a compact fact.
///
/// This is the payoff of the monitor layer: the answer to "does anything on that machine want me"
/// without opening a session there. It stays deliberately thin — a state and a count — because the
/// monitor carries semantic summaries rather than the pane runtime a real attachment streams.
///
/// `None` for a session this client is attached to. That attachment already publishes live pane
/// state to the Agents tab and the pane chrome, and a snapshot taken between polls would be the
/// staler of the two answers sitting next to each other.
pub(crate) fn host_agent_label(state: &State, entry: &DiscoveredSession) -> Option<String> {
    use crate::session::protocol::AgentState;
    let target = entry.remote_target.as_ref()?;
    if state
        .attachment_by_identity(&entry.name, Some(target))
        .is_some()
    {
        return None;
    }
    let agents = state.remote.agents.get(target)?;
    let mine = agents.iter().filter(|agent| agent.session == entry.name);
    // Severity order, the same rule pane chrome uses over a set of published rows: one blocked
    // agent outranks any number of working ones, and any working one outranks the finished. Idle
    // is deliberately absent — a state that prompts no action is not news, and spending the line
    // on it would push a blocked agent in the *next* session off the visible part of the row.
    let mut counts = [0_usize; 4];
    let mut named: [Option<&str>; 4] = [None; 4];
    for agent in mine {
        let bucket = match agent.state {
            AgentState::Blocked => 0,
            AgentState::Error => 1,
            AgentState::Working => 2,
            AgentState::Idle | AgentState::Done
                if state.agent_attention.summary_finished_unseen(agent) =>
            {
                3
            }
            AgentState::Idle | AgentState::Done => continue,
        };
        counts[bucket] += 1;
        named[bucket] = named[bucket].or(Some(agent.label.as_str()));
    }
    let (bucket, word) = [(0, "blocked"), (1, "error"), (2, "working"), (3, "done")]
        .into_iter()
        .find(|(bucket, _)| counts[*bucket] > 0)?;
    match (counts[bucket], named[bucket]) {
        // One agent can be named, and its own label says more than the number 1 ever could. The
        // state continues the phrase, so it stays lowercase like any other fact.
        (1, Some(label)) => Some(format!("{label} {word}")),
        (count, _) => Some(format!("{count} {word}")),
    }
}

/// What a checkout is to Git, when that is worth saying: a plain linked checkout says nothing.
/// Only the first that applies shows, so `Detached` gives way to anything that asks for attention.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CheckoutKind {
    Primary,
    StaleLock,
    Locked,
    Prunable,
    Detached,
}

impl CheckoutKind {
    pub(crate) fn of(tree: &WorktreeInfo) -> Option<Self> {
        if !tree.linked {
            Some(Self::Primary)
        } else if tree.lock.as_ref().is_some_and(|lock| lock.stale) {
            Some(Self::StaleLock)
        } else if tree.lock.is_some() {
            Some(Self::Locked)
        } else if tree.prunable {
            Some(Self::Prunable)
        } else if tree.branch.is_none() && !tree.bare {
            Some(Self::Detached)
        } else {
            None
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Primary => "Primary",
            Self::StaleLock => "Stale lock",
            Self::Locked => "Locked",
            Self::Prunable => "Prunable",
            Self::Detached => "Detached",
        }
    }

    /// A kind that asks for cleanup wears the warning colour.
    pub(crate) fn style(self, theme: &Theme) -> Style {
        match self {
            Self::StaleLock | Self::Prunable => Style::new().fg(theme.status.warning),
            Self::Primary | Self::Locked | Self::Detached => fg_only(&theme.muted),
        }
    }
}

pub(crate) const NEEDS_FORCE: &str = "Needs force";

/// A checkout's branch, or what stands in for one: a detached checkout goes by its directory, and
/// [`CheckoutKind::Detached`] says why.
pub(crate) fn checkout_branch(tree: &WorktreeInfo) -> std::borrow::Cow<'_, str> {
    match (&tree.branch, tree.bare) {
        (_, true) => "(bare)".into(),
        (Some(branch), false) => branch.as_str().into(),
        (None, false) => crate::state::projects::path_name(&tree.path).into(),
    }
}

pub(crate) fn work_status_label(status: WorkStatus) -> &'static str {
    match status {
        WorkStatus::Open => "Open",
        WorkStatus::Draft => "Draft",
        WorkStatus::Merged => "Merged",
        WorkStatus::Closed => "Closed",
        WorkStatus::Passed => "Passed",
        WorkStatus::Failed => "Failed",
        WorkStatus::Running => "Running",
    }
}

pub(crate) fn work_status_style(theme: &Theme, status: WorkStatus) -> Style {
    match status {
        WorkStatus::Passed => Style::new().fg(theme.status.success),
        WorkStatus::Failed => Style::new().fg(theme.status.error),
        WorkStatus::Running => Style::new().fg(theme.status.warning),
        WorkStatus::Merged => fg_only(&theme.accent),
        WorkStatus::Open | WorkStatus::Draft | WorkStatus::Closed => fg_only(&theme.muted),
    }
}

/// A pull request beside an agent, whose checkout the row already names: `#395 Failed`. The number
/// and its status read as one fact, as a state and its time do. `Stale` follows when the host's last
/// lookup failed, as it does in Worktrees.
pub(crate) fn pull_request_badge(pull_request: &crate::state::AgentPullRequest) -> String {
    let badge = format!(
        "#{} {}",
        pull_request.number,
        work_status_label(pull_request.status)
    );
    if pull_request.stale {
        fields([badge.as_str(), "Stale"])
    } else {
        badge
    }
}

/// An agent's pull request in its status's colour, or muted when stale: a colour would claim the
/// status is current.
pub(crate) fn agent_pull_request_style(
    theme: &Theme,
    pull_request: &crate::state::AgentPullRequest,
) -> Style {
    if pull_request.stale {
        fg_only(&theme.muted)
    } else {
        work_status_style(theme, pull_request.status)
    }
}

/// A checkout's pull request — `#114 · Passed`, then `Stale` when the last lookup failed and this
/// is the one before it — with the status that colours it. `PR unavailable` for a branch whose
/// lookup failed with nothing to fall back on; `None` when there is nothing to say.
pub(crate) fn pull_request_text(
    tree: &WorktreeInfo,
    statuses: &WorktreeStatuses,
) -> Option<(String, Option<WorkStatus>)> {
    match statuses.checkouts.get(&tree.path) {
        Some(pr) => Some((
            fields([
                format!("#{}", pr.number).as_str(),
                work_status_label(pr.status),
                if statuses.unavailable { "Stale" } else { "" },
            ]),
            Some(pr.status),
        )),
        None if tree.linked && tree.branch.is_some() && statuses.unavailable => {
            Some(("PR unavailable".to_string(), None))
        }
        None => None,
    }
}

/// A checkout described on one line, as a picker row reads it: its kind, then its pull request.
pub(crate) fn checkout_description(tree: &WorktreeInfo, statuses: &WorktreeStatuses) -> String {
    fields([
        CheckoutKind::of(tree).map_or("", CheckoutKind::label),
        pull_request_text(tree, statuses)
            .map(|(text, _)| text)
            .unwrap_or_default()
            .as_str(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::protocol::AgentSummary;

    const PRESENCES: [SessionPresence; 11] = [
        SessionPresence::Current,
        SessionPresence::Background,
        SessionPresence::Reconnecting,
        SessionPresence::Offline,
        SessionPresence::Lost,
        SessionPresence::Running,
        SessionPresence::Restorable,
        SessionPresence::Unreadable,
        SessionPresence::LastSeen,
        SessionPresence::Busy,
        SessionPresence::Unavailable,
    ];

    /// Several detached checkouts all read `(detached)` and could not be told apart.
    #[test]
    fn detached_checkout_goes_by_its_directory() {
        let tree = WorktreeInfo {
            path: "/src/wt/review-481".to_string(),
            branch: None,
            detached: true,
            bare: false,
            prunable: false,
            linked: true,
            lock: None,
        };
        assert_eq!(checkout_branch(&tree), "review-481");
        assert_eq!(CheckoutKind::of(&tree), Some(CheckoutKind::Detached));
    }

    /// A parked session and an offline host both used to wear `○`, which said a session in the
    /// background was as gone as a host that cannot be reached. Every state that has news of its
    /// own needs a marker of its own; only the quiet ones, which defer to their words, share `·`.
    #[test]
    fn every_session_marker_stands_for_one_state() {
        let markers: Vec<&str> = PRESENCES
            .iter()
            .map(|presence| presence.marker())
            .filter(|marker| *marker != MARKER_QUIET)
            .collect();
        for (index, marker) in markers.iter().enumerate() {
            assert!(
                !markers[index + 1..].contains(marker),
                "{marker} is used for more than one state"
            );
        }
    }

    /// A status reads the same in every view, so every word Rozi owns starts with a capital and no
    /// view lowercases it.
    #[test]
    fn every_owned_status_is_capitalized() {
        let hosts = [
            HostStatus::Connected,
            HostStatus::Reachable,
            HostStatus::Connecting,
            HostStatus::Installing,
            HostStatus::Unreachable,
            HostStatus::Offline,
            HostStatus::Disconnected,
        ]
        .map(host_status_label);
        let checkouts = [
            CheckoutKind::Primary,
            CheckoutKind::StaleLock,
            CheckoutKind::Locked,
            CheckoutKind::Prunable,
        ]
        .map(CheckoutKind::label);
        let work = [
            WorkStatus::Open,
            WorkStatus::Draft,
            WorkStatus::Merged,
            WorkStatus::Closed,
            WorkStatus::Passed,
            WorkStatus::Failed,
            WorkStatus::Running,
        ]
        .map(work_status_label);
        for label in PRESENCES
            .map(SessionPresence::label)
            .into_iter()
            .chain(hosts)
            .chain(checkouts)
            .chain(work)
        {
            assert!(
                label.starts_with(char::is_uppercase),
                "a status is capitalized: {label}"
            );
        }
    }

    /// And every action is a lowercase verb, so a hover never reads as a state.
    #[test]
    fn every_session_verb_is_lowercase() {
        for verb in PRESENCES.iter().filter_map(|presence| presence.verb()) {
            assert!(
                verb.starts_with(char::is_lowercase),
                "an action is lowercase: {verb}"
            );
        }
    }

    #[test]
    fn fields_skip_empty_parts_and_counts_pluralize() {
        assert_eq!(fields(["#114", "", "Passed"]), "#114 · Passed");
        assert_eq!(fields(["", ""]), "");
        assert_eq!(count(1, "pane"), "1 pane");
        assert_eq!(count(0, "pane"), "0 panes");
        assert_eq!(count(3, "other"), "3 others");
        assert_eq!(session_at("dev", Some("workbox")), "dev@workbox");
        assert_eq!(session_at("dev", None), "dev");
    }

    #[test]
    fn presence_uses_attachment_identity_and_keeps_other_hosts_running() {
        let mut state = State::new(crate::config::Config::default(), Theme::default());
        state.current_mut().session_name = Some("dev".into());
        let remote = RemoteTarget::Alias("workbox".into());
        let presence = |state: &State, target| session_presence_for(state, "dev", target).label();
        assert_eq!(presence(&state, None), "Current");
        assert_eq!(presence(&state, Some(&remote)), "Running");
        let mut attachment = crate::state::Attachment::new();
        attachment.session_name = Some("dev".into());
        attachment.remote_target = Some(remote.clone());
        attachment.connection = ConnectionState::Connected;
        state.background.insert(1, attachment);
        for (connection, expected) in [
            (ConnectionState::Connected, "Background"),
            (ConnectionState::Reconnecting, "Reconnecting"),
            (ConnectionState::Disconnected, "Offline"),
        ] {
            state.background.get_mut(&1).unwrap().connection = connection;
            assert_eq!(presence(&state, Some(&remote)), expected);
            assert_eq!(presence(&state, None), "Current");
        }
    }

    /// Discovery speaks only for a session this client does not hold.
    #[test]
    fn discovery_refines_only_an_unheld_session() {
        assert_eq!(
            SessionPresence::Running.discovered(&DiscoveredSessionStatus::Restorable),
            SessionPresence::Restorable
        );
        assert_eq!(
            SessionPresence::Running.discovered(&DiscoveredSessionStatus::Unknown),
            SessionPresence::Unavailable
        );
        assert_eq!(
            SessionPresence::Background.discovered(&DiscoveredSessionStatus::Busy),
            SessionPresence::Background
        );
    }

    fn summary(
        session: &str,
        pane: crate::pane::id::PaneId,
        label: &str,
        state: &str,
    ) -> AgentSummary {
        AgentSummary {
            reference: crate::session::protocol::AgentRef::for_test(pane, 0, None),
            session: session.into(),
            agent: label.to_lowercase(),
            label: label.into(),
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
            background: false,
            follow_ups: None,
            seen: None,
            changed_at: 0,
            handle: None,
            numbered: false,
        }
    }

    fn discovered(name: &str, target: &RemoteTarget) -> DiscoveredSession {
        DiscoveredSession {
            name: name.into(),
            origin: Default::default(),
            host: Some(target.display_label()),
            remote_target: Some(target.clone()),
            ephemeral: false,
            status: DiscoveredSessionStatus::Running {
                terminal_engine: None,
                panes: 1,
                clients: 0,
                has_layout: false,
                effective_protocol: None,
                rozi_version: None,
            },
        }
    }

    /// Panes first, then the agents, then who shares it and where it came from; a status that has
    /// no panes to count starts with what follows.
    #[test]
    fn session_facts_follow_one_order() {
        let mut entry = discovered("dev", &RemoteTarget::Alias("workbox".into()));
        entry.origin.profile = Some("web".into());
        assert_eq!(
            session_facts(&entry, Some("Codex blocked"), 2, SessionLinks::default()),
            "1 pane · Codex blocked · shared with 2 others · from web"
        );
        entry.status = DiscoveredSessionStatus::Running {
            terminal_engine: None,
            panes: 1,
            clients: 0,
            has_layout: false,
            effective_protocol: Some(52),
            rozi_version: Some(env!("CARGO_PKG_VERSION").into()),
        };
        assert_eq!(
            session_facts(&entry, None, 0, SessionLinks::default()),
            "1 pane · from web",
            "same-version session stays unbadged"
        );
        entry.status = DiscoveredSessionStatus::Running {
            terminal_engine: None,
            panes: 1,
            clients: 0,
            has_layout: false,
            effective_protocol: Some(52),
            rozi_version: Some("0.0.41".into()),
        };
        assert_eq!(
            session_facts(&entry, None, 0, SessionLinks::default()),
            "1 pane · rozi 0.0.41 · from web",
            "older in-window session shows a quiet version badge"
        );
        entry.status = DiscoveredSessionStatus::Restorable;
        assert_eq!(
            session_facts(&entry, None, 0, SessionLinks::default()),
            "from web"
        );
    }

    /// The row has one line to spend, so it spends it on the most urgent thing the monitor knows.
    /// Idle is the state it must never name: a machine full of quiet agents would otherwise fill
    /// every row with news of nothing.
    #[test]
    fn host_agent_label_reports_the_most_urgent_state_in_the_session() {
        let target = RemoteTarget::Alias("workbox".into());
        let mut state = State::new(crate::config::Config::default(), Theme::default());
        let entry = discovered("dev", &target);

        // Nothing known about the host at all: no token, not an empty one.
        assert_eq!(host_agent_label(&state, &entry), None);

        state.remote.agents.insert(
            target.clone(),
            vec![
                summary("dev", 1, "Codex", "working"),
                summary("dev", 2, "Claude Code", "blocked"),
                summary("dev", 3, "OpenCode", "idle"),
                // A different session on the same host must not leak into this row.
                summary("backend", 4, "Codex", "blocked"),
            ],
        );
        assert_eq!(
            host_agent_label(&state, &entry).as_deref(),
            Some("Claude Code blocked")
        );

        // Several in the winning bucket: a count, since no single label describes them.
        state.remote.agents.insert(
            target.clone(),
            vec![
                summary("dev", 1, "Codex", "blocked"),
                summary("dev", 2, "Claude Code", "blocked"),
            ],
        );
        assert_eq!(
            host_agent_label(&state, &entry).as_deref(),
            Some("2 blocked")
        );

        // A custom status is an active run, by the same rule the pane chrome uses.
        state.remote.agents.insert(
            target.clone(),
            vec![summary("dev", 1, "Codex", "running tests")],
        );
        assert_eq!(
            host_agent_label(&state, &entry).as_deref(),
            Some("Codex working")
        );

        // Quiet agents say nothing at all, including seen `done` agents; an unseen finish reads
        // `done` regardless of whether its raw state is `idle` or `done`.
        let mut seen_done = summary("dev", 1, "Codex", "done");
        seen_done.completions = 1;
        seen_done.seen = Some(1);
        state.remote.agents.insert(
            target.clone(),
            vec![seen_done, summary("dev", 2, "Pi", "idle")],
        );
        assert_eq!(host_agent_label(&state, &entry), None);

        let mut unseen_idle = summary("dev", 1, "Codex", "idle");
        unseen_idle.completions = 1;
        unseen_idle.seen = Some(0);
        state
            .remote
            .agents
            .insert(target.clone(), vec![unseen_idle]);
        assert_eq!(
            host_agent_label(&state, &entry).as_deref(),
            Some("Codex done")
        );
    }

    /// An attachment streams live pane runtime to the Agents tab. A monitor snapshot taken between
    /// polls is the staler of the two answers, so the row stops repeating it.
    #[test]
    fn an_attached_session_reports_no_monitor_token() {
        let target = RemoteTarget::Alias("workbox".into());
        let mut state = State::new(crate::config::Config::default(), Theme::default());
        state
            .remote
            .agents
            .insert(target.clone(), vec![summary("dev", 1, "Codex", "blocked")]);
        let entry = discovered("dev", &target);
        assert_eq!(
            host_agent_label(&state, &entry).as_deref(),
            Some("Codex blocked")
        );

        state.current_mut().session_name = Some("dev".into());
        state.current_mut().remote_target = Some(target.clone());
        assert_eq!(host_agent_label(&state, &entry), None);
    }
}
