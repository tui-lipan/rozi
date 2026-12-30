use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use tui_lipan::{ExitQueue, GraphicsMediaPolicy};

use super::{
    ORPHAN_OUTPUT_GLOBAL_CAP, ORPHAN_OUTPUT_KEY_CAP, Pane, PendingPaneSpawn, PendingSessionAttach,
    SharedSessionState, Workspace,
};
use crate::layout::model::WORKSPACE_COUNT;
use crate::pane::id::PaneId;
use crate::runtime_metrics::{
    ByteBufferMetrics, OrphanOutputMetrics, RuntimeMetrics, unix_time_millis,
};
use crate::session::naming::is_ephemeral_session_name;

/// Identity of an attachment. Equal to the `runtime_epoch` the attachment was committed with, which
/// is also the epoch its server frames carry, so a background attachment's output routes to it while
/// the current attachment keeps [`super::State::runtime_epoch`].
pub type AttachmentId = u64;

/// A shared pane to close once this client holds layout control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeferredClose {
    pub pane_id: PaneId,
    pub generation: u64,
    /// Whether the server's layout places the pane: an exited pane stays placed until a controller
    /// closes it, while a failed spawn never was.
    pub placed: bool,
}

/// What leaving a session behind should do with it. Produced by [`Attachment::disposition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionDisposition {
    /// Leave it running. Named sessions, sessions shared with another client, and anything this
    /// client does not solely own all land here — none of them are ours to close.
    Keep,
    /// Close it without asking. A temporary session the client created for the user and that they
    /// never worked in holds nothing, and nothing can reattach to it by name.
    Discard,
    /// Ours and temporary, but the user worked in it and something is still running. Closing it
    /// would lose real work, and naming it is the only way to keep it, so the user decides.
    AskBeforeClosing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectionState {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    AuthRequired,
    Unreachable,
    Incompatible,
}

pub(crate) struct PresentationProgress {
    pub(crate) output: crate::session::protocol::PresentationAck,
    pub(crate) acknowledged: u64,
}

