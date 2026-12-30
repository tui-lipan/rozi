use serde::{Deserialize, Serialize};

use crate::layout::shared::{ClientId, SharedLayout};
use crate::pane::id::PaneId;
use crate::runtime_metrics::ServerRuntimeMetrics;
use crate::session::origin::SessionOrigin;
use crate::session::protocol::pane_runtime::{
    PaneFit, PaneMeta, PaneRuntimeState, PublishedRow, RowKey, WirePalette,
};

/// A cell size as the wire carries it. Zero in either dimension means the sender had none.
pub fn wire_cell(width: u16, height: u16) -> Option<tui_lipan::TerminalCellSize> {
    (width > 0 && height > 0).then(|| tui_lipan::TerminalCellSize::new(width, height))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct ClientInfo {
    pub id: ClientId,
    pub label: String,
    pub read_only: bool,
    /// True while this client has an outstanding request for the layout-control lease that the
    /// controller has not yet granted or declined. Broadcast in the roster so every client can badge
    /// the pending request; cleared when control moves to it or the controller declines.
    #[serde(default)]
    pub requesting_control: bool,
    /// True while this client holds the session open in the background rather than displaying it.
    /// A parked client is still attached — its screens stay live and switching back is instant —
    /// but it is not an occupant: it never holds the layout-control lease and is skipped when the
    /// lease has to move, so a background connection cannot push the next client into follower
    /// mode. Broadcast in the roster so the clients view can say which clients are only parked.
    #[serde(default)]
    pub parked: bool,
    /// What this client may do, as the server enforces it. `read_only` is `role == Viewer`.
    /// Absent from a server without [`super::Capability::SessionSharing`].
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "super::access::deserialize_optional_role"
    )]
    pub role: Option<super::SessionRole>,
    /// The operating-system account of a client that is not the session owner's, as the server
    /// authenticated it. `None` for the owner's own clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ClientMessage {
    Attach {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<super::Capabilities>,
        session: String,
        /// Client's maximum supported protocol version.
        protocol_version: u32,
        /// Client's minimum supported protocol version.
        #[serde(default)]
        min_protocol_version: u32,
        label: String,
        read_only: bool,
        /// Whether this client can open paths the session's children write.
        ///
        /// A child may hand the terminal a frame by naming a file instead of pasting megabytes of
        /// pixels into the byte stream, but only a client on the server's own machine can go and
        /// read it. Attaching over SSH says so here, and the server stops offering that route.
        /// Absent on a peer that predates the field, where refusing is the safe reading.
        #[serde(default)]
        shares_filesystem: bool,
        /// One-time identity proof for a server this client just spawned. Ordinary attaches omit
        /// it; when present, a same-name server with a different startup nonce must reject attach.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_server_nonce: Option<String>,
        /// Claim the client slot a departing client reserved with
        /// [`ClientMessage::PrepareHandoff`]: its layout-control lease and parked state pass to this
        /// connection. A token the server does not hold - expired, spent, or never issued - is
        /// ignored and the attach proceeds as an ordinary one. Sent only to a server that
        /// negotiated [`super::Capability::ClientHandoff`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff_token: Option<String>,
        /// The desktop window this connection draws, which arranges the workspaces the shared
        /// layout gives that window. Sent only to a server that negotiated
        /// [`super::Capability::WindowWorkspaces`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<crate::layout::shared::WindowToken>,
    },
    /// Record the provenance that supplied this session's initial panes. Sent only after the seed
    /// requests have been queued successfully.
    SetSessionOrigin {
        origin: SessionOrigin,
    },
    /// Headless control: run one [`crate::control::ControlCommand`] against this session and
    /// answer with its [`crate::control::ControlResponse`].
    ///
    /// Like [`Self::Query`] and unlike [`Self::Attach`], the connection is never registered as a
    /// client: no client id, no roster entry, no layout lease, no replay seeding, and the server
    /// closes it once the reply has flushed. That is the whole point — a script inspecting or
    /// driving a detached session must not make the session look occupied, and must not pay for a
    /// full attach to type one line into a pane.
    ///
    /// Only the subset of commands a session server can answer on its own is accepted; the rest
    /// belong to a UI process and are refused by name (see
    /// [`crate::session::server::session_control_unsupported`]).
    SessionControl {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<super::Capabilities>,
        session: String,
        /// Client's maximum supported protocol version.
        protocol_version: u32,
        /// Client's minimum supported protocol version.
        #[serde(default)]
        min_protocol_version: u32,
        request: crate::control::ControlRequest,
    },
    /// Picker probe: report session status without registering the connection as a client and
    /// without any replay seeding. Cheap enough to run against many sockets concurrently.
    Query {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<super::Capabilities>,
        session: String,
        /// Client's maximum supported protocol version.
        protocol_version: u32,
        /// Client's minimum supported protocol version.
        #[serde(default)]
        min_protocol_version: u32,
    },
    SpawnPane {
        /// Required for shared panes; forbidden for owner-local panes.
        placement: Option<SpawnPlacementCommit>,
        pane_id: PaneId,
        /// Owner-scoped transient pane. Local panes may reuse another client's pane id, are
        /// operable by their owner without the layout lease, and die with that client.
        local: bool,
        generation: u64,
        launch: Option<crate::pane::launch::PaneLaunch>,
        cwd: Option<String>,
        cols: u16,
        rows: u16,
        keep_open: bool,
        env: Vec<(String, String)>,
        title: Option<String>,
        /// Terminal color palette seeded onto the server screen *before* the PTY spawns, so the
        /// child's startup OSC 4/10/11 color queries are answered with the theme palette rather
        /// than the screen default. Sending it out-of-band via `SetPalette` races the child's
        /// query, so it must ride along with the spawn request.
        palette: WirePalette,
        /// Resolved interactive-shell argv (non-empty; program then fixed args), resolved
        /// client-side via `platform::command::resolve_interactive_shell` against the live
        /// config. Used verbatim when `launch` is `None`; also used to `exec` into after a shell
        /// command or direct process completes when `keep_open` is set (see [`ServerPane`] docs).
        shell: Vec<String>,
        /// Resolved command-runner argv (non-empty; program then fixed args), resolved
        /// client-side via `platform::command::resolve_command_shell`. Only used for
        /// [`PaneLaunch::Shell`](crate::pane::launch::PaneLaunch::Shell).
        command_shell: Vec<String>,
        /// Host cell size in pixels, so the PTY reports pixel dimensions a child that draws
        /// images can use. Zero (the pre-17 default) leaves the PTY's own default in place.
        #[serde(default)]
        cell_width: u16,
        /// See `cell_width`.
        #[serde(default)]
        cell_height: u16,
        /// The part of `env` the pane asked for itself, such as a filename passed to its command,
        /// as opposed to what the client adds from its own environment. A server uses only this
        /// for a guest's pane, which runs in the owner's environment. Absent from older clients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spawn_env: Option<Vec<(String, String)>>,
        /// A conversation to reopen in the new pane in place of its launch. The server runs the
        /// resume command its own agent definitions give. Sent only to a server with
        /// [`super::Capability::SpawnAgentResume`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_resume: Option<SpawnAgentResume>,
    },
    /// Borrow a shared pane's grid: run its program at `cols` by `rows` until the client releases
    /// it, leaves, or someone else types in the pane. Placement in the layout does not change.
    /// Clients negotiating linked-workspaces may fit multiple panes. For other clients,
    /// fitting another pane releases the previous one.
    /// Answered by [`ServerMessage::PaneFitChanged`], or [`ServerMessage::Error`] when refused.
    FitPane {
        pane_id: PaneId,
        generation: u64,
        cols: u16,
        rows: u16,
        /// The borrowing client's cell in pixels, or zero to keep the pane's.
        #[serde(default)]
        cell_width: u16,
        #[serde(default)]
        cell_height: u16,
    },
    /// Give a borrowed pane its own size back: from the client that borrows it, or from any client
    /// that may hold layout control.
    ReleasePaneFit {
        pane_id: PaneId,
        generation: u64,
    },
    Resize {
        pane_id: PaneId,
        /// Address the owner-local namespace when true; the shared session namespace when false.
        local: bool,
        generation: u64,
        cols: u16,
        rows: u16,
        /// Host cell width in pixels, from the controller. Zero (the pre-17 default) means the
        /// client did not report one; the server keeps whatever the PTY already had.
        #[serde(default)]
        cell_width: u16,
        /// Host cell height in pixels. See `cell_width`.
        #[serde(default)]
        cell_height: u16,
    },
    Kill {
        pane_id: PaneId,
        local: bool,
        generation: u64,
    },
    SetPalette {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        palette: WirePalette,
    },
    ConfigurePane {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        palette: Option<WirePalette>,
        title: Option<String>,
        cwd: Option<String>,
    },
    SetPaneLogging {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        enabled: bool,
    },
    SetPaneStatus {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        status: Option<String>,
        reason: Option<String>,
    },
    ReportAgent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response: Option<crate::control::AgentResponsePayload>,
        request_id: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        agent: Option<String>,
        integration: String,
        state: Option<super::AgentState>,
        reason: Option<String>,
        native_session: Option<String>,
        unless_quiet: Option<super::AgentState>,
        ended: bool,
        seq: u64,
    },
    /// Name the conversation `agent` is in, for the pane, without claiming the pane's state: screen
    /// detection keeps reading it. Answered by [`ServerMessage::AgentReportResult`] with the same
    /// `request_id`.
    ReportAgentSession {
        request_id: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        agent: String,
        native_session: String,
    },
    /// Run one session-owned [`crate::control::ControlCommand`] on behalf of this attached
    /// client, answered by [`ServerMessage::AttachedControlResult`] with the same `request_id`.
    ///
    /// The attached counterpart of [`Self::SessionControl`]: the connection stays open and the
    /// answer may arrive after unrelated traffic, so the client matches it by `request_id`. Only
    /// the commands a UI has no way to serve itself are accepted (see
    /// [`crate::session::server::attached_control_refusal`]).
    AttachedControl {
        request_id: u64,
        request: crate::control::ControlRequest,
    },
    /// The caller of an [`Self::AttachedControl`] has gone, so stop the action call it started. The
    /// call still answers `request_id`.
    CancelAttachedControl {
        request_id: u64,
    },
    /// This client's answer to a [`ServerMessage::RelayedControl`], carrying its `relay_id`.
    RelayedControlResult {
        relay_id: u64,
        response: crate::control::ControlResponse,
    },
    /// Replace one publisher's rows in the pane, leaving every other publisher's alone. An empty
    /// list withdraws them; once no agent publisher has rows, the pane falls back to screen
    /// detection.
    ReportPaneRows {
        #[serde(default)]
        epoch: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        responses: Vec<crate::control::PublishedAgentResponse>,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        publisher: String,
        kind: super::PublisherKind,
        rows: Vec<PublishedRow>,
    },
    /// Re-read the agent definitions this session detects with.
    ///
    /// Carries no payload: the server loads its own config, which is the same file the client
    /// resolved (`--config` propagates to `--server`) and, over `--remote`, is correctly the
    /// *remote* host's - where the processes being detected actually run. Accepted only from the
    /// controller, since `detected_agent` is one shared answer for every attached client rather
    /// than a per-client view. Sent after a config reload; a session that never reloads gets its
    /// definitions from the same load at startup.
    ReloadAgents,
    /// Reload the server's spawn policy and capacity for future panes.
    ReloadSpawnPolicy,
    /// Controller-only: re-read the host config for its agent sleep policy. No client payload.
    ReloadSleepPolicy,
    /// Commit a new shared layout. Accepted only from the controller and only when `base_rev`
    /// equals the server's current revision; otherwise the server replies [`ServerMessage::LayoutRejected`].
    CommitLayout {
        base_rev: u64,
        layout: SharedLayout,
        /// Committed in the middle of a pointer gesture (a split drag, a mouse resize, or a floating
        /// pane move). Relayed on [`ServerMessage::LayoutCommitted`] so followers apply it directly.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        live: bool,
    },
    /// Take workspace `index` from `from`, the desktop window that holds it now (`None` is the main
    /// view), into what this client arranges: its own window, or the main view for the lease
    /// holder. Sent when a workspace tab is dragged from one window and dropped on another. The
    /// server refuses it, quietly, once `index` is no longer `from`'s.
    ClaimWorkspace {
        index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<crate::layout::shared::WindowToken>,
    },
    /// Controller-only: a tiled pane is lifted out of the tiling and is currently at `rect`.
    ///
    /// Transient presence state, relayed rather than recorded: it carries no revision, is never
    /// merged into the shared layout, and the server keeps none of it. Sent continuously for the
    /// length of the gesture, so a follower can lift the same pane instead of watching the tiles
    /// behind it reflow around a pane that never moved.
    DragUpdate {
        pane_id: PaneId,
        /// Fractions of the controller's canonical canvas, matching `SharedPane::rect`.
        rect: crate::layout::shared::FracRect,
    },
    /// Controller-only: the tiled drag is over.
    ///
    /// The controller commits the resulting layout *before* sending this, and both ride the same
    /// ordered stream, so every follower has applied the authoritative tree by the time it stops
    /// lifting the pane. Reversing the two would drop the pane back into its old slot for a frame.
    DragEnd,
    /// Request the layout-control lease. The server grants immediately when there is no controller
    /// or takeover is enabled; otherwise it flags this client as requesting and notifies the
    /// controller (see [`ServerMessage::ControlRequested`]).
    RequestControl,
    /// Controller-only: allow or forbid writable followers from taking the lease immediately when
    /// they send [`ClientMessage::RequestControl`].
    SetControlTakeover {
        allowed: bool,
    },
    /// Declare whether this client is parked: still attached, with its screens kept live, but not
    /// displaying or driving the session. Parking releases the layout-control lease if this client
    /// held it and excludes it from promotion, so a client keeping several sessions open in the
    /// background does not make each of them look occupied to the next client that attaches.
    /// Unparking asks for the lease back, which the server auto-grants when nobody holds it.
    SetParked {
        parked: bool,
    },
    /// Controller-only: grant the lease to `to`, which also clears `to`'s pending request.
    GrantControl {
        to: ClientId,
    },
    /// Controller-only: reject `to`'s pending control request, clearing its flag and notifying it
    /// (see [`ServerMessage::ControlDeclined`]).
    DeclineControl {
        to: ClientId,
    },
    /// Controller-only: remove `target` from the session. The server sends the
    /// target an [`ServerMessage::Error`] carrying [`super::constants::EVICTED_ERROR_CODE`] and then closes its
    /// connection; the session itself and every other client keep running.
    EvictClient {
        target: ClientId,
    },
    /// Reserve this client's slot for the process that replaces it, such as the same client
    /// relaunched on a newer build. The server answers [`ServerMessage::HandoffPrepared`] with a
    /// one-time token and how long it grants. The reservation is inert: the client leaving without
    /// committing it discards it, so a relaunch abandoned at this point changes nothing.
    PrepareHandoff {
        request_id: u64,
        /// How long, once this client has left, its replacement may take to claim the slot. The
        /// server grants up to its own limit and says what it granted; zero asks for its default.
        #[serde(default)]
        hold_ms: u64,
    },
    /// Commit the reservation `token` names; answered by [`ServerMessage::HandoffCommitted`]. A
    /// committed reservation is ready, but still holds nothing: a connection lost now is an
    /// ordinary departure. Only [`Self::DepartForHandoff`] makes this client's departure hold its
    /// slot.
    CommitHandoff {
        request_id: u64,
        token: String,
    },
    /// The last thing a client being replaced says before its connection ends: hold the slot
    /// `token` reserves, committed, for the replacement. From then on the client is in transit
    /// until an attach presents the token or the reservation expires: the layout-control lease is
    /// not handed on, and an ephemeral session does not count the gap as having no client. Not
    /// answered: the client has already let go. One that never arrives leaves an ordinary
    /// departure, and the replacement attaches without the held place.
    DepartForHandoff {
        token: String,
    },
    /// Discard the reservation `token` names, whichever connection made it: the relaunch it was for
    /// failed and the client stays. The token is the authority, so a client that had to reconnect
    /// can still take back what it reserved. Answered by [`ServerMessage::HandoffAborted`] once no
    /// reservation for the token remains.
    AbortHandoff {
        request_id: u64,
        token: String,
    },
    SetInputLock {
        locked: bool,
    },
    /// Heartbeat reply to a [`ServerMessage::Ping`].
    Pong {
        seq: u64,
    },
    /// Input from a linked view. A replacement program in a kept-open pane
    /// can have the same generation, so each chunk also names the launch.
    LinkedInput {
        pane_id: PaneId,
        generation: u64,
        launch: u64,
        bytes: Vec<u8>,
        latency_sensitive: bool,
    },
    /// Pane input that also asks for [`ServerMessage::InputMarked`] with the same `token`.
    ///
    /// The server writes the bytes and queues the answer in one step, before it looks at the pane's
    /// output again. Everything the pane forwarded before the answer was produced before this input
    /// reached it, and everything after may be the input's own response - which is how a UI tells a
    /// program's answer from what was already on screen. A separate mark frame could not say this:
    /// the server may drain the answer to the input between reading the two.
    MarkedInput {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        bytes: Vec<u8>,
        token: u64,
    },
    /// Synthetic mouse gesture encoded on the session server against its parser state, answered by
    /// [`ServerMessage::SendMouseResult`] with the same `request_id`. When `mark` is true, the
    /// server advances the pane's coalesce epoch before writing so the reply also acts as the
    /// stream barrier for a pane wait.
    SendMouse {
        request_id: u64,
        pane_id: PaneId,
        local: bool,
        generation: u64,
        action: crate::control::MouseAction,
        #[serde(default)]
        mark: bool,
    },
    /// Drag-and-drop escape codes (OSC 72) for a pane's program, from the client running the drag
    /// over it. Sending them makes this client the one the pane's answers go to, as
    /// [`ServerMessage::PaneDragAndDrop`], until the drag is over.
    DragAndDrop {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        escape_codes: String,
    },
    /// Upload a regular file and paste its server-side path into a fixed pane generation.
    Attachment {
        transfer_id: u64,
        operation: AttachmentOperation,
    },
    Rename {
        name: String,
    },
    /// List one directory **on the server's host** for the sidebar file tree.
    ///
    /// Answered by [`ServerMessage::DirectoryListing`].
    ListDirectory {
        path: String,
        /// Include dotfiles. Mirrors `[sidebar] tree.show_hidden` on the client.
        show_hidden: bool,
    },
    /// Scan a repository **on the server's host** for changed paths.
    ///
    /// Answered by [`ServerMessage::ChangeListing`]. Backs the file tree's `Changes` projection,
    /// which cannot use local git discovery when the files live on another machine.
    ListChanges {
        root: String,
    },
    ReadGitDiff {
        request_id: u64,
        root: String,
        path: String,
        /// Unchanged lines to send around each change instead of Git's three, so a viewer can show
        /// more of the file. The usual ones come back if the patch would be too large with them.
        /// Needs [`super::Capability::GitDiffContext`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<u32>,
    },
    /// Run Git worktree operations on this session server's host.
    Worktree {
        request_id: u64,
        request: WorktreeRequest,
    },
    /// Ask for an immediate server-owned resource sample.
    RequestRuntimeMetrics,
    /// Request a full VT replay for a single shared pane after a binary history snapshot fails to
    /// reassemble, decode, or apply (avoids disconnecting and reconnecting the whole session).
    RequestPaneReplay {
        pane_id: PaneId,
        generation: u64,
    },
    Detach,
    /// Delete the session: end its panes and discard its snapshot and deployments.
    Shutdown,
    /// End the session's panes and discard its snapshot, leaving its deployments for whatever
    /// starts under this name next.
    ShutdownForRestart,
    /// Stop the session with a final snapshot and keep deployments for the replacement.
    ShutdownForUpgrade,
    /// One row update from a `publish` stream the session server holds, on the connection that
    /// opened it with [`ClientMessage::SessionControl`]. The stream already names its pane,
    /// generation, and publisher, so the update carries only what changed.
    PublishRows {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        responses: Vec<crate::control::PublishedAgentResponse>,
        #[serde(default)]
        rows: Vec<PublishedRow>,
    },
    /// Ask the publisher of `row`, a stream the session server holds, to bring it on screen.
    ActivatePublishedRow {
        pane_id: PaneId,
        generation: u64,
        row: RowKey,
    },
    /// Mark finished runs of an agent as looked at, up to `runs` noticed runs when given,
    /// otherwise all noticed runs finished so far. Monotonic and capped at the agent's current
    /// noticed count. Sent only to a server that negotiated [`super::Capability::AgentSeen`].
    MarkAgentSeen {
        reference: super::AgentRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runs: Option<u64>,
    },
    /// Whether the person is at this client. Sent when its focus changes, and about once a second
    /// while they do something in it.
    ReportPresence {
        /// `None` for a terminal that has not told whether it has focus.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focused: Option<bool>,
        /// How long ago they last did something in it.
        idle_ms: u64,
        /// The agents that wait for an answer, or failed, in a pane they just used.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        looked_at: Vec<super::AgentRef>,
    },
    /// Any `type` this build does not know: a request from a newer peer that skipped the send gate.
    ///
    /// Decoded so the connection survives, answered with
    /// [`super::UNSUPPORTED_MESSAGE_ERROR_CODE`], and never sent.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WorktreeRequest {
    Branches {
        cwd: String,
    },
    /// Read-only provider status, on a separate worker from checkout operations.
    Status {
        cwd: String,
        refresh: bool,
    },
    List {
        cwd: String,
    },
    Preview {
        cwd: String,
        branch: String,
    },
    Create {
        cwd: String,
        branch: String,
        base: String,
        /// Absent for a server-generated sibling path. Remote clients never interpret this path.
        path: Option<String>,
    },
    /// Advisory only. Removal always checks the checkout again.
    CheckRemove {
        cwd: String,
        path: String,
        /// Allow ignored files only. Git still checks for local changes unless forced.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_ignored: bool,
    },
    Remove {
        cwd: String,
        path: String,
        /// Allow ignored files only. Git still checks for local changes unless forced.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_ignored: bool,
        force: bool,
        /// Lift a lock whose owning process is gone first. The server checks that itself.
        unlock_stale: bool,
        /// Which copies of the checkout's branch to delete afterwards, when merged.
        delete_branch: crate::git::worktrees::BranchDeletion,
    },
    /// Lift a linked checkout's Git lock.
    Unlock {
        cwd: String,
        path: String,
    },
    /// Add a top-level directory of the repository to its `.git/info/exclude`.
    Exclude {
        cwd: String,
        directory: String,
    },
    /// A value from a newer peer this build does not know. Never sent.
    #[serde(other)]
    Unknown,
}