/// The client's connection to one session together with that session's window-manager state: the
/// session client handle and identity (name, remote host), the shared-layout lease, the
/// spawn/replay buffers, and the workspaces/focus/pane-id space scoped to that session.
///
/// `State` keeps one current attachment plus a keyed set of background attachments. Each attachment
/// carries its own `next_pane_id`/`next_pty_generation` so two live sessions can never mint
/// colliding `(pane_id, generation)` routing keys.
pub struct Attachment {
    /// This attachment's identity, matching its server frames' epoch. `0` until committed (the
    /// current attachment's live epoch is [`super::State::runtime_epoch`]); stamped when the
    /// attachment is parked into [`super::State::background`].
    pub epoch: AttachmentId,
    pub workspaces: Vec<Workspace>,
    pub active_workspace: usize,
    pub focused_pane: Option<PaneId>,
    pub next_pane_id: PaneId,
    pub next_pty_generation: u64,
    pub(crate) presentation_bindings: HashMap<u64, PresentationProgress>,
    pub(crate) presentation_connection: Option<crate::session::client::ConnectionToken>,
    /// The focus this connection last heard of, `None` before the first report.
    pub(crate) reported_focus: Option<Option<bool>>,
    pub(crate) presentation_interest:
        HashMap<(PaneId, bool), crate::session::protocol::PanePresentationInterest>,
    pub session_client: Option<crate::session::client::SessionClient>,
    pub session_name: Option<String>,
    pub session_instance: Option<crate::session::protocol::SessionInstanceId>,
    /// Actions deployed in this session that the palette can offer.
    pub session_actions: Vec<crate::control::PaletteAction>,
    /// The agents this session's host can start, as it last answered.
    pub launchable_agents: Vec<crate::control::LaunchableAgent>,
    /// The session's live and recently settled agent requests, without their text.
    pub agent_requests: Vec<crate::control::AgentRequestSummary>,
    /// The server's clock when it last sent them, and when they arrived here, so ages are
    /// reckoned from the server's clock rather than this machine's.
    pub agent_requests_clock: Option<(u64, std::time::Instant)>,
    /// When attached via `--remote`, the remote host alias/URL; `None` for local sessions.
    /// Local-filesystem features (file tree, profile path capture) must treat server cwds as
    /// remote when this is set, even if `cwd_host` is `None` (server-relative).
    pub remote_host: Option<String>,
    /// The session server's filesystem rules, retained while disconnected and when parked.
    pub(crate) path_family: crate::platform::paths::PathFamily,
    /// `SSH_CONNECTION` the far host reported for the current link; `None` for local sessions.
    pub(crate) ssh_connection: Option<String>,
    /// The resolved `--remote` target for the current session, carried alongside `remote_host` so a
    /// dropped link reconnects to the *same* remote host instead of re-parsing (or, worse, falling
    /// back to a same-named local session). `None` for local sessions.
    pub remote_target: Option<crate::session::remote::RemoteTarget>,
    pub origin: crate::session::origin::SessionOrigin,
    pub deferred_profile_seed: Option<(String, PathBuf)>,
    pub pending_profile_loaded: Option<(String, PathBuf, String)>,
    pub connection: ConnectionState,
    /// The previous remote server is confirmed gone. Reattaching is recreation, so the client
    /// waits for an explicit user choice instead of silently seeding a replacement.
    pub remote_session_lost: bool,
    /// Attach mode to restore after a dropped link. This remains available after shared-session
    /// bookkeeping is cleared during disconnect.
    pub reconnect_read_only: bool,
    pub session_attached: bool,
    pub pending_session_attach: Option<PendingSessionAttach>,
    /// When rozi last reconnected this session by itself because its host answered. Set, it holds
    /// back another try, so a host that refuses is not asked again on every change it reports.
    /// Cleared when the host goes away, when the user reconnects, or when the connection it
    /// brought back lasted.
    pub(crate) auto_reconnect_at: Option<std::time::Instant>,
    /// The user stopped this session's reconnect. While it stays on screen, only they start
    /// another.
    pub(crate) reconnect_stopped: bool,
    /// Deferred launches, including requests made before attach and shared creations waiting
    /// for the preceding transaction. Only one shared creation is submitted at a time;
    /// owner-local launches do not wait for shared layout publication.
    pub pending_spawns: Vec<PendingPaneSpawn>,
    /// Replay commands (see [`PaneIdentity::replay`]) waiting for their pane's `SpawnResult`,
    /// keyed by `(pane_id, generation)`. The spawn goes out with `launch: None` so the server
    /// launches the interactive shell; once the spawn succeeds the command is sent as pane input
    /// (with a trailing carriage return), where it sits as type-ahead until the shell's first
    /// prompt reads and runs it. Only the client that requested the spawn holds the entry, so a
    /// multi-client session injects it exactly once.
    pub pending_replay_inputs: HashMap<(PaneId, u64), String>,
    /// Latest authoritative layout received while this attachment was in the background. Applied
    /// when it becomes current so background protocol traffic never mutates the visible session.
    pub pending_background_layout: Option<(u64, crate::layout::shared::SharedLayout)>,
    /// Another client's in-flight tiled drag, scoped to this session attachment.
    pub remote_drag: Option<crate::layout::shared::RemoteDrag>,
    /// Pane whose remote drag was cleared by a controller change. It gets one instant transition
    /// while the tiles around it animate back into the authoritative layout.
    pub remote_drag_snap: Cell<Option<PaneId>>,
    /// Structural closes deferred while this attachment is parked, or follows a session nobody
    /// controls. Applied once it is in the foreground holding layout control.
    pub pending_background_closes: Vec<DeferredClose>,
    /// Shared panes that had focus when they exited, whose `pane-exited` has not arrived yet.
    ///
    /// A session event follows the state it describes, and closing an exited pane moves focus, so
    /// by the time the events about its death arrive the pane no longer looks focused.
    pub(crate) exited_while_focused: Vec<PaneId>,
    pub(crate) recent_pane_exits: crate::pane::id::RecentPaneExits,
    /// Latest pending terminal size per `(local, pane)`. This outlives a transport reconnect so an
    /// unchanged viewport is still delivered after the new client is installed.
    pub pending_resizes: HashMap<(bool, PaneId), (u16, u16)>,
    /// Whether a batched `Msg::FlushPaneResizes` timer is in flight.
    pub resize_flush_scheduled: bool,
    /// Generation of the currently valid resize timer. Replacing it fences a queued stale timer.
    pub resize_flush_generation: u64,
    /// Recently removed authoritative panes retained only so a same-generation layout correction
    /// can restore the client-side terminal screen while Canvas owns the visual exit subtree.
    pub retired_panes: ExitQueue<(PaneId, u64), Pane>,
    /// Shared-session bookkeeping for the attached named/ephemeral session: the layout lease,
    /// revision counters, canonical canvas, and reconciliation buffers. `None` until the session
    /// handshake completes (and while purely local, pre-attach).
    pub shared: Option<SharedSessionState>,
    /// Whether this session was created for the user rather than by the user: the startup
    /// ephemeral, or the one a fallback path had to invent. Only these are discarded on switch-away
    /// when untouched — a session the user explicitly asked for is theirs to keep.
    pub auto_created: bool,
    /// Whether the user has actually worked in this session: typed into a pane, pasted, sent input,
    /// or spawned a pane by hand. An ephemeral that never got this far holds nothing worth
    /// preserving, so it is neither retained across a switch nor worth warning about on quit.
    pub engaged: bool,
    /// When this attachment was last parked, as a monotonic counter; `0` while it has never been.
    /// Attachment ids are stable identities rather than a use order — parking one reuses its id —
    /// so recency needs its own stamp. Read when something has to land the user on the session they
    /// were most recently on, such as disconnecting the host the current one lives on.
    pub parked_seq: u64,
    /// True while a bounded `HistoryHydrationTick` timer is already scheduled for this attachment.
    pub(crate) history_hydration_scheduled: bool,
}

impl Attachment {
    /// Whether this client may only watch the session.
    pub(crate) fn is_read_only(&self) -> bool {
        self.reconnect_read_only || self.shared.as_ref().is_some_and(|shared| shared.read_only)
    }

    /// `fit` as a pane shows it, with the name of the client that borrows the pane.
    pub(crate) fn borrowed_grid(
        &self,
        fit: crate::session::protocol::PaneFit,
    ) -> crate::pane::BorrowedGrid {
        let by = self
            .shared
            .as_ref()
            .and_then(|shared| shared.clients.iter().find(|client| client.id == fit.client))
            .map_or_else(
                || "another client".to_owned(),
                |client| client.label.clone(),
            );
        crate::pane::BorrowedGrid {
            by,
            cols: fit.cols,
            rows: fit.rows,
        }
    }

    /// This attachment's client-side resource counters, sampled now, with the server's last
    /// cached report.
    pub fn runtime_metrics(&self) -> RuntimeMetrics {
        let (client_inbound, client_outbound, piped_remote, server) = self
            .session_client
            .as_ref()
            .map(|client| {
                let stats = client.runtime_stats();
                (
                    stats.inbound,
                    Some(stats.outbound),
                    stats.piped_remote,
                    stats.server,
                )
            })
            .unwrap_or((None, None, None, None));
        let orphan = self
            .shared
            .as_ref()
            .map(|shared| shared.orphan_output_stats())
            .unwrap_or_default();

        RuntimeMetrics {
            terminal_graphics: tui_lipan::terminal_graphics_metrics(),
            sampled_at_unix_ms: unix_time_millis(),
            client_inbound,
            client_outbound,
            piped_remote,
            orphan_output: OrphanOutputMetrics {
                bytes: ByteBufferMetrics::new(
                    orphan.retained,
                    orphan.high_water,
                    ORPHAN_OUTPUT_GLOBAL_CAP,
                ),
                keys: orphan.keys as u64,
                capacity_keys: ORPHAN_OUTPUT_KEY_CAP as u64,
            },
            server,
        }
    }

    /// Where this attachment's client runs relative to the server spawning its panes.
    pub(crate) fn client_site(&self) -> crate::pane::spawn_policy::ClientSite {
        if self.remote_host.is_some() {
            crate::pane::spawn_policy::ClientSite::Remote {
                ssh_connection: self.ssh_connection.clone(),
            }
        } else {
            crate::pane::spawn_policy::ClientSite::Local
        }
    }