/// A session that records a checkout as its origin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct WorktreeSession {
    pub name: String,
    /// Its server is running. Otherwise it is a snapshot that can be restored.
    #[serde(default)]
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WorktreeResult {
    Branches {
        branches: Vec<crate::git::worktrees::WorktreeBranch>,
    },
    Statuses {
        statuses: crate::git::pull_requests::WorktreeStatuses,
    },
    Listed {
        worktrees: Vec<crate::git::worktrees::WorktreeInfo>,
        /// Sessions on the host that record each listed checkout (by its listed path) as their
        /// origin. Checked on the host, so a client need not discover sessions to show them.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        sessions: std::collections::BTreeMap<String, Vec<WorktreeSession>>,
    },
    Previewed {
        path: String,
        /// The repository's top-level directory this path would add, when Git does not ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unignored: Option<String>,
    },
    Created {
        worktree: crate::git::worktrees::WorktreeInfo,
        /// As for [`Self::Previewed`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unignored: Option<String>,
    },
    RemovalChecked {
        /// What would require explicit force confirmation, if anything.
        warning: Option<String>,
    },
    Removed {
        path: String,
        /// What became of each branch copy the request asked to delete.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        branches: Vec<crate::git::worktrees::BranchOutcome>,
    },
    Unlocked {
        path: String,
    },
    Excluded {
        directory: String,
    },
    Failed {
        message: String,
    },
    /// A value from a newer peer this build does not know. Never sent.
    #[serde(other)]
    Unknown,
}