    /// A fresh, unattached attachment (no session client, purely local, nothing pending) with an
    /// empty set of workspaces. Callers that need an initial pane populate `workspaces` after.
    pub fn new() -> Self {
        Self {
            epoch: 0,
            workspaces: (0..WORKSPACE_COUNT).map(Workspace::new).collect(),
            active_workspace: 0,
            focused_pane: None,
            next_pane_id: 1,
            next_pty_generation: 1,
            presentation_bindings: HashMap::new(),
            presentation_connection: None,
            reported_focus: None,
            presentation_interest: HashMap::new(),
            session_client: None,
            session_name: None,
            session_instance: None,
            session_actions: Vec::new(),
            launchable_agents: Vec::new(),
            agent_requests: Vec::new(),
            agent_requests_clock: None,
            remote_host: None,
            path_family: crate::platform::paths::PathFamily::local(),
            ssh_connection: None,
            remote_target: None,
            origin: crate::session::origin::SessionOrigin::default(),
            deferred_profile_seed: None,
            pending_profile_loaded: None,
            connection: ConnectionState::Disconnected,
            remote_session_lost: false,
            reconnect_read_only: false,
            session_attached: false,
            pending_session_attach: None,
            auto_reconnect_at: None,
            reconnect_stopped: false,
            pending_spawns: Vec::new(),
            pending_replay_inputs: HashMap::new(),
            pending_background_layout: None,
            remote_drag: None,
            remote_drag_snap: Cell::new(None),
            pending_background_closes: Vec::new(),
            exited_while_focused: Vec::new(),
            recent_pane_exits: Default::default(),
            pending_resizes: HashMap::new(),
            resize_flush_scheduled: false,
            resize_flush_generation: 0,
            retired_panes: ExitQueue::with_exit_timeout(
                crate::layout::anim::retained_pane_timeout(
                    crate::layout::anim::WindowAnimationConfig::default(),
                    tui_lipan::DEFAULT_FRAME_RATE,
                ),
            ),
            shared: None,
            auto_created: false,
            engaged: false,
            parked_seq: 0,
            history_hydration_scheduled: false,
        }
    }

    pub fn retire_pane(&mut self, pane: Pane, timeout: Duration) {
        let key = (pane.id, pane.pty_generation);
        let keys = self
            .retired_panes
            .iter()
            .map(|(key, _, _)| *key)
            .collect::<Vec<_>>();
        let mut replacement = ExitQueue::with_exit_timeout(timeout);
        for key in keys {
            if let Some(transfer) = self.retired_panes.transfer_out(&key) {
                replacement.adopt(transfer);
            }
        }
        self.retired_panes = replacement;
        self.retired_panes.sync([(key, pane)]);
        self.retired_panes
            .sync(std::iter::empty::<((PaneId, u64), Pane)>());
    }

    pub fn take_retired_pane(&mut self, id: PaneId, generation: u64) -> Option<Pane> {
        self.retired_panes.expire();
        self.retired_panes
            .transfer_out(&(id, generation))
            .map(|transfer| transfer.into_parts().1)
    }

    /// Drop queued replay inputs whose spawn can no longer complete. Called when the session
    /// connection is torn down (disconnect, attach-elsewhere reseed): only a spawn still waiting
    /// in [`Self::pending_spawns`] will ever produce a `SpawnResult` for its key, and a stale
    /// entry must not linger - `reset_state_for_shared_seed` restarts the generation counter, so
    /// a later attachment could mint the same `(pane_id, generation)` key and receive a command
    /// meant for a pane of the previous session.
    pub fn prune_replay_inputs_to_pending_spawns(&mut self) {
        if self.pending_replay_inputs.is_empty() {
            return;
        }
        let queued: std::collections::HashSet<(PaneId, u64)> = self
            .pending_spawns
            .iter()
            .map(|spawn| (spawn.pane_id, spawn.generation))
            .collect();
        self.pending_replay_inputs
            .retain(|key, _| queued.contains(key));
    }