/// One child entry in a [`ServerMessage::DirectoryListing`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct WireDirEntry {
    /// Name relative to the listed directory, never a path.
    pub name: String,
    pub is_dir: bool,
    #[serde(default)]
    pub is_symlink: bool,
    /// Where a symlink points, spelled the way the link itself spells it, so the tree can show
    /// `link → target` for a file it cannot read from this side of the connection. `None` for
    /// everything that is not a link, and for a link the server could not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<String>,
    /// Whether the server's ignore rules exclude this entry.
    #[serde(default)]
    pub ignored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_staged: Option<WireChangeState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_unstaged: Option<WireChangeState>,
}

/// Serde-stable mirror of the framework's git change states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum WireChangeState {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
    /// A value from a newer peer this build does not know. Never sent.
    #[serde(other)]
    Unknown,
}

/// One changed path in a [`ServerMessage::ChangeListing`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct WireChange {
    /// Path relative to the scanned root.
    pub path: String,
    pub state: WireChangeState,
    #[serde(default)]
    pub staged: bool,
}

/// Raw unified Git patches, kept separate so the index and working tree cannot cancel out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct GitDiffPatches {
    pub staged: String,
    pub unstaged: String,
    pub untracked: String,
}

/// Why a pane was fitted to a client or got its own size back. Carried by
/// [`ServerMessage::PaneFitChanged`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum PaneFitReason {
    /// A client borrowed the pane, or changed the size it borrowed.
    Fitted,
    /// The holder gave the pane back.
    Released,
    /// The holder disconnected.
    HolderLeft,
    /// Someone else typed into the pane.
    Input,
    /// Someone who may arrange the session asked for the size back.
    Restored,
    /// The holder may no longer type into the pane.
    Permission,
    /// The pane's program exited.
    Exited,
    /// A value from a newer peer this build does not know. Never sent.
    #[serde(other)]
    Unknown,
}