    /// Find a workspace pane by id within this attachment. Unlike [`crate::pane::lifecycle::find_pane_mut`]
    /// it does not consult the popup or the client-owned scratchpad on `State`, so this is the
    /// finder used to apply a *background* attachment's server output to its own screens.
    pub fn find_pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.workspaces
            .iter_mut()
            .flat_map(|workspace| workspace.panes.iter_mut())
            .find(|pane| pane.id == id)
    }

    /// Remember to close a pane once this client holds layout control.
    pub fn defer_close(&mut self, close: DeferredClose) {
        if !self.pending_background_closes.contains(&close) {
            self.pending_background_closes.push(close);
        }
    }

    /// Drop deferred closes the server's `layout` has overtaken. An exited pane it no longer places
    /// was closed by someone else, and a failed spawn it does place is another client's pane. Ids
    /// and generations are reused, so a close kept past that could end a live replacement. Every
    /// layout has to be checked: a later one may already place the replacement.
    pub fn drop_overtaken_closes(&mut self, layout: &crate::layout::shared::SharedLayout) {
        self.pending_background_closes.retain(|close| {
            let placed = layout
                .workspaces
                .iter()
                .flat_map(|workspace| &workspace.panes)
                .any(|pane| (pane.pane_id, pane.generation) == (close.pane_id, close.generation));
            placed == close.placed
        });
    }

    /// Which out-of-band graphics media the panes of this attachment may read.
    ///
    /// A pane hands over a picture by naming a file only when the process that wrote it and the
    /// client that draws it share a filesystem. Over `--remote` they do not, so nothing named is
    /// opened - a path arriving from the far side would resolve against this machine's files.
    /// Locally the re-readable medium is allowed and the consuming ones are not, because several
    /// clients can be attached to one session and the first reader would take the frame from the
    /// others.
    pub fn image_media_policy(&self) -> GraphicsMediaPolicy {
        if self.remote_target.is_some() {
            GraphicsMediaPolicy::NONE
        } else {
            GraphicsMediaPolicy::SHARED
        }
    }

    /// Apply server output to a *background* attachment: update the pane's screen (or buffer it as
    /// orphan output when the pane's layout commit has not arrived yet) and mark unseen activity.
    /// None of the current-attachment view side effects (bell notifications, focus, rendering) run,
    /// since a background attachment is never drawn - only its screen is kept live for an instant
    /// switch-back.
    pub fn apply_background_output(&mut self, pane_id: PaneId, generation: u64, bytes: &[u8]) {
        self.apply_background_media_output(pane_id, generation, bytes, Vec::new());
    }

    pub fn apply_background_media_output(
        &mut self,
        pane_id: PaneId,
        generation: u64,
        bytes: &[u8],
        media: Vec<tui_lipan::TerminalOutputMedia>,
    ) {
        let policy = self.image_media_policy();
        // A parked layout can still hold an older occupant of this slot. Buffer
        // replay for its successor until the new layout is installed.
        if let Some(pane) = self.find_pane_mut(pane_id)
            && pane.pty_generation >= generation
        {
            if pane.pty_generation == generation {
                pane.terminal.set_media_policy(policy);
                if pane
                    .terminal
                    .process_server_output_media(bytes, media)
                    .is_err()
                {
                    if let Some(client) = &self.session_client {
                        client.end_for_replay();
                    }
                    return;
                }
                pane.terminal.take_bell();
                pane.activity.last_activity = Some(std::time::Instant::now());
                pane.activity.has_unseen_output = true;
            }
        } else if let Some(shared) = self.shared.as_mut()
            && !shared.buffer_orphan_media(pane_id, generation, bytes, media)
            && let Some(client) = &self.session_client
        {
            client.end_for_replay();
        }
    }

    /// Whether this attachment has no connection and nothing is bringing one up.
    pub(crate) fn connection_is_down(&self) -> bool {
        !self.session_attached
            && self.pending_session_attach.is_none()
            && matches!(
                self.connection,
                ConnectionState::Disconnected | ConnectionState::Unreachable
            )
    }

    /// Preserve the last rendered screens while dropping transport-specific state after a link
    /// ends. A background attachment can then be restored immediately and reconnect in place.
    pub fn mark_disconnected(&mut self) {
        self.connection = ConnectionState::Disconnected;
        self.launchable_agents.clear();
        self.session_attached = false;
        self.session_client = None;
        self.session_instance = None;
        self.recent_pane_exits = Default::default();
        self.shared = None;
        // A layout deferred while parked needs the pane metadata just dropped; the reconnect's
        // attach carries the whole layout again. Pending closes stay: the server keeps an exited
        // pane placed, so only this client remembers to close it, after the reconnect.
        self.pending_background_layout = None;
        self.remote_drag = None;
        self.remote_drag_snap.set(None);
        self.prune_replay_inputs_to_pending_spawns();
        for pane in self
            .workspaces
            .iter_mut()
            .flat_map(|workspace| workspace.panes.iter_mut())
        {
            pane.terminal.status =
                tui_lipan::ManagedTerminalStatus::Error("session disconnected".into());
            pane.terminal.borrowed = None;
        }
    }

    /// The active workspace. A single-borrow accessor so callers avoid the
    /// `workspaces[active_workspace]` double index, which would borrow the attachment twice.
    pub fn active_workspace_ref(&self) -> &Workspace {
        &self.workspaces[self.active_workspace]
    }

    /// Mutable [active workspace](Self::active_workspace_ref).
    pub fn active_workspace_mut(&mut self) -> &mut Workspace {
        &mut self.workspaces[self.active_workspace]
    }

    /// Whether the currently attached session is an auto-managed ephemeral session.
    pub fn is_ephemeral_session(&self) -> bool {
        self.session_name
            .as_deref()
            .is_some_and(is_ephemeral_session_name)
    }

    /// What should happen to this session when the client stops showing it — switching away, or
    /// leaving altogether.
    ///
    /// This is the single answer to "is this session disposable", asked once so the switch path,
    /// the exit path, and the leave prompt cannot drift apart on it. Each of them reads the same
    /// verdict and only decides what to *do* about it.
    pub fn disposition(&self) -> SessionDisposition {
        // Anything we do not solely own is somebody else's to close: a named session, one another
        // client is sharing, one we do not lead, or a read-only attachment.
        if !self.solely_owns_temporary_server() {
            return SessionDisposition::Keep;
        }
        if self.auto_created && !self.engaged {
            // Created for the user, never used: closing it loses nothing, and keeping it is what
            // made "temporary" sessions accumulate.
            return SessionDisposition::Discard;
        }
        if self.any_pane_live() {
            SessionDisposition::AskBeforeClosing
        } else {
            // Worked in once, but nothing is running any more. There is no work to lose and no
            // name to come back by, so it needs no ceremony — but nothing is gained by closing it
            // either, and its server self-reaps once no client is attached.
            SessionDisposition::Keep
        }
    }

    pub fn is_guest_session(&self) -> bool {
        self.session_name
            .as_deref()
            .is_some_and(crate::session::naming::is_shared_target)
            || self
                .shared
                .as_ref()
                .is_some_and(SharedSessionState::is_guest)
    }

    /// Whether this client alone owns this session's disposable server: a temporary session it
    /// leads, that nobody else is attached to, and that it may write to. Only then is closing the
    /// server this client's call at all — the question of *whether* it should is
    /// [`Self::disposition`].
    pub fn solely_owns_temporary_server(&self) -> bool {
        self.is_ephemeral_session()
            && !self.is_guest_session()
            && self.is_controller()
            && self.attached_client_count() == 1
            && self.shared.as_ref().is_none_or(|shared| !shared.read_only)
    }

    pub fn any_pane_live(&self) -> bool {
        self.workspaces
            .iter()
            .flat_map(|workspace| workspace.panes.iter())
            .any(|pane| !pane.closing && pane.terminal.is_running())
    }

    /// Whether this client may mutate the shared layout: always true when purely local (no shared
    /// session), otherwise true only while it holds the layout-control lease.
    /// The desktop window this client draws, when it owns workspaces apart from the main view.
    pub fn own_window(&self) -> Option<crate::layout::shared::WindowToken> {
        self.shared.as_ref().and_then(|shared| shared.window)
    }

    pub fn is_controller(&self) -> bool {
        self.shared
            .as_ref()
            .is_none_or(SharedSessionState::is_controller)
    }

    /// The number of clients attached to the shared session (1 when local/unshared).
    pub fn attached_client_count(&self) -> u32 {
        self.shared
            .as_ref()
            .map_or(1, |shared| shared.clients.len().max(1) as u32)
    }

    pub(crate) fn clear_pending_pane_input(&mut self) {
        for pane in self
            .workspaces
            .iter_mut()
            .flat_map(|workspace| &mut workspace.panes)
        {
            pane.terminal.pending_paste_queue.reset();
            pane.terminal.clear_held_keys();
        }
    }

    pub fn pane_input_block_reason(&self) -> Option<&'static str> {
        let shared = self.shared.as_ref()?;
        if shared.read_only {
            Some("This session is read-only")
        } else if shared.input_locked && !shared.is_controller() {
            Some("Input locked to the controller")
        } else {
            None
        }
    }

    /// The canonical pane canvas the controller publishes, if this client is a follower that
    /// should letterbox to it. `None` for the controller or a local session (renders to its own
    /// viewport).
    pub fn follower_canonical_canvas(&self) -> Option<(u16, u16)> {
        let shared = self.shared.as_ref()?;
        if shared.is_controller() {
            return None;
        }
        shared.canonical_canvas
    }
}

impl Default for Attachment {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temporary session this client solely owns, in whatever state the test needs.
    fn temporary(auto_created: bool, engaged: bool) -> Attachment {
        let mut attachment = Attachment::new();
        attachment.session_name = Some("eph-1".to_string());
        attachment.auto_created = auto_created;
        attachment.engaged = engaged;
        attachment
    }

    /// The three call sites that used to ask their own version of "is this disposable" now read one
    /// verdict, so these cases pin the whole model rather than one path through it.
    #[test]
    fn a_named_session_is_never_ours_to_close() {
        let mut named = temporary(true, false);
        named.session_name = Some("dev".to_string());
        assert_eq!(named.disposition(), SessionDisposition::Keep);
    }

    #[test]
    fn an_untouched_startup_session_is_discarded_without_asking() {
        assert_eq!(
            temporary(true, false).disposition(),
            SessionDisposition::Discard
        );
    }

    /// Worked in, but nothing is running: there is no work to lose, so it needs no prompt — and
    /// nothing is gained by closing it either.
    #[test]
    fn a_used_session_with_nothing_running_is_left_alone() {
        assert_eq!(
            temporary(true, true).disposition(),
            SessionDisposition::Keep
        );
    }

    /// A session the user explicitly asked for is theirs even before they touch it: it was never
    /// the client's to invent, so it is never the client's to quietly discard.
    #[test]
    fn a_user_created_temporary_session_is_not_discarded_untouched() {
        assert_ne!(
            temporary(false, false).disposition(),
            SessionDisposition::Discard
        );
    }