/// Why the layout-control lease moved. Carried by [`ServerMessage::ControllerChanged`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ControllerChangeReason {
    /// The controller detached or dropped cleanly.
    Released,
    /// The controller missed heartbeats and was disconnected.
    Expired,
    /// The lease was granted: the first attacher, promotion of the oldest survivor, a controller's
    /// explicit grant, or an auto-grant to a requester when no controller held the lease.
    Granted,
    /// A value from a newer peer this build does not know. Never sent.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ServerMessage {
    /// Sent before a new pane's layout or output, including to the spawning client.
    PaneMetadata {
        local: bool,
        meta: super::PaneMeta,
        cell_width: u16,
        cell_height: u16,
    },
    /// Acknowledges one upload step. The final acknowledgement follows path insertion.
    AttachmentAck {
        transfer_id: u64,
        error: Option<String>,
    },
    Error {
        code: String,
        message: String,
        /// Who refused, on a `protocol-mismatch`: the release and generation window of the server.
        /// Every build from generation 52 on sends it, so a refusal without it comes from an older
        /// server. A client uses it to tell an older server, which an upgrade replaces, from a
        /// newer one, which this build must not replace.
        #[serde(default, flatten, skip_serializing_if = "Option::is_none")]
        peer: Option<PeerRelease>,
    },
    Attached {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<super::Capabilities>,
        session_instance: super::SessionInstanceId,
        /// Server's maximum supported protocol version.
        protocol_version: u32,
        /// Negotiated wire generation for this connection.
        #[serde(default)]
        effective_protocol: u32,
        /// Server's minimum supported protocol version, so a client can tell whether another build
        /// could attach to this same server. Absent from a server that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol_min: Option<u32>,
        session: String,
        client_id: ClientId,
        panes: Vec<PaneMeta>,
        layout_rev: u64,
        layout: Option<SharedLayout>,
        controller: Option<ClientId>,
        clients: Vec<ClientInfo>,
        input_locked: bool,
        #[serde(default)]
        allow_takeover: bool,
        origin: SessionOrigin,
        /// The server's release (`CARGO_PKG_VERSION`), so a client can name what a session runs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rozi_version: Option<String>,
        /// Whether the attach's `handoff_token` claimed a reserved slot. Present only when the
        /// attach presented one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff_claimed: Option<bool>,
    },
    /// Retained inbox delivered immediately after attach, before live notification events.
    SessionNotifications {
        session_instance: super::SessionInstanceId,
        session: String,
        notifications: Vec<crate::control::SessionNotification>,
    },
    /// The deployed actions a client can offer in its palette, sent on attach and when they change.
    SessionActions {
        actions: Vec<crate::control::PaletteAction>,
    },
    /// Reply to a [`ClientMessage::Query`] probe.
    SessionInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<super::Capabilities>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        agents: Vec<super::AgentSummary>,
        /// Present only when [`super::PROJECT_SUMMARIES`] was negotiated.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        projects: Vec<super::ProjectSummary>,
        /// How long ago the person last did something in a client of this session that has focus.
        /// Missing when none has, and unless [`super::Capability::Presence`] was negotiated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person_idle_ms: Option<u64>,
        /// The agents someone looked at since they began to wait or failed. Gated as
        /// `person_idle_ms` is.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        looked_at: Vec<super::AgentRef>,
        session: String,
        panes: usize,
        clients: u32,
        has_layout: bool,
        /// Negotiated wire generation for this probe.
        #[serde(default)]
        effective_protocol: u32,
        origin: SessionOrigin,
        /// The answering server's [`super::SessionInstanceId`]. A pane finds its own server by it
        /// when it has no UI to ask: a session name can be reused or renamed, an instance cannot.
        /// Missing on servers that predate it, which a caller must treat as "not mine".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance: Option<super::SessionInstanceId>,
        /// The server's release (`CARGO_PKG_VERSION`). See [`ServerMessage::Attached`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rozi_version: Option<String>,
        /// The server's terminal engine. Older servers can report a different engine.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_engine: Option<String>,
    },
    /// Reply to a [`ClientMessage::SessionControl`] request.
    ///
    /// The payload is the same `{ok, data, error}` document the UI control endpoint returns, so a
    /// script reads one response shape whether it reached a running UI or a detached session.
    SessionControlResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<super::Capabilities>,
        /// Negotiated wire generation for this request.
        #[serde(default)]
        effective_protocol: u32,
        response: crate::control::ControlResponse,
    },
    /// Acknowledges an integration report sent over an attached client connection.
    AgentReportResult {
        request_id: u64,
        response: crate::control::ControlResponse,
    },
    /// Reply to a [`ClientMessage::AttachedControl`] request, carrying its `request_id`.
    AttachedControlResult {
        request_id: u64,
        response: crate::control::ControlResponse,
    },
    /// A layout write that reached the server from a pane or script while this client holds layout
    /// control. The client runs it as a request on its own control socket and answers with
    /// [`ClientMessage::RelayedControlResult`] carrying `relay_id`.
    ///
    /// Only the layout writes in [`crate::control::ControlCommand::relays_to_controller`] travel
    /// this way, and only to an owner's writable controller. The client checks both again.
    RelayedControl {
        relay_id: u64,
        request: crate::control::ControlRequest,
    },
    /// Reply to a [`ClientMessage::SendMouse`] request, carrying its `request_id`.
    SendMouseResult {
        request_id: u64,
        response: crate::control::ControlResponse,
    },
    SessionOriginSet {
        origin: SessionOrigin,
    },
    /// A client borrowed a shared pane's grid, changed the size it borrows, or gave it back. The
    /// size itself follows as [`ServerMessage::Resized`].
    PaneFitChanged {
        pane_id: PaneId,
        generation: u64,
        fit: Option<PaneFit>,
        reason: PaneFitReason,
    },
    Resized {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        cols: u16,
        rows: u16,
        /// The pane's cell size in pixels, as its controller reported it. Every client parses the
        /// pane against it, so an image covers the same cells for a follower whose own cells
        /// differ. Zero when no client has reported one.
        cell_width: u16,
        /// See `cell_width`.
        cell_height: u16,
    },
    /// Discard this client's parsed screen for a shared pane and start a fresh one at the given
    /// geometry. The pane's replay follows, so the client ends up where the server's screen was
    /// when it exported. Sent before every replay: on attach, and when a client that fell behind
    /// had the pane's live output shed.
    PaneReset {
        pane_id: PaneId,
        generation: u64,
        cols: u16,
        rows: u16,
        /// The pane's cell size in pixels. See [`ServerMessage::Resized`]'s `cell_width`.
        cell_width: u16,
        /// See `cell_width`.
        cell_height: u16,
        /// When true, Phase 2 binary scrollback history (`PaneHistorySnapshot`) will follow this
        /// viewport-only reset so search and copy UI know history is still loading.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        history_pending: bool,
    },
    Exited {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        code: i32,
    },
    SpawnResult {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        pid: Option<u32>,
        ok: bool,
        error: Option<String>,
    },
    PaneLoggingChanged {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        enabled: bool,
        path: Option<String>,
        error: Option<String>,
    },
    /// The session's agent requests without their prompts or answers: every live one and the
    /// most recently settled. The whole list each time, sent on attach and whenever it changes.
    AgentRequestsChanged {
        requests: Vec<crate::control::AgentRequestSummary>,
        /// The server's clock when it sent this, in the same Unix milliseconds as the requests'
        /// timestamps, so a client on another machine reckons ages from the server's clock.
        server_now_unix_ms: u64,
    },
    /// Drag-and-drop escape codes (OSC 72) a pane's program wrote, for the client that owns the
    /// pane's drag: the last one to send [`ClientMessage::DragAndDrop`] to it.
    PaneDragAndDrop {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        escape_codes: String,
    },
    /// Authoritative terminal program records. Revision and generation fence stale snapshots;
    /// attach baselines initialize presentation without replaying historical alerts.
    ProgramStatusChanged {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        /// Initial attach baseline, applied without attention or historical notifications.
        initial: bool,
        /// A framework type, opaque to the schema; the golden wire corpus pins its JSON shape.
        #[cfg_attr(feature = "schema-gen", schemars(with = "serde_json::Value"))]
        snapshot: tui_lipan::ProgramStatusSnapshot,
    },
    /// A pane's [`PaneRuntimeState`] changed: broadcast after raw
    /// pane output for the same event, once the server has both processed the bytes into the
    /// screen and re-derived runtime state from them. `generation` guards against a message that
    /// raced a respawn; `state.sequence` guards against out-of-order delivery.
    PaneRuntimeChanged {
        pane_id: PaneId,
        local: bool,
        generation: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        agents: Vec<super::AgentRecord>,
        state: PaneRuntimeState,
    },
    Renamed {
        session: String,
    },
    /// A new layout revision was accepted; broadcast to every client including its author (so the
    /// author confirms its own rev from the echo and all clients see one identical rev sequence).
    LayoutCommitted {
        rev: u64,
        author: ClientId,
        layout: SharedLayout,
        /// The revision is one step of a gesture still under the controller's pointer, so a
        /// follower draws it as is rather than easing toward it - easing toward every step would
        /// leave the follower's panes trailing the pointer for the whole gesture.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        live: bool,
    },
    /// A commit was rejected (stale base rev or non-controller). Sent to the committer only, with
    /// the authoritative layout so the rejection self-heals.
    LayoutRejected {
        current_rev: u64,
        layout: Option<SharedLayout>,
    },
    /// The controller's in-flight tiled drag moved, or ended (`drag: None`).
    ///
    /// Broadcast to every client including its author, like [`Self::LayoutCommitted`], so there is
    /// one relay path rather than a special case; the author recognises `author` as itself and
    /// keeps its own drag session. Nothing on the server survives this message - a client that
    /// misses the trailing `None` clears the drag on the next
    /// [`Self::ControllerChanged`] instead, which every disconnect and lease move already emits.
    DragChanged {
        author: ClientId,
        drag: Option<crate::layout::shared::RemoteDrag>,
    },
    ControllerChanged {
        controller: Option<ClientId>,
        reason: ControllerChangeReason,
    },
    /// Sent only to the current controller when `from` requests the lease. Debounced per requester so
    /// repeated requests cannot spam the controller; the sticky badge lives in the roster instead.
    ControlRequested {
        from: ClientId,
    },
    /// Sent only to a requester whose pending control request the controller declined.
    ControlDeclined,
    /// Reply to [`ClientMessage::PrepareHandoff`]: the token that claims this client's slot, and how
    /// long the slot is held once the client has gone, which may be less than was asked for.
    /// `error` is set, and `token` empty, when the server refused.
    HandoffPrepared {
        request_id: u64,
        #[serde(default)]
        token: String,
        #[serde(default)]
        hold_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Reply to [`ClientMessage::CommitHandoff`]. `error` is set when nothing was committed: the
    /// token is unknown, spent, or expired.
    HandoffCommitted {
        request_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Reply to [`ClientMessage::AbortHandoff`]: no reservation for that token remains, whether it
    /// was just discarded or was already gone.
    HandoffAborted {
        request_id: u64,
    },
    ClientsChanged {
        clients: Vec<ClientInfo>,
        input_locked: bool,
        #[serde(default)]
        allow_takeover: bool,
    },
    Ping {
        seq: u64,
    },
    /// Answer to [`ClientMessage::MarkedInput`].
    InputMarked {
        token: u64,
    },
    /// Reply to [`ClientMessage::ListDirectory`]. `error` is set instead of `entries` when the
    /// server could not read the directory; the client renders it in the tree row.
    DirectoryListing {
        path: String,
        entries: Vec<WireDirEntry>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Reply to [`ClientMessage::ListChanges`]. An empty list with no `error` means a clean tree or
    /// a root that is not a repository.
    ChangeListing {
        root: String,
        changes: Vec<WireChange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    GitDiff {
        request_id: u64,
        patches: GitDiffPatches,
        error: Option<String>,
    },
    /// Reply to [`ClientMessage::Worktree`], matched by request ID after asynchronous execution.
    WorktreeResult {
        request_id: u64,
        result: WorktreeResult,
    },
    /// Server-owned resource sample, requested by a protocol-18 client.
    RuntimeMetrics {
        metrics: Box<ServerRuntimeMetrics>,
    },
    /// A pane recording ended without being stopped: it reached a limit, writing failed, or its
    /// pane exited or closed. Broadcast so a UI can say so; a stopped recording already answered
    /// whoever stopped it.
    RecordingEnded {
        stopped: crate::control::RecordingStopped,
    },
    /// Authoritative session event emitted by the session server.
    SessionEvent {
        event: crate::session::protocol::SessionEvent,
    },
    /// Typed record streamed to a session subscriber.
    SessionSubscribeRecord {
        record: crate::session::protocol::SessionSubscribeRecord,
    },
    /// A row a user activated, for the `publish` stream the session server holds for its
    /// publisher. Written to the publisher as `{"activate": row}`.
    PublishActivation {
        row: String,
    },
    /// Any `type` this build does not know: a message from a newer server that skipped the send
    /// gate. Decoded so the connection survives, logged once, ignored, and never sent.
    #[serde(other)]
    Unknown,
}

impl ClientMessage {
    /// The capability a peer must have negotiated before this message may be sent to it.
    ///
    /// `None` is the baseline of the wire generation: every peer in the window understands it.
    /// The match is exhaustive on purpose. A new variant does not compile until its author decides,
    /// and anything added within a generation needs a [`super::Capability`] (see
    /// `dev/wire-compatibility.md`); the schema classifier rejects a new variant that answers
    /// `None`.
    pub fn required_capability(&self) -> Option<super::Capability> {
        match self {
            ClientMessage::Worktree {
                request:
                    WorktreeRequest::CheckRemove {
                        allow_ignored: true,
                        ..
                    }
                    | WorktreeRequest::Remove {
                        allow_ignored: true,
                        ..
                    },
                ..
            } => Some(super::Capability::WorktreeRemoveIgnored),
            ClientMessage::Worktree {
                request: WorktreeRequest::CheckRemove { .. },
                ..
            } => Some(super::Capability::WorktreeRemovalCheck),
            ClientMessage::Attach { .. }
            | ClientMessage::SetSessionOrigin { .. }
            | ClientMessage::SessionControl { .. }
            | ClientMessage::Query { .. }
            | ClientMessage::SpawnPane { .. }
            | ClientMessage::Resize { .. }
            | ClientMessage::Kill { .. }
            | ClientMessage::SetPalette { .. }
            | ClientMessage::ConfigurePane { .. }
            | ClientMessage::SetPaneLogging { .. }
            | ClientMessage::SetPaneStatus { .. }
            | ClientMessage::ReportAgent { .. }
            | ClientMessage::AttachedControl { .. }
            | ClientMessage::CancelAttachedControl { .. }
            | ClientMessage::ReportPaneRows { .. }
            | ClientMessage::ReloadAgents
            | ClientMessage::ReloadSpawnPolicy
            | ClientMessage::ReloadSleepPolicy
            | ClientMessage::CommitLayout { .. }
            | ClientMessage::DragUpdate { .. }
            | ClientMessage::DragEnd
            | ClientMessage::RequestControl
            | ClientMessage::SetControlTakeover { .. }
            | ClientMessage::SetParked { .. }
            | ClientMessage::GrantControl { .. }
            | ClientMessage::DeclineControl { .. }
            | ClientMessage::EvictClient { .. }
            | ClientMessage::SetInputLock { .. }
            | ClientMessage::Pong { .. }
            | ClientMessage::MarkedInput { .. }
            | ClientMessage::Attachment { .. }
            | ClientMessage::Rename { .. }
            | ClientMessage::ListDirectory { .. }
            | ClientMessage::ListChanges { .. }
            | ClientMessage::Worktree { .. }
            | ClientMessage::Detach
            | ClientMessage::Shutdown
            | ClientMessage::ShutdownForRestart => None,
            ClientMessage::ShutdownForUpgrade => Some(super::Capability::ShutdownForUpgrade),
            ClientMessage::RequestRuntimeMetrics => Some(super::Capability::RuntimeMetrics),
            ClientMessage::RequestPaneReplay { .. } => Some(super::Capability::NativePaneSnapshot1),
            ClientMessage::ReadGitDiff { .. } => Some(super::Capability::GitDiff),
            ClientMessage::PrepareHandoff { .. }
            | ClientMessage::CommitHandoff { .. }
            | ClientMessage::DepartForHandoff { .. }
            | ClientMessage::AbortHandoff { .. } => Some(super::Capability::ClientHandoff),
            ClientMessage::DragAndDrop { .. } => Some(super::Capability::DragAndDrop),
            ClientMessage::PublishRows { .. } | ClientMessage::ActivatePublishedRow { .. } => {
                Some(super::Capability::SessionPublish)
            }
            ClientMessage::MarkAgentSeen { .. } => Some(super::Capability::AgentSeen),
            ClientMessage::ReportPresence { .. } => Some(super::Capability::Presence),
            ClientMessage::ReportAgentSession { .. } => {
                Some(super::Capability::AgentSessionReports)
            }
            ClientMessage::LinkedInput { .. } => Some(super::Capability::LinkedWorkspaces),
            ClientMessage::SendMouse { .. } => Some(super::Capability::SendMouse),
            ClientMessage::FitPane { .. } | ClientMessage::ReleasePaneFit { .. } => {
                Some(super::Capability::PaneFit)
            }
            ClientMessage::ClaimWorkspace { .. } => Some(super::Capability::WindowWorkspaces),
            ClientMessage::RelayedControlResult { .. } => Some(super::Capability::ControllerRelay),
            ClientMessage::Unknown => {
                debug_assert!(false, "ClientMessage::Unknown is never sent");
                None
            }
        }
    }
}

impl ClientMessage {
    /// What a client must be allowed before the server acts on this message.
    ///
    /// The match is exhaustive on purpose: a new message does not compile until its author decides
    /// who may send it. See [`super::Permission`] for how to choose.
    pub fn required_permission(&self) -> super::Permission {
        use super::Permission;
        match self {
            // The handshake is answered for anyone the transport admitted; a control request is
            // gated on the command it carries (`ControlCommand::required_permission`).
            ClientMessage::Attach { .. }
            | ClientMessage::Query { .. }
            | ClientMessage::SessionControl { .. }
            | ClientMessage::AttachedControl { .. }
            | ClientMessage::CancelAttachedControl { .. }
            // Matched to a relay the server sent this very client; anything else is dropped.
            | ClientMessage::RelayedControlResult { .. }
            // Connection upkeep and state that is the client's own.
            | ClientMessage::Pong { .. }
            | ClientMessage::Detach
            | ClientMessage::SetParked { .. }
            | ClientMessage::ReportPresence { .. }
            | ClientMessage::PrepareHandoff { .. }
            | ClientMessage::CommitHandoff { .. }
            | ClientMessage::DepartForHandoff { .. }
            | ClientMessage::AbortHandoff { .. }
            | ClientMessage::RequestRuntimeMetrics
            | ClientMessage::RequestPaneReplay { .. }
            // Acted on only for the client holding layout control.
            | ClientMessage::Resize { .. }
            | ClientMessage::SetPalette { .. }
            | ClientMessage::ConfigurePane { .. }
            | ClientMessage::CommitLayout { .. }
            | ClientMessage::ClaimWorkspace { .. }
            | ClientMessage::DragUpdate { .. }
            | ClientMessage::DragEnd
            | ClientMessage::SetControlTakeover { .. }
            | ClientMessage::GrantControl { .. }
            | ClientMessage::DeclineControl { .. }
            | ClientMessage::EvictClient { .. }
            | ClientMessage::SetInputLock { .. }
            | ClientMessage::ReloadAgents
            | ClientMessage::ReloadSpawnPolicy
            | ClientMessage::ReloadSleepPolicy
            | ClientMessage::Unknown => Permission::View,
            ClientMessage::SpawnPane { .. }
            | ClientMessage::Kill { .. }
            | ClientMessage::SetPaneStatus { .. }
            | ClientMessage::ReportAgent { .. }
            | ClientMessage::ReportAgentSession { .. }
            | ClientMessage::ReportPaneRows { .. }
            | ClientMessage::MarkedInput { .. }
            | ClientMessage::LinkedInput { .. }
            | ClientMessage::SendMouse { .. }
            | ClientMessage::Attachment { .. }
            | ClientMessage::DragAndDrop { .. }
            | ClientMessage::PublishRows { .. }
            // Activating a row makes the publisher, a program in the pane, act.
            | ClientMessage::ActivatePublishedRow { .. }
            | ClientMessage::MarkAgentSeen { .. } => Permission::Input,
            ClientMessage::RequestControl
            // Fitting also needs the right to type, which its handler checks with the input lock.
            | ClientMessage::FitPane { .. }
            | ClientMessage::ReleasePaneFit { .. } => Permission::Layout,
            // Logging writes a pane's output to a file in the owner's account.
            ClientMessage::SetPaneLogging { .. }
            | ClientMessage::SetSessionOrigin { .. }
            | ClientMessage::Rename { .. }
            | ClientMessage::Shutdown
            | ClientMessage::ShutdownForRestart
            | ClientMessage::ShutdownForUpgrade => Permission::Admin,
            ClientMessage::ListDirectory { .. }
            | ClientMessage::ListChanges { .. }
            | ClientMessage::ReadGitDiff { .. }
            | ClientMessage::Worktree { .. } => Permission::HostFiles,
        }
    }
}

impl ServerMessage {
    /// The capability a peer must have negotiated before this message may be sent to it.
    ///
    /// `None` is the baseline of the wire generation: every peer in the window understands it.
    /// The match is exhaustive on purpose. A new variant does not compile until its author decides,
    /// and anything added within a generation needs a [`super::Capability`] (see
    /// `dev/wire-compatibility.md`); the schema classifier rejects a new variant that answers
    /// `None`.
    pub fn required_capability(&self) -> Option<super::Capability> {
        match self {
            ServerMessage::WorktreeResult {
                result: WorktreeResult::RemovalChecked { .. },
                ..
            } => Some(super::Capability::WorktreeRemovalCheck),
            ServerMessage::PaneMetadata { .. }
            | ServerMessage::AttachmentAck { .. }
            | ServerMessage::Error { .. }
            | ServerMessage::Attached { .. }
            | ServerMessage::SessionNotifications { .. }
            | ServerMessage::SessionActions { .. }
            | ServerMessage::SessionInfo { .. }
            | ServerMessage::SessionControlResult { .. }
            | ServerMessage::AgentReportResult { .. }
            | ServerMessage::AttachedControlResult { .. }
            | ServerMessage::SessionOriginSet { .. }
            | ServerMessage::Resized { .. }
            | ServerMessage::PaneReset { .. }
            | ServerMessage::Exited { .. }
            | ServerMessage::SpawnResult { .. }
            | ServerMessage::PaneLoggingChanged { .. }
            | ServerMessage::ProgramStatusChanged { .. }
            | ServerMessage::PaneRuntimeChanged { .. }
            | ServerMessage::Renamed { .. }
            | ServerMessage::LayoutCommitted { .. }
            | ServerMessage::LayoutRejected { .. }
            | ServerMessage::DragChanged { .. }
            | ServerMessage::ControllerChanged { .. }
            | ServerMessage::ControlRequested { .. }
            | ServerMessage::ControlDeclined
            | ServerMessage::ClientsChanged { .. }
            | ServerMessage::Ping { .. }
            | ServerMessage::InputMarked { .. }
            | ServerMessage::DirectoryListing { .. }
            | ServerMessage::ChangeListing { .. }
            | ServerMessage::WorktreeResult { .. }
            | ServerMessage::RecordingEnded { .. }
            | ServerMessage::SessionEvent { .. }
            | ServerMessage::SessionSubscribeRecord { .. } => None,
            ServerMessage::RuntimeMetrics { .. } => Some(super::Capability::RuntimeMetrics),
            ServerMessage::GitDiff { .. } => Some(super::Capability::GitDiff),
            ServerMessage::HandoffPrepared { .. }
            | ServerMessage::HandoffCommitted { .. }
            | ServerMessage::HandoffAborted { .. } => Some(super::Capability::ClientHandoff),
            ServerMessage::PaneDragAndDrop { .. } => Some(super::Capability::DragAndDrop),
            ServerMessage::AgentRequestsChanged { .. } => {
                Some(super::Capability::AgentRequestUpdates)
            }
            ServerMessage::PublishActivation { .. } => Some(super::Capability::SessionPublish),
            ServerMessage::SendMouseResult { .. } => Some(super::Capability::SendMouse),
            ServerMessage::PaneFitChanged { .. } => Some(super::Capability::PaneFit),
            ServerMessage::RelayedControl { .. } => Some(super::Capability::ControllerRelay),
            ServerMessage::Unknown => {
                debug_assert!(false, "ServerMessage::Unknown is never sent");
                None
            }
        }
    }
}

/// A peer's release and the session wire generations it speaks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PeerRelease {
    pub rozi_version: String,
    pub protocol_min: u32,
    pub protocol_max: u32,
}

impl PeerRelease {
    /// This build.
    pub fn current() -> Self {
        Self {
            rozi_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_min: super::MIN_SUPPORTED_PROTOCOL,
            protocol_max: super::PROTOCOL_VERSION,
        }
    }
}

/// One acknowledged step of a bounded attachment upload.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum AttachmentOperation {
    Begin {
        pane_id: PaneId,
        generation: u64,
        local: bool,
        name: String,
        size: u64,
    },
    Chunk {
        data: String,
    },
    Finish,
    Cancel,
    /// A step from a newer peer this build does not know. Never sent.
    #[serde(other)]
    Unknown,
}

/// The agent conversation a new pane reopens: the agent's definition id and its native session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SpawnAgentResume {
    pub agent: String,
    pub session: String,
}

/// An optimistic document publication committed atomically with a shared pane spawn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct SpawnPlacementCommit {
    pub base_rev: u64,
    pub layout: crate::layout::shared::SharedLayout,
}