    /// Sharing changes the answer regardless of everything else: another client is attached, so
    /// closing the server would take the session out from under them.
    #[test]
    fn a_shared_session_is_never_closed_by_this_client() {
        let mut shared_session = temporary(true, false);
        let mut shared = SharedSessionState::new(1);
        shared.controller = Some(1);
        shared.clients = vec![
            crate::session::protocol::ClientInfo {
                id: 1,
                label: "me".to_string(),
                read_only: false,
                requesting_control: false,
                parked: false,
                role: None,
                user: None,
            },
            crate::session::protocol::ClientInfo {
                id: 2,
                label: "them".to_string(),
                read_only: false,
                requesting_control: false,
                parked: false,
                role: None,
                user: None,
            },
        ];
        shared_session.shared = Some(shared);
        assert_eq!(shared_session.disposition(), SessionDisposition::Keep);
    }

    #[test]
    fn disconnect_clears_what_other_clients_were_doing() {
        let mut attachment = Attachment::new();
        let mut pane = crate::state::Pane::new(4, 100, tui_lipan::FloatRect::default());
        pane.terminal.borrowed = Some(crate::pane::BorrowedGrid {
            by: "Phone".into(),
            cols: 52,
            rows: 38,
        });
        attachment.workspaces[0].panes = vec![pane];
        attachment.remote_drag = Some(crate::layout::shared::RemoteDrag {
            pane_id: 4,
            rect: crate::layout::shared::FracRect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
        });
        attachment.remote_drag_snap.set(Some(4));

        attachment.mark_disconnected();

        assert_eq!(attachment.remote_drag, None);
        assert_eq!(attachment.remote_drag_snap.get(), None);
        assert_eq!(attachment.workspaces[0].panes[0].terminal.borrowed, None);
    }
}
