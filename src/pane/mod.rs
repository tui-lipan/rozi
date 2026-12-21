//! Panes: the client-side terminal widget and the machinery that spawns, feeds, and retires it.
//!
//! [`TerminalPane`] here is the screen a client draws; [`state::pane`](crate::state::pane) holds the
//! per-pane app state and `view/pane.rs` renders it.

pub(crate) mod capture_wait;
pub mod chrome;
pub(crate) mod engine;
pub mod id;
#[cfg(feature = "ghostty-engine")]
pub(crate) mod idle_compression;
pub mod launch;
pub mod lifecycle;
pub mod pty_events;
pub mod rules;
pub(crate) mod spans;
pub(crate) mod spawn_policy;

/// What `capture-pane` returns for one pane, whichever endpoint was asked.
///
/// Both the UI control endpoint and the session server answer this command, from two different
/// copies of the same screen. Writing it once against [`TerminalScreen`] is what keeps `--scrollback
/// full` from quietly meaning two things, and is why a new [`CaptureScrollback`] or
/// [`CaptureRender`] variant cannot be added to one endpoint and forgotten in the other.
///
/// Styled captures read the emulator's visible grid, so they refuse scrollback rather than drop its
/// styling. A PNG takes its colors from the screen's palette, which is the theme the attached
/// client gave it; a detached server keeps the last one it was sent, and `spans` reports the same
/// palette. `scale` enlarges a PNG and `image_pixels` adds pixels to `spans`; each is refused for
/// any other render.
///
/// `Err` is the response the caller sees.
pub(crate) fn capture_screen(
    screen: &mut TerminalScreen,
    scrollback: Option<CaptureScrollback>,
    render: CaptureRender,
    scale: Option<u8>,
    image_pixels: bool,
) -> std::result::Result<CaptureContent, ControlResponse> {
    let scale = check_capture(scrollback.as_ref(), render, scale, image_pixels)?;
    match render {
        CaptureRender::Text => {}
        CaptureRender::Ansi => {
            let text = screen.capture_frame().to_ansi_text();
            return Ok(CaptureContent::Ansi { text });
        }
        CaptureRender::Png => return capture_png(screen, scale),
        CaptureRender::Spans => {
            let frame = spans::span_frame(&screen.capture_frame(), screen.palette(), image_pixels)?;
            return Ok(CaptureContent::Spans { frame });
        }
    }
    let text = match scrollback {
        // Snapshot rows are padded to the pane's width; scrollback exports are not. Trim them so
        // a wide pane's capture is its text rather than mostly spaces, and both forms agree.
        None => {
            let snapshot = screen.render_snapshot().text.to_string();
            snapshot
                .split('\n')
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n")
        }
        Some(CaptureScrollback::Lines(lines)) => {
            let total = screen.total_text_lines();
            screen.export_text(total.saturating_sub(lines), total)
        }
        Some(CaptureScrollback::Named(CaptureScrollbackNamed::Full)) => {
            let total = screen.total_text_lines();
            screen.export_text(0, total)
        }
        Some(CaptureScrollback::Named(CaptureScrollbackNamed::LastOutput)) => {
            screen.export_last_command_output().ok_or_else(|| {
                ControlResponse::error("no last command output (shell integration marks missing)")
            })?
        }
    };
    Ok(CaptureContent::Text { text })
}

/// Refuse a capture [`capture_screen`] could not take, before anything waits to take it. `Ok` is the
/// checked PNG scale.
pub(crate) fn check_capture(
    scrollback: Option<&CaptureScrollback>,
    render: CaptureRender,
    scale: Option<u8>,
    image_pixels: bool,
) -> std::result::Result<u8, ControlResponse> {
    let scale = crate::control::capture_scale(render, scale)?;
    crate::control::capture_image_pixels(render, image_pixels)?;
    if render != CaptureRender::Text && scrollback.is_some() {
        return Err(ControlResponse::error_with(
            ControlErrorCode::InvalidArgument,
            "ansi, png, and spans captures cover the visible screen only, not scrollback",
        ));
    }
    Ok(scale)
}

fn capture_png(
    screen: &TerminalScreen,
    scale: u8,
) -> std::result::Result<CaptureContent, ControlResponse> {
    encode_png(&screen.capture_frame(), screen.palette(), scale)
}

/// What `capture-ui` returns for the frame the client painted, in the same forms as a pane.
///
/// The UI resolved most colors while drawing; `palette` supplies the rest, the cells left at the
/// terminal's default colors. `scale` is a checked PNG scale; see [`crate::control::capture_scale`],
/// and `image_pixels` [`crate::control::capture_image_pixels`].
pub(crate) fn capture_ui_frame(
    frame: &tui_lipan::CapturedFrame,
    render: CaptureRender,
    scale: u8,
    image_pixels: bool,
    palette: TerminalColorPalette,
) -> std::result::Result<CaptureContent, ControlResponse> {
    match render {
        CaptureRender::Text => Ok(CaptureContent::Text {
            text: frame.plain_text(),
        }),
        CaptureRender::Ansi => Ok(CaptureContent::Ansi {
            text: frame.to_ansi_text(),
        }),
        CaptureRender::Png => encode_png(frame, palette, scale),
        CaptureRender::Spans => Ok(CaptureContent::Spans {
            frame: spans::span_frame(frame, palette, image_pixels)?,
        }),
    }
}

/// The foreground and background a PNG draws default-colored cells in.
fn png_default_colors(palette: &TerminalColorPalette) -> (Color, Color) {
    (
        palette.foreground.unwrap_or(Color::White),
        palette.background.unwrap_or(Color::Black),
    )
}

fn encode_png(
    frame: &tui_lipan::CapturedFrame,
    palette: TerminalColorPalette,
    scale: u8,
) -> std::result::Result<CaptureContent, ControlResponse> {
    use base64::Engine as _;

    let png = png_bytes(frame, palette, scale)
        .map_err(|error| ControlResponse::error(format!("png capture failed: {error}")))?;
    let png_base64 = base64::engine::general_purpose::STANDARD.encode(png);
    Ok(CaptureContent::Png { png_base64 })
}

/// `frame` as PNG bytes, drawn in `palette` the way `capture-pane --render png` draws it.
pub(crate) fn png_bytes(
    frame: &tui_lipan::CapturedFrame,
    palette: TerminalColorPalette,
    scale: u8,
) -> tui_lipan::Result<Vec<u8>> {
    use tui_lipan::{PngOptions, PngTextRenderer};

    let (default_fg, default_bg) = png_default_colors(&palette);
    let options = PngOptions {
        scale: u16::from(scale),
        text_renderer: PngTextRenderer::Auto,
        default_fg,
        default_bg,
        ansi_palette: palette.ansi,
        ..PngOptions::default()
    };
    frame.to_png(&options)
}

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::Arc;

#[allow(clippy::useless_attribute)]
use crate::control::{
    CaptureContent, CaptureRender, CaptureScrollback, CaptureScrollbackNamed, ControlErrorCode,
    ControlResponse,
};
use tui_lipan::prelude::*;
use tui_lipan::{
    GraphicsMediaPolicy, SelectionEnd, TerminalClipboardEvent, TerminalColorPalette,
    TerminalScreenHandle, TerminalSelection,
};

/// Decoded Kitty graphics retained by one pane parser.
///
/// Partial-frame producers retain a base image, toolbar tiles, and overlapping patches.
/// Match terminal-browser's 200 MiB retention budget so it can compact its own patches before
/// the parser evicts images the producer still expects on screen. Allocation remains on demand.
pub(crate) const PANE_IMAGE_BUDGET_BYTES: usize = 200 * 1024 * 1024;

/// What a pane's programs see as their terminal, in `TERM_PROGRAM` and in the XTVERSION reply.
///
/// It is rozi, whichever terminal rozi itself runs in. A program told it is talking to the outer
/// terminal applies that terminal's habits to the pane - deleting an image before resending it,
/// for one - which leave a relayed pane blank while the next upload is still arriving.
pub(crate) const TERMINAL_PROGRAM: &str = "rozi";

/// Set to `1` for every program whose terminal is a rozi pane, beside [`TERMINAL_PROGRAM`].
///
/// `ROZI` and `ROZI_PANE` do not say this: commands a client runs outside any pane get both, with
/// `ROZI_PANE` naming the focused pane. `TERM_PROGRAM` does not either, since a pane's own
/// environment may override it.
pub(crate) const TERMINAL_MARKER_ENV: &str = "ROZI_TERMINAL";

/// The XTVERSION identity of this build, `rozi <version>`. The session server answers with its own
/// build's identity, since it owns the pane's terminal.
pub(crate) fn terminal_identity() -> String {
    format!("{TERMINAL_PROGRAM} {}", env!("CARGO_PKG_VERSION"))
}

/// Build a pane's terminal screen on this process's [engine](engine::active).
///
/// On Alacritty, without crossing its next history allocation boundary.
///
/// Alacritty grows history storage in 1,000-row blocks. tui-lipan deliberately gives its eviction
/// ledger a little headroom beyond the exposed limit, so a saturated limit on that exact boundary
/// (including Rozi's 5,000-line default) otherwise allocates one whole extra block for the next
/// line and retains it. Starting one row taller and immediately shrinking leaves one blank storage
/// row for that ledger step. The logical viewport and full requested scrollback are unchanged.
pub(crate) fn new_terminal_screen(rows: u16, cols: u16, scrollback: usize) -> TerminalScreen {
    const HISTORY_ALLOCATION_ROWS: usize = 1_000;

    let rows = rows.max(1);
    let cols = cols.max(1);
    let alacritty = engine::active() == engine::TerminalEngine::Alacritty;
    let mut screen =
        if alacritty && scrollback.is_multiple_of(HISTORY_ALLOCATION_ROWS) && rows < u16::MAX {
            let mut screen = engine::screen(rows + 1, cols, scrollback);
            screen.resize(rows, cols);
            screen
        } else {
            engine::screen(rows, cols, scrollback)
        };
    screen.set_prompt_redraw_on_resize(
        crate::platform::paths::PathFamily::local().prompt_redraw_on_resize(),
    );
    screen.set_image_file_storage_enabled(true);
    screen.set_terminal_identity(terminal_identity());
    screen
}

/// A terminal pane. Its screen is a client-side `TerminalScreen` parser fed by raw PTY bytes
/// broadcast from the session server; the server owns the actual PTY.
pub struct TerminalPane {
    #[cfg(feature = "ghostty-engine")]
    idle_compression: idle_compression::ClientIdleCompression,
    pub pane_id: crate::pane::id::PaneId,
    pub generation: u64,
    pub cols: u16,
    pub rows: u16,
    pub status: ManagedTerminalStatus,
    pub title: Option<String>,
    /// Whether `title` is what the program set. False only while it holds what an older session
    /// server sent at attach, which may be the user's name for the pane; this client's own reading
    /// of the program's output makes it true again.
    pub title_from_program: bool,
    /// Account that launched the pane's original shell. Supplied by the session server on attach;
    /// fresh panes also learn it from their first conventional `user@host:cwd` shell title.
    pub original_user: Option<String>,
    pub cwd: Option<String>,
    pub cwd_host: Option<String>,
    /// Compact, server-computed cwd used as titlebar context.
    pub display_path: Option<String>,
    /// Server-computed Git project containing `cwd`, and the branch it has checked out. The
    /// sidebar's Agents tab groups by the root and heads each group with the branch.
    pub project_root: Option<String>,
    pub git_branch: Option<String>,
    /// Primary checkout when `project_root` is a linked worktree of it; labels the group.
    pub repository: Option<String>,
    pub child_pid: Option<u32>,
    /// Normalized foreground-executable basename, server-authoritative (cross-platform plan
    /// Phase 6/7): pushed down via [`crate::session::protocol::PaneMeta::runtime`] and
    /// [`crate::session::protocol::ServerMessage::PaneRuntimeChanged`] rather than inspected
    /// locally, since the server (not necessarily this client's host) owns the PTY.
    pub foreground_program: Option<String>,
    /// Basename-only identities sampled from every process in the terminal's foreground group.
    /// Split-aware routing checks all of them because a wrapper may remain group leader while the
    /// editor receiving input is another member.
    pub foreground_programs: Vec<String>,
    /// Whether `foreground_program` is a shell, as the session server judged it on its own host.
    pub foreground_shell: bool,
    /// Absolute path of that same program, sent only when its name would not resolve on the
    /// session server's `PATH` (a shell alias, a build-tree binary). Profile capture replays this
    /// instead of the name, which is all a restored pane could otherwise fail to find.
    pub foreground_executable: Option<String>,
    /// Arguments that program was launched with, `argv[0]` excluded, as read by the session
    /// server. Empty on platforms that cannot read another process's arguments.
    pub foreground_arguments: Vec<String>,
    /// Server-side process group id of the running foreground job; see
    /// [`crate::session::protocol::PaneRuntimeState::foreground_pid`].
    pub foreground_pid: Option<u32>,
    /// Free-form status reported by the pane through the session server. This is distinct from
    /// `status`, which tracks whether the client-side terminal parser is ready or exited.
    pub reported_status: Option<crate::session::protocol::PaneStatus>,
    /// The session server is recording this pane (`rozi record`).
    pub recording: bool,
    /// What the pane's program registered for drag and drop.
    pub drag_and_drop: crate::session::protocol::PaneDragAndDrop,
    pub detected_agent: Option<crate::session::protocol::DetectedAgent>,
    /// The server's launch count for [`Self::detected_agent`]; see
    /// [`crate::session::protocol::PaneRuntimeState::agent_launch`].
    pub agent_launch: u64,
    pub agent_integration: Option<Box<crate::session::protocol::AgentIntegrationReport>>,
    /// Set when this pane's own activity status - a `rozi status` naming no agent - ends an active
    /// run successfully, and cleared once the pane is attended (its host window and the pane are
    /// both focused). An agent's finishes are [`crate::state::AgentAttention`]'s instead; read both
    /// through [`crate::state::Pane::finished_unseen`].
    pub finished_unseen: bool,
    /// Set when something in this pane fails - its own agent or status, or one of its published
    /// rows - and cleared once the pane is looked at. A failure is news once: the sidebar keeps
    /// showing the failed row, but the pane's alert does not come back every time focus leaves it.
    /// Another failure arms it again.
    pub error_unseen: bool,
    /// Server timestamp for the current active agent run. It stays unchanged while an agent is
    /// blocked and resumes working, so the sidebar can show one continuous run age.
    pub work_started_at: Option<u64>,
    /// Fallback for peers that do not send [`Self::work_started_at`].
    pub status_since: Option<std::time::Instant>,
    /// How long the agent's last `working` stretch lasted, captured as it ended. A finished run
    /// reports what it cost, not how long ago it stopped — the attention pulse already says the
    /// finish is recent, and a number that climbs after the work is over says nothing.
    pub last_run: Option<std::time::Duration>,
    /// Logical agents or activities this pane's program published for itself; empty for every other pane.
    pub published_rows: Vec<crate::session::protocol::PublishedRow>,
    /// Per-row presentation state the server does not own, keyed by publisher and row id. Entries
    /// for rows their publisher has dropped are pruned whenever rows are applied.
    pub published_row_ui:
        std::collections::HashMap<crate::session::protocol::RowKey, PublishedRowUiState>,
    pub command_phase: crate::session::protocol::PaneCommandPhase,
    pub last_exit_status: Option<i32>,
    pub runtime_sequence: u64,
    pub program_status: tui_lipan::ProgramStatusSnapshot,
    pub program_status_attention: bool,
    /// The blockers in this pane the user has acted on, as [`crate::state::Pane::blockers`] names
    /// them. Each drops out once it stops blocking, so its next prompt pulses again.
    pub blocked_seen: Vec<crate::state::Blocker>,
    /// When this client last alerted for the pane's OSC 7501 status, and for which state.
    pub program_status_notified: Option<(std::time::Instant, tui_lipan::ProgramStatusState)>,
    pub last_palette: Option<TerminalColorPalette>,
    /// Which out-of-band graphics media this pane's screen will read. It follows the attachment
    /// feeding the pane rather than the pane itself: pixels named as a path only exist for a
    /// client on the machine that wrote them, so a `--remote` attachment allows none of it and a
    /// path arriving anyway must not be opened here.
    media_policy: GraphicsMediaPolicy,
    /// The cell size this pane's images are laid out against. It starts as this host's own and
    /// becomes the pane's session cell size once the server reports one: the controller's, which
    /// is what the child's PTY reports. A follower with smaller cells then still covers the same
    /// cells with a picture, scaled down, rather than drawing it at its pixel size in fewer cells.
    cell: tui_lipan::TerminalCellSize,
    image_budget_bytes: usize,
    seen_bell_count: u64,
    scrollback_limit: usize,
    /// Whether this parser has consumed server output since its last backend bind.
    ///
    /// A fresh parser may be rebuilt at the authoritative layout size without losing state. Once
    /// bytes have arrived, ordinary terminal resize/reflow semantics must be preserved.
    output_seen: bool,
    key_encoder: Option<tui_lipan::TerminalKeyEncoder>,
    /// Orders pane input behind in-flight asynchronous clipboard reads.
    pub(crate) pending_paste_queue: crate::pane::pty_events::PendingPasteQueue,
    /// Holds forwarded pointer motion to one position in flight at a time. See
    /// [`crate::pane::pty_events::pointer_flow`].
    pub(crate) pointer_flow: crate::pane::pty_events::pointer_flow::PointerFlow,
    /// Behind a `RefCell` so [`TerminalPane::snapshot`] can rebuild through a shared reference:
    /// the render snapshot is pulled by the view (which only ever holds `&State`), and rebuilding
    /// it at read time rather than at write time is what collapses a burst of output messages into
    /// one rebuild. See [`TerminalPane::process_server_output`].
    /// Shared rather than owned so the view can hand the widget a [`TerminalScreenHandle`] instead
    /// of a snapshot: with the screen out of the element tree, output repaints instead of rebuilding.
    screen: Rc<RefCell<TerminalScreen>>,
    /// Decoded binary scrollback history awaiting incremental hydration onto `screen`.
    pending_history: RefCell<Option<tui_lipan::TerminalHistorySnapshot>>,
    /// True from a viewport-only `PaneReset { history_pending: true }` until Phase 2 history
    /// finishes hydrating (or a full VT `PaneReset` supersedes it), so search/copy UI know
    /// scrollback is still loading.
    history_loading: std::cell::Cell<bool>,
    /// `TerminalScreen::history_clear_epoch()` captured at `PaneReset { history_pending: true }`.
    /// Phase 1's leading `RIS` advances this counter by 1; any subsequent primary `CSI 3 J`
    /// (`clear`) or `RIS` advances it to `base + 2` or higher, invalidating pending Phase 2
    /// history so cleared scrollback is never resurrected.
    history_reset_clear_epoch: std::cell::Cell<Option<u64>>,
    /// Set if the pane's geometry (`cols` or `rows`) changed while Phase 2 history was still
    /// streaming or decoding (before a snapshot was queued). Prepending the older-geometry
    /// snapshot after a rows-only grow would diverge from the server (which pulled real history
    /// rows into its viewport), so the client drops the snapshot and requests a full VT replay.
    history_geometry_changed: std::cell::Cell<bool>,
    /// Set if an on-demand synchronous hydration failed (e.g., width mismatch), signaling the UI
    /// to request a single-pane VT replay fallback.
    history_hydration_failed: std::cell::Cell<bool>,
}

/// Outcome of attempting to install a decoded Phase 2 binary history snapshot onto a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryQueueOutcome {
    /// Snapshot installed and ready for incremental hydration.
    Queued,
    /// Dropped because live output (`CSI 3 J` / `RIS`) cleared history after the viewport reset;
    /// no replay fallback is needed.
    ClearInvalidated,
    /// Dropped because the pane was resized while the snapshot was still in flight or decoding;
    /// the caller should request a single-pane full VT replay.
    Fallback,
}

/// What a chunk of pane output needs from the next frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFrame {
    /// Completed output changed no visible state.
    None,
    /// Only retained graphics changed.
    Graphics,
    /// Only the screen moved. The view hands the widget the screen itself, so the new contents reach
    /// the buffer without `view()` running again.
    Repaint,
    /// Metadata the chrome around the screen renders moved too - an OSC title, or the parser
    /// reporting itself ready for the first time - so the view has to run.
    Rebuild,
}

pub struct ProcessedOutput {
    pub frame: OutputFrame,
    pub mutation: tui_lipan::TerminalMutation,
    pub clipboard_events: Vec<TerminalClipboardEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalSearchMatch {
    pub offset: usize,
    pub line: usize,
    pub end_line: usize,
    /// Display-column range endpoints in the visible terminal grid. For a match spanning soft
    /// wraps, `start_col` belongs to `line` and `end_col` belongs to `end_line`.
    pub start_col: usize,
    pub end_col: usize,
    /// UTF-8 byte range in `text`.
    pub start_byte: usize,
    pub end_byte: usize,
    pub text: Arc<str>,
}

pub struct TerminalSearchResults {
    pub matches: Vec<TerminalSearchMatch>,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSearchHighlight {
    pub line: usize,
    pub end_line: usize,
    /// Display-column range endpoints in the visible terminal grid.
    pub start_col: usize,
    pub end_col: usize,
}

fn activity_is_terminal(value: &str, agent: bool) -> bool {
    if agent {
        crate::session::protocol::status_ends_run(Some(value))
    } else {
        crate::session::protocol::ActivityState::from_status(value).is_terminal()
    }
}

/// Elapsed wall-clock time since a server-stamped run start, saturating at zero so clock skew
/// against another host can only shorten the answer, never invent one.
fn row_run_age(started_at: Option<u64>) -> Option<std::time::Duration> {
    let started_at = started_at?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Some(std::time::Duration::from_secs(
        now.saturating_sub(started_at),
    ))
}

/// How many wall-clock second boundaries fell within the last `elapsed`, given how far the current
/// second has run. A local `Instant` would otherwise step at its own sub-second offset, out of
/// phase with the Unix-second ages above and with the workbar clock.
fn wall_seconds_crossed(elapsed: std::time::Duration, subsec_nanos: u32) -> std::time::Duration {
    let since_boundary = std::time::Duration::from_nanos(subsec_nanos.into());
    let before = elapsed.saturating_sub(since_boundary);
    let partial = u64::from(before.subsec_nanos() > 0);
    std::time::Duration::from_secs(before.as_secs() + partial)
}

fn previous_started(
    rows: &[crate::session::protocol::PublishedRow],
    key: &crate::session::protocol::RowKey,
) -> Option<u64> {
    rows.iter()
        .find(|row| row.has_key(key))
        .and_then(|row| row.work_started_at)
}

/// Presentation state for one published row: the parts of a row the server has no opinion about.
///
/// Kept beside the rows rather than inside them because the server owns what a row *is* and the
/// client owns what this viewer has seen of it. Two clients watching one session disagree about
/// which finishes they have looked at, and that disagreement is correct.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublishedRowUiState {
    /// This activity row finished a run that has not been looked at. Cleared by attending the row,
    /// which means the pane is focused *and* the publisher has this row on screen. An agent row's
    /// finishes are [`crate::state::AgentAttention`]'s instead.
    pub finished_unseen: bool,
    /// This row failed off screen and nobody has looked at it since. Cleared the same way as
    /// `finished_unseen`; a failure on screen is the pane's own `error_unseen` instead.
    pub error_unseen: bool,
    /// How long this row's last run lasted, captured as it ended.
    pub last_run: Option<std::time::Duration>,
}

impl TerminalPane {
    pub fn new(scrollback: usize) -> Self {
        let cols = 120;
        let rows = 32;
        let mut screen = new_terminal_screen(rows, cols, scrollback);
        // Images the child draws are sized in cells against this. The same value rides to the
        // server with every resize, so the PTY reports it to the child and both ends agree on how
        // many rows a picture takes. A follower takes the controller's value from the server.
        let cell = tui_lipan::host_cell_size();
        screen.set_cell_size(cell);
        screen.set_image_media_policy(GraphicsMediaPolicy::SHARED);
        screen.set_image_budget(PANE_IMAGE_BUDGET_BYTES);
        Self {
            pane_id: 0,
            generation: 0,
            cols,
            rows,
            status: ManagedTerminalStatus::Starting,
            title: None,
            title_from_program: true,
            original_user: None,
            cwd: None,
            cwd_host: None,
            display_path: None,
            project_root: None,
            git_branch: None,
            repository: None,
            child_pid: None,
            foreground_program: None,
            foreground_programs: Vec::new(),
            foreground_shell: false,
            foreground_executable: None,
            foreground_arguments: Vec::new(),
            foreground_pid: None,
            reported_status: None,
            recording: false,
            drag_and_drop: Default::default(),
            detected_agent: None,
            agent_launch: 0,
            agent_integration: None,
            finished_unseen: false,
            error_unseen: false,
            work_started_at: None,
            status_since: None,
            last_run: None,
            published_rows: Vec::new(),
            published_row_ui: std::collections::HashMap::new(),
            command_phase: crate::session::protocol::PaneCommandPhase::Unknown,
            last_exit_status: None,
            runtime_sequence: 0,
            program_status: Default::default(),
            program_status_attention: false,
            blocked_seen: Vec::new(),
            program_status_notified: None,
            last_palette: None,
            media_policy: GraphicsMediaPolicy::SHARED,
            cell,
            image_budget_bytes: PANE_IMAGE_BUDGET_BYTES,
            seen_bell_count: 0,
            scrollback_limit: scrollback,
            output_seen: false,
            pointer_flow: crate::pane::pty_events::pointer_flow::PointerFlow::default(),
            key_encoder: None,
            pending_paste_queue: Default::default(),
            #[cfg(feature = "ghostty-engine")]
            idle_compression: Default::default(),
            screen: Rc::new(RefCell::new(screen)),
            pending_history: RefCell::new(None),
            history_loading: std::cell::Cell::new(false),
            history_reset_clear_epoch: std::cell::Cell::new(None),
            history_geometry_changed: std::cell::Cell::new(false),
            history_hydration_failed: std::cell::Cell::new(false),
        }
    }

    fn history_clear_invalidated(&self, current_clear_epoch: u64) -> bool {
        self.history_reset_clear_epoch
            .get()
            .is_some_and(|base| current_clear_epoch.wrapping_sub(base) >= 2)
    }

    /// Record whether Phase 2 binary scrollback history is expected after a viewport-only reset.
    pub(crate) fn set_history_loading(&self, loading: bool) {
        self.history_loading.set(loading);
        self.history_geometry_changed.set(false);
        if loading {
            let base = self.screen.borrow().history_clear_epoch();
            self.history_reset_clear_epoch.set(Some(base));
        } else {
            self.history_reset_clear_epoch.set(None);
        }
    }

    /// Whether scrollback history is still arriving or hydrating for this pane.
    pub(crate) fn is_history_loading(&self) -> bool {
        self.history_loading.get() || self.has_pending_history()
    }

    /// Install a decoded binary history snapshot to hydrate incrementally in bounded slices.
    pub(crate) fn queue_history_snapshot(
        &self,
        snapshot: tui_lipan::TerminalHistorySnapshot,
    ) -> HistoryQueueOutcome {
        let current = self.screen.borrow().history_clear_epoch();
        if self.history_clear_invalidated(current) {
            *self.pending_history.borrow_mut() = None;
            self.history_loading.set(false);
            self.history_geometry_changed.set(false);
            return HistoryQueueOutcome::ClearInvalidated;
        }
        if self.history_geometry_changed.replace(false) {
            *self.pending_history.borrow_mut() = None;
            self.history_loading.set(false);
            return HistoryQueueOutcome::Fallback;
        }
        self.history_hydration_failed.set(false);
        self.history_loading.set(true);
        *self.pending_history.borrow_mut() = Some(snapshot);
        HistoryQueueOutcome::Queued
    }

    /// Whether a decoded binary history snapshot still has rows left to prepend.
    pub(crate) fn has_pending_history(&self) -> bool {
        self.pending_history.borrow().is_some()
    }

    /// Prepend up to `max_work` work units of pending scrollback history. Returns `Ok(true)` if
    /// rows still remain, `Ok(false)` when finished, or `Err` on width/engine mismatch (dropping
    /// the snapshot so the caller can fall back to a per-pane VT replay).
    pub(crate) fn step_history_hydration(&self, max_work: usize) -> std::io::Result<bool> {
        let mut pending = self.pending_history.borrow_mut();
        let Some(snapshot) = pending.as_mut() else {
            self.history_loading.set(false);
            return Ok(false);
        };
        let mut screen = self.screen.borrow_mut();
        if self.history_clear_invalidated(screen.history_clear_epoch()) {
            *pending = None;
            self.history_loading.set(false);
            return Ok(false);
        }
        let result = screen.prepend_history_snapshot(snapshot, Some(max_work));
        match result {
            Ok(_) => {
                let remaining = !snapshot.is_empty();
                if !remaining {
                    *pending = None;
                    self.history_loading.set(false);
                }
                Ok(remaining)
            }
            Err(err) => {
                *pending = None;
                Err(err)
            }
        }
    }

    /// Synchronously drain any remaining pending binary history snapshot before reading or
    /// resizing scrollback. On error, drops the snapshot and records the fallback flag.
    pub(crate) fn finish_history_hydration(&self) -> std::io::Result<()> {
        let mut pending = self.pending_history.borrow_mut();
        let Some(mut snapshot) = pending.take() else {
            return Ok(());
        };
        let mut screen = self.screen.borrow_mut();
        if self.history_clear_invalidated(screen.history_clear_epoch()) {
            self.history_loading.set(false);
            return Ok(());
        }
        if let Err(err) = screen.prepend_history_snapshot(&mut snapshot, None) {
            self.history_hydration_failed.set(true);
            return Err(err);
        }
        self.history_loading.set(false);
        Ok(())
    }

    /// Consume whether a synchronous read/resize hydration failed and needs a single-pane replay.
    pub(crate) fn take_history_hydration_failed(&self) -> bool {
        self.history_hydration_failed.replace(false)
    }

    /// The current render snapshot, rebuilt on demand.
    ///
    /// `TerminalScreen` already caches its snapshot behind an internal dirty flag, so this is a
    /// cheap `Arc` clone whenever no bytes have arrived since the last call. Pulling it here rather
    /// than pushing it on every write is what makes a burst of output cost one rebuild instead of
    /// one per message.
    pub fn snapshot(&self) -> TerminalRenderSnapshot {
        self.screen.borrow_mut().render_snapshot()
    }

    /// The screen itself, for the `Terminal` widget to read at paint time.
    ///
    /// Preferred over [`snapshot`](Self::snapshot) in the view: a snapshot in the element makes the
    /// element change on every chunk of output, which forces a full `view()` + layout pass for the
    /// whole window. A handle holds still, so output is answered with [`Update::paint`].
    ///
    /// [`Update::paint`]: tui_lipan::Update::paint
    pub(crate) fn stable_terminal_id(&self) -> u64 {
        self.screen.borrow().stable_terminal_id()
    }

    pub(crate) fn set_presentation_token(&self, token: u64) {
        self.screen.borrow_mut().set_presentation_token(token);
    }

    pub(crate) fn scrollback_lineage(&self) -> tui_lipan::ScrollbackLineage {
        self.screen.borrow().scrollback_lineage()
    }

    pub fn screen_handle(&self) -> TerminalScreenHandle {
        TerminalScreenHandle::new(Rc::clone(&self.screen))
    }

    /// Whether this pane currently retains Kitty graphics.
    ///
    /// Process name is the wrong signal: any child that speaks the protocol looks the same
    /// here. Close animation shrinks and fades the widget; Ghostty's image layer does not,
    /// so these panes are the ones that can look wrong on the way out.
    pub fn has_images(&self) -> bool {
        self.screen.borrow().has_images()
    }

    #[cfg(test)]
    fn set_image_budget(&mut self, bytes: usize) {
        self.image_budget_bytes = bytes;
        self.screen.borrow_mut().set_image_budget(bytes);
    }

    pub(crate) fn clear_held_keys(&mut self) {
        self.key_encoder = None;
    }

    pub(crate) fn encode_key(
        &mut self,
        generation: u64,
        key: tui_lipan::KeyEvent,
    ) -> Option<Vec<u8>> {
        if self.generation != generation {
            return None;
        }
        let release = key.kind == tui_lipan::KeyEventKind::Release;
        if release && self.key_encoder.is_none() {
            return None;
        }
        let modes = self.screen_handle().key_modes();
        if !modes.kitty_keyboard.report_event_types {
            self.clear_held_keys();
            return tui_lipan::key_event_to_bytes(key, modes);
        }
        self.key_encoder
            .get_or_insert_with(Default::default)
            .encode(key, modes)
    }

    pub fn bind_session(&mut self, pane_id: crate::pane::id::PaneId, generation: u64) {
        if self.pane_id != pane_id || self.generation != generation {
            // A position held for the process that just went away belongs to nothing: the pointer
            // was over the old pane's content, and the new one has never been pointed at.
            self.pointer_flow.reset();
            self.clear_held_keys();
            self.pending_paste_queue.reset();
            self.original_user = None;
            self.display_path = None;
            self.project_root = None;
            self.git_branch = None;
            self.repository = None;
            self.reported_status = None;
            self.recording = false;
            self.detected_agent = None;
            self.agent_integration = None;
            self.finished_unseen = false;
            self.error_unseen = false;
            self.work_started_at = None;
            self.status_since = None;
            self.last_run = None;
            self.published_rows.clear();
            self.published_row_ui.clear();
            self.program_status = Default::default();
            self.program_status_attention = false;
            self.blocked_seen.clear();
            self.program_status_notified = None;
        }
        self.pane_id = pane_id;
        self.generation = generation;
    }

    /// Prepare the pane to (re)receive a server pane's output: reset the parser to a fresh screen
    /// of the current size, ready to be seeded by the replay bytes that follow an attach or spawn.
    pub fn bind_server_backend(&mut self, pane_id: crate::pane::id::PaneId, generation: u64) {
        self.bind_session(pane_id, generation);
        self.runtime_sequence = 0;
        self.program_status = Default::default();
        self.program_status_attention = false;
        self.blocked_seen.clear();
        self.program_status_notified = None;
        self.reset_screen();
    }

    /// Replace the parsed screen with a fresh one at the server's snapshot geometry, ahead of the
    /// replay that restores it. The pane keeps its binding and runtime metadata.
    pub fn scrollback_capacity(&self) -> usize {
        self.scrollback_limit
    }

    /// Called from metadata before the first server output or a reconnect replay.
    pub(crate) fn use_server_scrollback(&mut self, capacity: usize) {
        if self.scrollback_limit != capacity {
            self.scrollback_limit = capacity;
            self.reset_screen();
        }
    }

    pub fn reset_for_replay(&mut self, cols: u16, rows: u16) {
        self.cols = cols.max(1);
        self.rows = rows.max(1);
        self.reset_screen();
    }

    fn reset_screen(&mut self) {
        *self.pending_history.borrow_mut() = None;
        self.history_loading.set(false);
        self.history_reset_clear_epoch.set(None);
        self.history_geometry_changed.set(false);
        self.history_hydration_failed.set(false);
        let mut screen = self.screen.borrow_mut();
        *screen = new_terminal_screen(self.rows, self.cols, self.scrollback_limit);
        screen.set_cell_size(self.cell);
        screen.set_image_media_policy(self.media_policy);
        screen.set_image_budget(self.image_budget_bytes);
        self.seen_bell_count = screen.bell_count();
        if let Some(palette) = self.last_palette {
            screen.set_palette(palette);
        }
        self.output_seen = false;
        drop(screen);
    }

    pub fn take_bell(&mut self) -> bool {
        let count = self.screen.borrow().bell_count();
        let rang = count > self.seen_bell_count;
        self.seen_bell_count = count;
        rang
    }

    /// Feed raw PTY bytes broadcast by the server into the client-side parser. Query responses
    /// (DA/DSR/OSC) are discarded here: the server's own screen already answered them.
    pub fn process_server_output(&mut self, bytes: &[u8]) -> ProcessedOutput {
        self.process_server_output_media(bytes, Vec::new())
            .expect("ordinary output has no immutable bindings")
    }

    /// Apply already acquired transport resources without reopening server names.
    pub fn process_server_output_media(
        &mut self,
        bytes: &[u8],
        media: Vec<tui_lipan::TerminalOutputMedia>,
    ) -> std::io::Result<ProcessedOutput> {
        let mut screen = self.screen.borrow_mut();
        let mutation = if media.is_empty() {
            screen.process_bytes(bytes)
        } else {
            let prepared =
                screen.prepare_immutable_media_input(std::sync::Arc::from(bytes), media)?;
            screen
                .process_prepared_media_input(prepared)
                .map_err(|_| std::io::Error::other("stale immutable media input"))?
        };
        self.output_seen = true;
        if self.history_clear_invalidated(screen.history_clear_epoch()) {
            *self.pending_history.borrow_mut() = None;
            self.history_loading.set(false);
        }
        #[cfg(feature = "ghostty-engine")]
        self.idle_compression.note_output();
        let _ = screen.drain_responses();
        let clipboard_events = screen.drain_clipboard_events();
        // Runtime metadata comes from the server. Keep the screen's bounded semantic marks, but do
        // not retain a second, unbounded client-side copy of every OSC 7/133 event.
        let _ = screen.drain_semantic_events();
        let title = screen.title().and_then(sanitize_terminal_title);
        drop(screen);
        if self.original_user.is_none() {
            self.original_user = title
                .as_deref()
                .and_then(shell_title_parts)
                .and_then(|(user, _)| user.map(str::to_string));
        }
        // These change pane chrome. The caller can refresh a bound live title for a title-only
        // change; readiness transitions still need the view to compose the new pane state.
        let chrome_changed =
            self.title != title || !matches!(self.status, ManagedTerminalStatus::Ready);
        self.title = title;
        self.title_from_program = true;
        self.status = ManagedTerminalStatus::Ready;
        let frame = if chrome_changed {
            OutputFrame::Rebuild
        } else if mutation.cells != tui_lipan::TerminalDamage::None || mutation.cursor_changed {
            OutputFrame::Repaint
        } else if mutation.graphics != tui_lipan::GraphicsDamage::None {
            OutputFrame::Graphics
        } else {
            OutputFrame::None
        };
        Ok(ProcessedOutput {
            frame,
            mutation,
            clipboard_events,
        })
    }

    /// Storage maintenance only; leaves presentation snapshots and repaint scope untouched.
    #[cfg(feature = "ghostty-engine")]
    pub(crate) fn poll_idle_compression(&mut self, now: std::time::Instant) {
        self.idle_compression
            .poll(&mut self.screen.borrow_mut(), now);
    }

    /// Whether this pane's history still waits to be compressed.
    #[cfg(feature = "ghostty-engine")]
    pub(crate) fn idle_compression_pending(&self) -> bool {
        self.idle_compression.pending()
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.status, ManagedTerminalStatus::Ready)
    }

    pub fn is_running(&self) -> bool {
        matches!(
            self.status,
            ManagedTerminalStatus::Starting | ManagedTerminalStatus::Ready
        )
    }

    pub fn accepts_input(&self) -> bool {
        self.is_ready()
    }

    pub fn set_media_policy(&mut self, policy: GraphicsMediaPolicy) {
        if self.media_policy == policy {
            return;
        }
        self.media_policy = policy;
        self.screen.borrow_mut().set_image_media_policy(policy);
    }

    pub fn set_palette(&mut self, palette: TerminalColorPalette) -> bool {
        if self.last_palette == Some(palette) {
            return false;
        }
        self.screen.borrow_mut().set_palette(palette);
        self.last_palette = Some(palette);
        true
    }

    /// Resize the client-side parser. The server owns the PTY, so this only reshapes the local
    /// screen; it is driven by the server's ordered `Resized` broadcast so both parsers reshape
    /// at the same byte position.
    /// Adopt the cell size the server reports for this pane, which its images are laid out
    /// against. Returns whether it changed.
    pub fn apply_session_cell(&mut self, cell: tui_lipan::TerminalCellSize) -> bool {
        if cell == self.cell {
            return false;
        }
        self.cell = cell;
        self.screen.borrow_mut().set_cell_size(cell);
        true
    }

    /// The cell size this pane's images are laid out against.
    pub fn cell_size(&self) -> tui_lipan::TerminalCellSize {
        self.cell
    }

    /// Take the server's size and cell size for this pane. The cell size comes first: it is what
    /// the pane's images are laid out against, the same value the controller gave the child's PTY.
    /// Returns whether either changed.
    pub fn apply_server_geometry(
        &mut self,
        cols: u16,
        rows: u16,
        cell: Option<tui_lipan::TerminalCellSize>,
    ) -> bool {
        let cell_changed = cell.is_some_and(|cell| self.apply_session_cell(cell));
        self.apply_server_resize(cols, rows) || cell_changed
    }

    pub(crate) fn set_prompt_redraw_on_resize(&mut self, enabled: bool) {
        self.screen
            .borrow_mut()
            .set_prompt_redraw_on_resize(enabled);
    }

    pub fn apply_server_resize(&mut self, cols: u16, rows: u16) -> bool {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return false;
        }
        if self.history_loading.get() && self.pending_history.borrow().is_none() {
            // A resize (including rows-only grow/shrink) ran before Phase 2 history arrived.
            // Prepending the older-geometry snapshot later would diverge from the server, so mark
            // it stale and fall back to a clean full VT replay when it lands.
            self.history_geometry_changed.set(true);
        }
        let _ = self.finish_history_hydration();
        self.cols = cols;
        self.rows = rows;
        if self.output_seen {
            self.screen.borrow_mut().resize(rows, cols);
        } else {
            // Pane construction starts at a fallback 120x32 before layout can report the real
            // geometry. A width resize rebuilds Alacritty's rows and drops the one spare slot
            // installed by `new_terminal_screen`, so reconstruct while the parser is still empty.
            let mut screen = new_terminal_screen(rows, cols, self.scrollback_limit);
            screen.set_cell_size(self.cell);
            screen.set_image_media_policy(self.media_policy);
            screen.set_image_budget(self.image_budget_bytes);
            if let Some(palette) = self.last_palette {
                screen.set_palette(palette);
            }
            self.seen_bell_count = screen.bell_count();
            *self.screen.borrow_mut() = screen;
        }
        true
    }

    pub fn set_scrollback(&mut self, offset: usize) -> bool {
        if offset > 0 {
            let _ = self.finish_history_hydration();
        }
        if self.screen.borrow().scrollback_offset() == offset {
            return false;
        }
        self.screen.borrow_mut().set_scrollback(offset);
        true
    }

    pub fn search_scrollback(&self, query: &str) -> Vec<TerminalSearchMatch> {
        let _ = self.finish_history_hydration();
        self.search_scrollback_range(query, 0, usize::MAX, usize::MAX)
            .matches
    }

    /// Number of retained text lines available to a range-bounded search.
    pub fn search_line_count(&self) -> usize {
        let _ = self.finish_history_hydration();
        self.screen.borrow().total_text_lines()
    }

    /// Scan a UI chunk once and return the newest logical lines first.
    /// Each line shares one allocation across its hits. Preserve their
    /// left-to-right order, even when a match crosses a soft wrap.
    pub(crate) fn search_newest(
        &self,
        query: &str,
        start: usize,
        end: usize,
        limit: usize,
    ) -> TerminalSearchResults {
        let mut result = self.search_scrollback_range(query, start, end, limit);
        if !result.truncated {
            result.matches.reverse();
            for line in result
                .matches
                .chunk_by_mut(|a, b| Arc::ptr_eq(&a.text, &b.text))
            {
                line.reverse();
            }
            return result;
        }

        // The forward scan hit the cap before reaching the newest rows.
        // Revisit just this final chunk in reverse to get the correct prefix.
        // A zero limit needs only the knowledge that a hit exists.
        if limit != 0 && end - start > 1 {
            result.matches.clear();
            for line in (start..end).rev() {
                let hits = self.search_scrollback_range(
                    query,
                    line,
                    line + 1,
                    limit - result.matches.len(),
                );
                result.matches.extend(hits.matches);
                if hits.truncated {
                    break;
                }
            }
        }
        result
    }

    /// Search the retained half-open line range `[start, end)`.
    ///
    /// `max_matches` bounds retained results while still probing for one additional valid match,
    /// so a zero cap can distinguish "no later match" from truncation without retaining anything.
    pub fn search_scrollback_range(
        &self,
        query: &str,
        start: usize,
        end: usize,
        max_matches: usize,
    ) -> TerminalSearchResults {
        let _ = self.finish_history_hydration();
        let query = query.trim();
        if query.is_empty() {
            return TerminalSearchResults {
                matches: Vec::new(),
                truncated: false,
            };
        }

        let needle = query.to_ascii_lowercase();
        let screen = self.screen.borrow();
        let total = screen.total_text_lines();
        let mut matches = Vec::new();
        let mut truncated = false;
        let mut haystack = String::new();
        let _ = screen.try_for_each_logical_text_line(start, end.min(total), |line| {
            let text = line.text();
            haystack.clear();
            haystack.push_str(text);
            haystack.make_ascii_lowercase();
            let mut search_from = 0usize;
            let mut shared_text = None;
            while search_from < haystack.len() {
                let Some(relative_start) = haystack[search_from..].find(&needle) else {
                    break;
                };
                let start = search_from + relative_start;
                let end = start + needle.len();
                let (Some(start_position), Some(end_position)) =
                    (line.start_position(start), line.end_position(end))
                else {
                    search_from = end;
                    continue;
                };
                let Some((offset, viewport_line)) =
                    screen.absolute_line_to_viewport(start_position.absolute_line)
                else {
                    break;
                };
                let end_line = viewport_line
                    + end_position
                        .absolute_line
                        .saturating_sub(start_position.absolute_line);
                if start_position.absolute_line < end_position.absolute_line
                    || start_position.column < end_position.column
                {
                    if matches.len() == max_matches {
                        truncated = true;
                        return ControlFlow::Break(());
                    }
                    let text = Arc::clone(shared_text.get_or_insert_with(|| Arc::from(text)));
                    matches.push(TerminalSearchMatch {
                        offset,
                        line: viewport_line,
                        end_line,
                        start_col: start_position.column,
                        end_col: end_position.column,
                        start_byte: start,
                        end_byte: end,
                        text,
                    });
                }
                search_from = end;
            }
            ControlFlow::Continue(())
        });
        TerminalSearchResults { matches, truncated }
    }
}

impl TerminalPane {
    /// Current cursor position in the visible snapshot grid as `(row, col)`.
    pub fn cursor_position(&self) -> (usize, usize) {
        (
            usize::from(self.snapshot().cursor_row),
            usize::from(self.snapshot().cursor_col),
        )
    }

    /// Read straight from the screen rather than through [`TerminalPane::snapshot`]:
    /// `process_bytes` keeps this field current on its own, so it needs no snapshot rebuild.
    pub fn scrollback_offset(&self) -> usize {
        self.screen.borrow().scrollback_offset()
    }

    /// Whether the program in the pane draws on the alternate screen, which has no scrollback.
    pub fn is_alternate_screen(&self) -> bool {
        self.screen.borrow().is_alternate_screen()
    }

    pub fn total_scrollback_rows(&self) -> usize {
        let _ = self.finish_history_hydration();
        self.screen.borrow_mut().total_scrollback_rows()
    }

    /// Run `read` against the pane's terminal.
    ///
    /// The screen is shared (`Rc<RefCell<_>>`), so this needs no `&mut self`. It exists so code
    /// that must work against *either* a client's terminal or the session server's own copy -
    /// `capture-pane`, which both endpoints answer - can be written once against
    /// [`TerminalScreen`] instead of twice.
    pub(crate) fn with_screen_mut<R>(&self, read: impl FnOnce(&mut TerminalScreen) -> R) -> R {
        let _ = self.finish_history_hydration();
        read(&mut self.screen.borrow_mut())
    }

    /// Plain text of the current visible snapshot grid (reflecting whatever scrollback offset
    /// is currently applied), one row per line, joined with `\n`.
    pub fn capture_text(&self) -> String {
        self.snapshot().text.to_string()
    }

    /// Plain text from retained scrollback history.
    ///
    /// `lines = None` exports the full retained grid (history + live). `Some(n)` exports the
    /// trailing `n` lines. Does not mutate the pane's scrollback offset.
    pub fn capture_scrollback_text(&self, lines: Option<usize>) -> String {
        let _ = self.finish_history_hydration();
        let total = self.screen.borrow().total_text_lines();
        let start = match lines {
            None => 0,
            Some(n) => total.saturating_sub(n),
        };
        self.screen.borrow().export_text(start, total)
    }

    /// Plain text of the last shell-integration command's output, when marks are available.
    pub fn capture_last_command_output(&self) -> Option<String> {
        self.screen.borrow_mut().export_last_command_output()
    }

    /// Absolute-line semantic marks from OSC 133 (Prompt / OutputStart / OutputEnd).
    pub fn semantic_marks(&self) -> Vec<tui_lipan::SemanticMark> {
        self.screen.borrow().semantic_marks()
    }

    /// Map an absolute text line to `(scrollback_offset, viewport_row)`.
    pub fn absolute_line_to_viewport(&self, absolute: usize) -> Option<(usize, usize)> {
        self.screen.borrow().absolute_line_to_viewport(absolute)
    }

    /// Plain, right-trimmed text of a single row in the current snapshot grid, or an empty
    /// string when `row` is out of range.
    pub fn row_text(&self, row: usize) -> String {
        self.snapshot()
            .text
            .lines()
            .nth(row)
            .unwrap_or("")
            .trim_end()
            .to_string()
    }

    /// Extract selected text across retained scrollback using display columns.
    pub fn selection_display_text(
        &self,
        sel: &TerminalSelection,
        endpoint: SelectionEnd,
        trim_row_end: bool,
    ) -> String {
        self.screen
            .borrow()
            .selection_display_text(sel, endpoint, trim_row_end)
    }
}

impl TerminalPane {
    /// Mark the pane as exited locally. The server owns the PTY and is asked to kill it via a
    /// separate `Kill` RPC (see `close_pane`).
    pub fn kill(&mut self) {
        self.status = ManagedTerminalStatus::Exited(0);
    }

    /// The live working directory of the pane's shell.
    ///
    /// Server-authoritative (cross-platform plan Phase 6): the session server tracks this from
    /// shell-integration OSC reports and native process-inspection fallbacks and pushes it down via
    /// `PaneMeta`/`PaneRuntimeChanged`, rather than this client inspecting `/proc` itself - the
    /// server, not necessarily this client's host, owns the PTY and process identity.
    pub fn working_directory(&self) -> Option<String> {
        self.cwd.clone()
    }

    pub fn foreground_commands(&self) -> impl Iterator<Item = &str> {
        self.foreground_programs
            .iter()
            .map(String::as_str)
            .chain(self.foreground_program.as_deref())
    }

    /// The title the running program set via OSC 0/2 (shell `$PWD`, `vim`, etc.),
    /// trimmed and ignored when blank. `None` falls back to the pane's own label.
    pub fn title(&self) -> Option<String> {
        self.title
            .clone()
            .map(|title| title.trim().to_string())
            .filter(|title| !title.is_empty())
    }

    /// The pane's effective agent status: integration report, then explicit pane status, then
    /// detection. A detected blocked prompt still elevates over a stale quiescent `idle`/`done`
    /// report. `None` when no source currently names an agent. Shared by the sidebar and the
    /// "unseen finish" edge detector so they never disagree on what "working" means. See
    /// [`Self::is_blocked`] and [`Self::is_working`] for the same rule as predicates.
    pub fn agent_status(&self) -> Option<String> {
        if let Some(integration) = &self.agent_integration {
            return Some(integration.state.as_str().to_string());
        }
        crate::session::protocol::effective_agent_status(
            self.reported_status.as_ref(),
            self.detected_agent.as_ref(),
        )
        .map(str::to_string)
    }

    /// Whether an agent runs here: detected on screen, integrated, or publishing an agent row. A
    /// bare `rozi status` names a generic activity, so [`Self::agent_status`] alone cannot tell.
    pub fn has_agent(&self) -> bool {
        self.detected_agent.is_some()
            || self.agent_integration.is_some()
            || self.published_rows.iter().any(|row| row.is_agent())
    }

    /// Whether this pane's agent is waiting on the user, under the same authority rule as
    /// [`Self::agent_status`].
    pub fn is_blocked(&self) -> bool {
        self.agent_status().is_some_and(|status| {
            status
                .trim()
                .eq_ignore_ascii_case(crate::session::protocol::pane_status::BLOCKED)
        })
    }

    /// Whether this pane's agent is actively working, under the same shared authority rule as
    /// [`Self::is_blocked`].
    pub fn is_working(&self) -> bool {
        self.agent_status().is_some_and(|status| {
            status
                .trim()
                .eq_ignore_ascii_case(crate::session::protocol::pane_status::WORKING)
        })
    }

    /// Replace the pane's published rows, recording each activity row's finish edge and what each
    /// row's last attention-worthy run cost. `finished_agents` names the agent rows whose
    /// noticed completion counts rose in this update; quiet answers leave their durations alone.
    ///
    /// Returns the keys of activity rows that just finished a run; agent rows report theirs through
    /// the server's completion counts instead. Their alerts are raised per row rather than per
    /// pane: a background tab finishing is news even while the pane is focused, because focusing
    /// the pane only ever showed the row the publisher had on screen. Edges are read from each
    /// row's *effective* status, with `integration` (the pane's report arriving in the same update)
    /// merged in.
    pub fn apply_rows(
        &mut self,
        rows: Vec<crate::session::protocol::PublishedRow>,
        integration: Option<Box<crate::session::protocol::AgentIntegrationReport>>,
        finished_agents: &[crate::session::protocol::RowKey],
    ) -> Vec<crate::session::protocol::RowKey> {
        let previous = self.effective_rows();
        self.agent_integration = integration;
        let mut finished = Vec::new();
        for raw in &rows {
            let row =
                crate::session::protocol::effective_row(raw, self.agent_integration.as_deref());
            let key = row.key();
            let before = previous.iter().find(|candidate| candidate.has_key(&key));
            let was_working = before.is_some_and(|before| {
                if row.is_agent() {
                    before
                        .status
                        .trim()
                        .eq_ignore_ascii_case(crate::session::protocol::pane_status::WORKING)
                } else {
                    !crate::session::protocol::ActivityState::from_status(&before.status)
                        .is_terminal()
                }
            });
            let state = crate::session::protocol::ActivityState::from_status(&row.status);
            let entry = self.published_row_ui.entry(key.clone()).or_default();
            if row.is_agent() {
                // An agent row's finish is the server's count, and whether it was seen is
                // `AgentAttention`'s; only what an attention-worthy run cost is kept here.
                if was_working
                    && state.is_terminal()
                    && (finished_agents.contains(&key)
                        || state == crate::session::protocol::ActivityState::Error)
                {
                    entry.last_run = row_run_age(previous_started(&previous, &key));
                }
            } else {
                if !state.is_successful_terminal() {
                    entry.finished_unseen = false;
                }
                if was_working && state.is_terminal() {
                    entry.last_run = row_run_age(previous_started(&previous, &key));
                    if state.is_successful_terminal() {
                        entry.finished_unseen = true;
                        finished.push(key);
                    }
                }
            }
        }
        // A publisher that closed a tab should not leave its row's pulse behind.
        self.published_row_ui
            .retain(|key, _| rows.iter().any(|row| row.has_key(key)));
        self.published_rows = rows;
        finished
    }

    /// The published rows as they are presented: each with the status and reason of the
    /// integration report that speaks for it. See [`crate::session::protocol::effective_row`].
    pub fn effective_rows(&self) -> Vec<crate::session::protocol::PublishedRow> {
        self.published_rows
            .iter()
            .map(|row| {
                crate::session::protocol::effective_row(row, self.agent_integration.as_deref())
            })
            .collect()
    }

    /// How long a row's current run has lasted, by the same rule as [`Self::status_age`].
    pub fn row_age(
        &self,
        row: &crate::session::protocol::PublishedRow,
    ) -> Option<std::time::Duration> {
        (!activity_is_terminal(&row.status, row.is_agent()))
            .then(|| row_run_age(row.work_started_at))
            .flatten()
    }

    /// How long this pane's active agent run has lasted, for the sidebar's duration column.
    ///
    /// The server-owned run timestamp survives detach/reattach and is deliberately preferred over
    /// the current status's `set_at`, because blocking and resuming are still one run. Wall-clock
    /// skew against a server on another host can only ever shorten the answer, never invent one,
    /// because the subtraction saturates at zero.
    pub fn status_age(&self) -> Option<std::time::Duration> {
        if self.detected_agent.is_none()
            && self.agent_integration.is_none()
            && self.reported_status.as_ref().is_some_and(|s| {
                crate::session::protocol::ActivityState::from_status(&s.value).is_terminal()
            })
        {
            return None;
        }
        if self.agent_status().as_deref().is_some_and(|status| {
            !activity_is_terminal(
                status,
                self.detected_agent.is_some() || self.agent_integration.is_some(),
            )
        }) && let Some(started_at) = self.work_started_at
        {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            return Some(std::time::Duration::from_secs(
                now.saturating_sub(started_at),
            ));
        }
        if let Some(status) = self.reported_status.as_ref() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            return Some(std::time::Duration::from_secs(
                now.saturating_sub(status.set_at),
            ));
        }
        self.status_since.map(|since| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            wall_seconds_crossed(since.elapsed(), now.subsec_nanos())
        })
    }

    pub fn status_text(&self) -> String {
        match &self.status {
            ManagedTerminalStatus::Starting => "starting".to_string(),
            ManagedTerminalStatus::Ready => format!("{}×{}", self.cols, self.rows),
            ManagedTerminalStatus::Exited(code) => format!("exited {code}"),
            ManagedTerminalStatus::Error(message) => format!("error: {message}"),
        }
    }
}

/// Split a conventional shell title into its optional user and working-directory parts.
///
/// Accepted forms are `user@host:/path`, `user@host:~/path`, and a bare absolute/tilde/Windows
/// path. Matching is deliberately narrow so application titles that merely mention a path remain
/// application titles.
pub(crate) fn shell_title_parts(title: &str) -> Option<(Option<&str>, &str)> {
    let title = title.trim();
    let (user, rest) = match title.split_once(':') {
        Some((head, rest))
            if head
                .split_once('@')
                .is_some_and(|(user, host)| !user.is_empty() && !host.is_empty())
                && !head.contains(['/', '\\', ' ']) =>
        {
            (
                head.split_once('@').map(|(user, _)| user),
                rest.trim_start(),
            )
        }
        _ => (None, title),
    };
    let bare_path = !rest.contains(char::is_whitespace)
        && (rest.starts_with('/')
            || rest.starts_with('~')
            || crate::platform::paths::is_windows_path_shape(rest));
    bare_path.then_some((user, rest))
}

pub(crate) fn sanitize_terminal_title(title: String) -> Option<String> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let title = title
        .strip_prefix("Administrator: ")
        .or_else(|| title.strip_prefix("Administrator:  "))
        .unwrap_or(title);
    let lower = title.to_ascii_lowercase();
    if lower.contains("\\windowspowershell\\") && lower.contains("powershell.exe") {
        return Some("PowerShell".to_string());
    }
    if lower.ends_with("\\pwsh.exe") || lower == "pwsh.exe" {
        return Some("PowerShell".to_string());
    }
    Some(title.chars().filter(|ch| !ch.is_control()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::{TerminalCellSize, TerminalClipboardTarget, TerminalPos};

    #[test]
    fn a_pane_screen_answers_xtversion_as_rozi() {
        let expected = format!("\x1bP>|rozi {}\x1b\\", env!("CARGO_PKG_VERSION")).into_bytes();
        let mut screen = new_terminal_screen(4, 20, 1_000);
        screen.process_bytes(b"\x1b[>0q");
        assert_eq!(screen.drain_responses(), vec![expected.clone()]);

        // The session server rebuilds a pane's screen on reset; the rebuilt one answers the same.
        let mut rebuilt = new_terminal_screen(6, 30, 5_000);
        rebuilt.process_bytes(b"\x1b[>q");
        assert_eq!(rebuilt.drain_responses(), vec![expected]);
    }

    fn png_bytes(content: CaptureContent) -> Vec<u8> {
        use base64::Engine as _;
        let CaptureContent::Png { png_base64 } = content else {
            panic!("expected a png capture, got {content:?}");
        };
        base64::engine::general_purpose::STANDARD
            .decode(png_base64)
            .expect("png capture is valid base64")
    }

    /// Width and height from a PNG's IHDR chunk.
    fn png_size(png: &[u8]) -> (u32, u32) {
        let field = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().expect("4 bytes"));
        (field(16), field(20))
    }

    #[test]
    fn capture_screen_trims_the_padding_of_visible_rows() {
        let mut screen = crate::pane::engine::screen(2, 6, 100);
        screen.process_bytes(b"\x1b[31mred\x1b[0m");
        assert!(screen.render_snapshot().text.starts_with("red   "));
        let content = capture_screen(&mut screen, None, CaptureRender::Text, None, false)
            .expect("text capture");
        assert_eq!(
            content,
            CaptureContent::Text {
                text: "red\n".to_string()
            }
        );
    }

    #[test]
    fn capture_screen_renders_the_visible_grid_as_an_ansi_document() {
        let mut screen = crate::pane::engine::screen(2, 6, 100);
        screen.process_bytes(b"\x1b[31mred\x1b[0m");
        let content = capture_screen(&mut screen, None, CaptureRender::Ansi, None, false)
            .expect("ansi capture");
        let CaptureContent::Ansi { text } = content else {
            panic!("expected an ansi capture, got {content:?}");
        };

        assert!(text.contains("\x1b[31mred"), "{text:?}");
        // A document to print, not a repaint: nothing clears or moves the reader's terminal.
        for repaint in ["\x1b[2J", "\x1b[3J", "\x1b[H", "\x1b[?25"] {
            assert!(!text.contains(repaint), "{repaint:?} in {text:?}");
        }
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn a_png_scale_multiplies_its_size_and_other_renders_refuse_one() {
        let mut screen = crate::pane::engine::screen(3, 10, 100);
        screen.process_bytes(b"hi");
        let doubled = png_bytes(
            capture_screen(&mut screen, None, CaptureRender::Png, Some(2), false).expect("png"),
        );
        assert_eq!(png_size(&doubled), (160, 96));

        for (render, scale) in [
            (CaptureRender::Ansi, Some(2)),
            (CaptureRender::Png, Some(4)),
        ] {
            let refused =
                capture_screen(&mut screen, None, render, scale, false).expect_err("refused");
            assert_eq!(refused.code, Some(ControlErrorCode::InvalidArgument));
        }
    }

    #[test]
    fn capture_screen_renders_a_png_in_the_screen_palette() {
        let mut screen = crate::pane::engine::screen(3, 10, 100);
        screen.process_bytes(b"hi");
        let plain = png_bytes(
            capture_screen(&mut screen, None, CaptureRender::Png, None, false).expect("png"),
        );
        assert!(plain.starts_with(b"\x89PNG\r\n\x1a\n"));
        // 8x16-pixel cells at scale 1.
        assert_eq!(png_size(&plain), (80, 48));

        screen.set_palette(TerminalColorPalette::new(
            Color::Rgb(1, 2, 3),
            Color::Rgb(4, 5, 6),
            [Color::Rgb(7, 8, 9); 16],
        ));
        let themed = png_bytes(
            capture_screen(&mut screen, None, CaptureRender::Png, None, false).expect("png"),
        );
        assert_ne!(plain, themed, "the theme palette colors the image");
    }

    /// `kitten icat` sends one quiet `a=T` with the PNG in base64 *without* `=` padding. Before
    /// tui-lipan 0.17.2 a pane dropped any such payload whose length needed padding: icat exited 0,
    /// nothing was drawn, and only its trailing newline was left behind.
    #[test]
    fn a_png_sent_the_way_kitten_icat_sends_it_is_placed() {
        use base64::Engine as _;

        let png = (1..16)
            .map(|width| {
                let mut png = Vec::new();
                let mut encoder = png::Encoder::new(&mut png, width, 40);
                encoder.set_color(png::ColorType::Rgb);
                let mut writer = encoder.write_header().expect("png header");
                writer
                    .write_image_data(&[255u8, 0, 0].repeat(width as usize * 40))
                    .expect("png data");
                writer.finish().expect("png end");
                png
            })
            .find(|png| !png.len().is_multiple_of(3))
            .expect("a PNG whose base64 needs padding");
        let payload = base64::engine::general_purpose::STANDARD_NO_PAD.encode(&png);
        let bytes = format!("\r\x1b[2C\x1b_Ga=T,q=2,f=100,X=4;{payload}\x1b\\\r\n");

        // The session server keeps the pixels to seed later attachments; the UI's pane decodes
        // them to draw. Both have to take the picture and move the cursor under it.
        for server in [true, false] {
            let mut screen = new_terminal_screen(6, 20, 100);
            screen.set_cell_size(TerminalCellSize {
                width: 10,
                height: 20,
            });
            screen.set_image_media_policy(GraphicsMediaPolicy::SHARED);
            screen.set_image_budget(PANE_IMAGE_BUDGET_BYTES);
            if server {
                screen.set_image_storage_enabled(true);
            }
            screen.process_bytes(bytes.as_bytes());

            let snapshot = screen.render_snapshot();
            assert_eq!(snapshot.images.len(), 1, "server={server}");
            assert_eq!(
                (snapshot.cursor_row, snapshot.cursor_col),
                (2, 0),
                "the cursor ends on the image's last row, then icat's newline, server={server}"
            );
            assert!(
                screen.drain_responses().is_empty(),
                "q=2 hears nothing, server={server}"
            );
        }
    }

    #[test]
    fn styled_captures_include_the_images_a_program_displayed() {
        use base64::Engine as _;

        // A solid red two-cell image, sent the way `kitty icat` sends one.
        let mut screen = crate::pane::engine::screen(2, 6, 100);
        screen.set_cell_size(TerminalCellSize {
            width: 10,
            height: 20,
        });
        let pixels = [255u8, 0, 0].repeat(20 * 20);
        let command = format!(
            "\x1b_Ga=T,f=24,s=20,v=20,t=d,i=1;{}\x1b\\",
            base64::engine::general_purpose::STANDARD.encode(pixels)
        );
        screen.process_bytes(command.as_bytes());

        let content = capture_screen(&mut screen, None, CaptureRender::Ansi, None, false)
            .expect("ansi capture");
        let CaptureContent::Ansi { text } = content else {
            panic!("expected an ansi capture, got {content:?}");
        };
        let first_row = text.lines().next().expect("a row");
        assert_eq!(first_row.matches('\u{2580}').count(), 2, "{first_row:?}");
        assert!(first_row.contains("38;2;255;0;0") && first_row.contains("48;2;255;0;0"));

        let with_image = png_bytes(
            capture_screen(&mut screen, None, CaptureRender::Png, None, false).expect("png"),
        );
        let mut blank = crate::pane::engine::screen(2, 6, 100);
        let without = png_bytes(
            capture_screen(&mut blank, None, CaptureRender::Png, None, false).expect("png"),
        );
        assert_ne!(with_image, without, "the image is drawn into the PNG");
    }

    #[test]
    fn styled_captures_refuse_scrollback_instead_of_dropping_its_styling() {
        let mut screen = crate::pane::engine::screen(2, 6, 100);
        for render in [
            CaptureRender::Ansi,
            CaptureRender::Png,
            CaptureRender::Spans,
        ] {
            for scrollback in [
                CaptureScrollback::Lines(10),
                CaptureScrollback::Named(CaptureScrollbackNamed::Full),
                CaptureScrollback::Named(CaptureScrollbackNamed::LastOutput),
            ] {
                let refused =
                    capture_screen(&mut screen, Some(scrollback.clone()), render, None, false)
                        .expect_err("styled capture with scrollback");
                assert_eq!(
                    refused.code,
                    Some(ControlErrorCode::InvalidArgument),
                    "{render:?} with {scrollback:?}"
                );
            }
        }
    }

    #[test]
    fn allocation_boundary_priming_preserves_terminal_semantics_and_capacity() {
        let mut primed = new_terminal_screen(5, 20, 1_000);
        let mut direct = crate::pane::engine::screen(5, 20, 1_000);
        let primed_initial = primed.render_snapshot();
        let direct_initial = direct.render_snapshot();
        assert_eq!(primed_initial.text, direct_initial.text);
        assert_eq!(primed_initial.color_lines, direct_initial.color_lines);
        assert_eq!(
            (primed_initial.cursor_row, primed_initial.cursor_col),
            (direct_initial.cursor_row, direct_initial.cursor_col)
        );
        assert_eq!(primed.total_scrollback_rows(), 0);

        for line in 0..1_010 {
            primed.process_bytes(format!("line-{line}\r\n").as_bytes());
        }
        assert_eq!(
            primed.total_scrollback_rows(),
            1_000,
            "priming must not reduce the requested scrollback"
        );
    }

    #[test]
    fn pre_output_resize_rebuilds_at_authoritative_size_even_after_spawn_is_ready() {
        let mut pane = TerminalPane::new(1_000);
        pane.bind_server_backend(1, 2);
        // SpawnResult marks the pane ready before its first output frame arrives.
        pane.status = ManagedTerminalStatus::Ready;

        assert!(pane.apply_server_resize(253, 64));
        assert!(!pane.output_seen);
        assert_eq!((pane.cols, pane.rows), (253, 64));

        for line in 0..1_070 {
            pane.process_server_output(format!("line-{line}\r\n").as_bytes());
        }
        assert_eq!(pane.screen.borrow_mut().total_scrollback_rows(), 1_000);
    }

    #[test]
    fn shell_title_parser_is_narrow_and_preserves_the_user_and_cwd() {
        assert_eq!(
            shell_title_parts("razuer@host:~/Work/Projects/rozi"),
            Some((Some("razuer"), "~/Work/Projects/rozi"))
        );
        assert_eq!(shell_title_parts("/etc/nginx"), Some((None, "/etc/nginx")));
        assert_eq!(shell_title_parts("nvim ~/src/main.rs"), None);
        assert_eq!(shell_title_parts("make: *** [all] Error 1"), None);
    }

    #[test]
    fn fresh_terminal_learns_original_user_from_its_first_shell_title() {
        let mut pane = TerminalPane::new(100);
        pane.process_server_output(b"\x1b]2;razuer@host:~\x07");
        assert_eq!(pane.original_user.as_deref(), Some("razuer"));

        pane.process_server_output(b"\x1b]2;root@host:/etc\x07");
        assert_eq!(pane.original_user.as_deref(), Some("razuer"));
    }

    #[test]
    fn has_images_follows_kitty_graphics_not_the_foreground_program() {
        let mut pane = TerminalPane::new(100);
        assert!(!pane.has_images());

        // 1x1 RGB pixel; "gICA" is `[0x80, 0x80, 0x80]` in standard base64.
        pane.process_server_output(b"\x1b_Ga=T,f=24,s=1,v=1,t=d,i=1,C=1;gICA\x1b\\");
        assert!(pane.has_images());

        pane.process_server_output(b"\x1b_Ga=d,d=A\x1b\\");
        assert!(!pane.has_images());
    }

    #[test]
    fn partial_frame_images_keep_the_base_and_toolbar_until_the_producer_compacts() {
        use base64::Engine as _;

        assert_eq!(PANE_IMAGE_BUDGET_BYTES, 200 * 1024 * 1024);

        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 2048, 2048);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::NoFilter);
        let mut writer = encoder.write_header().expect("png header");
        writer
            .write_image_data(&[0, 0, 0, 255].repeat(2048 * 2048))
            .expect("png data");
        writer.finish().expect("png end");
        let payload = base64::engine::general_purpose::STANDARD.encode(png);
        let mut pane = TerminalPane::new(100);
        assert_eq!(pane.image_budget_bytes, PANE_IMAGE_BUDGET_BYTES);
        pane.process_server_output(b"\x1b_Ga=T,f=32,s=1,v=1,i=100000,z=1,C=1,q=2;AAAA/w==\x1b\\");
        for (id, z) in [(1, 0), (2, 2)] {
            pane.process_server_output(
                format!("\x1b_Ga=T,f=100,i={id},z={z},C=1,q=2;{payload}\x1b\\").as_bytes(),
            );
        }
        let ids: Vec<_> = pane
            .snapshot()
            .images
            .iter()
            .map(|placement| placement.image_id)
            .collect();
        assert_eq!(
            ids,
            [1, 100000, 2],
            "the 32 MiB limit used to evict the persistent toolbar tile"
        );
    }

    #[test]
    fn client_image_budget_survives_server_backend_rebinds() {
        let mut pane = TerminalPane::new(100);
        pane.set_image_budget(4);

        let overflow_budget = |pane: &mut TerminalPane| {
            pane.process_server_output(b"\x1b_Ga=T,f=24,s=1,v=1,t=d,i=1,C=1;gICA\x1b\\");
            pane.process_server_output(b"\x1b_Ga=T,f=24,s=1,v=1,t=d,i=2,C=1;gICA\x1b\\");
            pane.process_server_output(b"\x1b_Ga=d,d=I,i=2;\x1b\\");
            assert!(
                !pane.has_images(),
                "the first image must have been evicted before the second was deleted"
            );
        };
        overflow_budget(&mut pane);

        pane.bind_server_backend(1, 2);
        overflow_budget(&mut pane);
    }

    /// The snapshot is rebuilt on read, so every path that changes what the pane should display
    /// must leave the screen dirty. A write path that forgets would show stale content until
    /// something else happened to dirty the screen — the failure mode this whole design risks.
    #[test]
    fn every_write_path_is_reflected_without_an_explicit_rebuild() {
        let mut pane = TerminalPane::new(100);

        pane.process_server_output(b"first-line\r\n");
        assert!(
            pane.snapshot().text.contains("first-line"),
            "output must reach the snapshot"
        );

        // Reading twice with no intervening write is the cached path, and must agree.
        let sequence = pane.snapshot().sequence;
        assert_eq!(
            pane.snapshot().sequence,
            sequence,
            "cached read must be stable"
        );

        pane.process_server_output(b"second-line\r\n");
        let after = pane.snapshot();
        assert!(after.text.contains("second-line"));
        assert!(
            after.sequence > sequence,
            "new output must advance the snapshot sequence"
        );

        assert!(pane.apply_server_resize(40, 10));
        assert_eq!(pane.snapshot().color_lines.len(), 10, "resize must reshape");

        // Drive enough lines to build history, then scroll into it.
        for i in 0..40 {
            pane.process_server_output(format!("hist-{i}\r\n").as_bytes());
        }
        assert!(pane.set_scrollback(5));
        assert_eq!(
            pane.snapshot().scrollback_offset,
            5,
            "scrollback moves must reach the snapshot"
        );
    }

    #[test]
    fn sanitizes_verbose_elevated_windows_powershell_title() {
        assert_eq!(
            sanitize_terminal_title(
                r"Administrator: C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe - C:\Users\Razuer\Downloads".to_string()
            ),
            Some("PowerShell".to_string())
        );
        assert_eq!(
            sanitize_terminal_title(" nvim - src/main.rs ".to_string()),
            Some("nvim - src/main.rs".to_string())
        );
    }

    #[test]
    fn take_bell_uses_a_watermark() {
        let mut pane = TerminalPane::new(100);
        assert!(!pane.take_bell());
        pane.process_server_output(b"\x07");
        assert!(pane.take_bell());
        assert!(!pane.take_bell());
    }

    #[test]
    fn client_discards_semantic_events_after_recording_marks() {
        let mut pane = TerminalPane::new(100);
        pane.process_server_output(b"\x1b]133;A\x07");

        assert!(pane.screen.borrow_mut().drain_semantic_events().is_empty());
        assert!(!pane.semantic_marks().is_empty());
    }

    #[test]
    fn client_returns_child_osc52_store_requests() {
        let mut pane = TerminalPane::new(100);

        let output = pane.process_server_output(b"\x1b]52;c;aGVsbG8=\x07");

        assert_eq!(output.clipboard_events.len(), 1);
        assert_eq!(
            output.clipboard_events[0].target,
            TerminalClipboardTarget::Clipboard
        );
        assert_eq!(output.clipboard_events[0].text, "hello");
    }

    #[test]
    fn binding_server_backend_preserves_configured_scrollback_limit() {
        let mut pane = TerminalPane::new(3);
        pane.bind_server_backend(1, 1);
        pane.apply_server_resize(20, 5);
        for i in 0..20 {
            pane.process_server_output(format!("line-{i}\r\n").as_bytes());
        }

        assert!(pane.screen.borrow_mut().total_text_lines() <= 8);
    }

    #[test]
    fn binding_a_different_backend_generation_clears_reported_status() {
        let mut pane = TerminalPane::new(100);
        pane.bind_session(1, 2);
        pane.reported_status = Some(crate::session::protocol::PaneStatus {
            value: "working".into(),
            reason: None,
            set_at: 1,
        });

        pane.bind_session(1, 2);
        assert!(pane.reported_status.is_some());
        pane.bind_session(1, 3);
        assert!(pane.reported_status.is_none());
    }

    #[test]
    fn status_age_uses_the_server_run_start_across_active_statuses() {
        let mut pane = TerminalPane::new(100);
        pane.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("opencode", "OpenCode").into(),
            state: crate::session::protocol::DetectedAgentState::Working,
        });
        pane.work_started_at = Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                .saturating_sub(120),
        );
        pane.reported_status = Some(crate::session::protocol::PaneStatus {
            value: "blocked".into(),
            reason: None,
            set_at: 1,
        });

        assert!(pane.status_age().unwrap() >= std::time::Duration::from_secs(120));
        pane.reported_status.as_mut().unwrap().value = "working".into();
        assert!(pane.status_age().unwrap() >= std::time::Duration::from_secs(120));
    }

    #[test]
    fn local_status_age_counts_wall_clock_seconds_crossed() {
        let ms = std::time::Duration::from_millis;
        // Started 0.4s into a second, read 0.3s into the next: one boundary crossed.
        assert_eq!(super::wall_seconds_crossed(ms(900), 300_000_000), ms(1000));
        // Started and read within the same second.
        assert_eq!(super::wall_seconds_crossed(ms(200), 300_000_000), ms(0));
        // Exactly on a boundary at both ends.
        assert_eq!(super::wall_seconds_crossed(ms(2000), 0), ms(2000));
        // A whole-second age read mid-second keeps its value.
        assert_eq!(
            super::wall_seconds_crossed(ms(90_000), 500_000_000),
            ms(90_000)
        );
    }

    #[test]
    fn agent_alert_predicates_prefer_reported_status_and_accept_each_source() {
        let mut pane = TerminalPane::new(100);
        pane.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("opencode", "OpenCode").into(),
            state: crate::session::protocol::DetectedAgentState::Blocked,
        });
        assert!(pane.is_blocked());
        assert!(!pane.is_working());

        pane.detected_agent.as_mut().unwrap().state =
            crate::session::protocol::DetectedAgentState::Working;
        assert!(!pane.is_blocked());
        assert!(pane.is_working());

        pane.detected_agent.as_mut().unwrap().state =
            crate::session::protocol::DetectedAgentState::Blocked;
        pane.reported_status = Some(crate::session::protocol::PaneStatus {
            value: " Working ".into(),
            reason: None,
            set_at: 1,
        });
        assert!(!pane.is_blocked());
        assert!(pane.is_working());

        for value in ["idle", "done"] {
            pane.reported_status.as_mut().unwrap().value = value.into();
            assert!(pane.is_blocked(), "detected prompt elevates stale {value}");
            assert!(!pane.is_working());
            assert_eq!(pane.agent_status().as_deref(), Some("blocked"));
        }

        pane.detected_agent = None;
        pane.reported_status.as_mut().unwrap().value = "BLOCKED".into();
        assert!(pane.is_blocked());
        assert!(!pane.is_working());
    }

    #[test]
    fn integration_state_is_authoritative_for_live_alerts() {
        let mut pane = TerminalPane::new(100);
        pane.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("claude", "Claude Code").into(),
            state: crate::session::protocol::DetectedAgentState::Idle,
        });
        pane.agent_integration = Some(Box::new(crate::session::protocol::AgentIntegrationReport {
            unless_quiet: None,
            integration: "hook-a".into(),
            identity: crate::session::protocol::AgentIdentity::new("claude", "Claude Code"),
            reference: crate::session::protocol::AgentRef {
                pane: crate::session::protocol::PaneRef {
                    session_instance: crate::session::protocol::SessionInstanceId::for_test(
                        "server",
                    ),
                    pane_id: 3,
                    generation: 7,
                },
                slot: None,
                incarnation: 1,
            },
            state: crate::session::protocol::AgentState::Blocked,
            reason: None,
            native_session: None,
            seq: 1,
            reported_at_unix_ms: 42,
        }));

        assert_eq!(pane.agent_status().as_deref(), Some("blocked"));
        assert!(pane.is_blocked());
        assert!(!pane.is_working());
    }

    #[test]
    fn streaming_search_matches_owned_export_without_mutating_offset() {
        let mut pane = TerminalPane::new(50);
        pane.apply_server_resize(10, 4);
        // Drive enough lines to push content into history.
        for i in 0..12 {
            pane.process_server_output(format!("line-{i}\r\n").as_bytes());
        }
        let offset_before = pane.scrollback_offset();
        let matches = pane.search_scrollback("line-1");
        let expected = {
            let screen = pane.screen.borrow();
            let total = screen.total_text_lines();
            let needle = "line-1".to_ascii_lowercase();
            let mut expected = Vec::new();
            for (absolute, text) in screen.text_lines(0, total).into_iter().enumerate() {
                let Some((offset, line)) = screen.absolute_line_to_viewport(absolute) else {
                    continue;
                };
                let haystack = text.to_ascii_lowercase();
                let mut search_from = 0;
                while let Some(relative) = haystack[search_from..].find(&needle) {
                    let start = search_from + relative;
                    let end = start + needle.len();
                    let spans = [Span::new(text.as_str())];
                    let start_col = tui_lipan::utils::spans::char_col_to_display_col(
                        &spans,
                        text[..start].chars().count(),
                    );
                    let end_col = tui_lipan::utils::spans::char_col_to_display_col(
                        &spans,
                        text[..end].chars().count(),
                    );
                    if start_col < end_col {
                        expected.push((offset, line, start_col, end_col, text.clone()));
                    }
                    search_from = end;
                }
            }
            expected
        };
        assert!(!matches.is_empty());
        assert!(matches.iter().any(|m| m.text.contains("line-1")));
        assert_eq!(
            matches
                .iter()
                .map(|matched| (
                    matched.offset,
                    matched.line,
                    matched.start_col,
                    matched.end_col,
                    matched.text.to_string(),
                ))
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(pane.scrollback_offset(), offset_before);

        let full = pane.capture_scrollback_text(None);
        assert!(full.contains("line-0"));
        assert!(full.contains("line-11"));
        let last_two = pane.capture_scrollback_text(Some(2));
        assert!(last_two.lines().count() <= 2);

        let mut wide = TerminalPane::new(20);
        wide.apply_server_resize(20, 2);
        wide.process_server_output("你 alpha\r\n".as_bytes());
        assert!(
            wide.search_scrollback("alpha")
                .iter()
                .any(|matched| matched.start_col == 3 && matched.end_col == 8)
        );
    }

    #[test]
    fn repeated_hits_share_one_line_allocation() {
        let mut pane = TerminalPane::new(10);
        pane.apply_server_resize(40, 2);
        pane.process_server_output(b"hit HIT hit\r\n");

        let matches = pane.search_scrollback("hit");

        assert_eq!(matches.len(), 3);
        assert!(Arc::ptr_eq(&matches[0].text, &matches[1].text));
        assert!(Arc::ptr_eq(&matches[1].text, &matches[2].text));
        assert_eq!(
            matches
                .iter()
                .map(|matched| (matched.start_col, matched.end_col))
                .collect::<Vec<_>>(),
            [(0, 3), (4, 7), (8, 11)]
        );
    }

    #[test]
    fn range_partitioning_matches_full_search_and_zero_cap_probes_extra_hits() {
        let mut pane = TerminalPane::new(50);
        pane.apply_server_resize(24, 4);
        pane.process_server_output(
            b"zero needle needle\r\none\r\ntwo needle\r\nthree\r\nfour needle\r\n",
        );
        let total = pane.search_line_count();
        let full = pane.search_scrollback("needle");
        let mut partitioned = Vec::new();
        for (start, end) in [(0, 1), (1, 3), (3, total)] {
            let result = pane.search_scrollback_range("needle", start, end, usize::MAX);
            assert!(!result.truncated);
            partitioned.extend(result.matches);
        }
        assert_eq!(partitioned, full);

        let with_hit = pane.search_scrollback_range("needle", 0, 1, 0);
        assert!(with_hit.matches.is_empty());
        assert!(with_hit.truncated);
        let without_hit = pane.search_scrollback_range("needle", 1, 2, 0);
        assert!(without_hit.matches.is_empty());
        assert!(!without_hit.truncated);
    }

    #[test]
    fn search_joins_soft_wrapped_rows_and_maps_match_endpoints() {
        let mut pane = TerminalPane::new(10);
        pane.apply_server_resize(5, 4);
        pane.process_server_output(b"abcdefgh");

        let matches = pane.search_scrollback("efg");

        assert_eq!(matches.len(), 1);
        let matched = &matches[0];
        assert_eq!(matched.text.as_ref(), "abcdefgh");
        assert_eq!(matched.end_line, matched.line + 1);
        assert_eq!((matched.start_col, matched.end_col), (4, 2));
        assert_eq!((matched.start_byte, matched.end_byte), (4, 7));
    }

    #[test]
    fn search_folds_ascii_only_and_keeps_non_ascii_case_sensitive() {
        let mut pane = TerminalPane::new(10);
        pane.apply_server_resize(40, 2);
        pane.process_server_output("Äbc äBC ABC abc\r\n".as_bytes());

        let ascii = pane.search_scrollback("aBc");
        assert_eq!(ascii.len(), 2);
        assert_eq!(
            ascii
                .iter()
                .map(|matched| matched.start_col)
                .collect::<Vec<_>>(),
            [8, 12]
        );

        let upper_non_ascii = pane.search_scrollback("ÄBC");
        assert_eq!(upper_non_ascii.len(), 1);
        assert_eq!(upper_non_ascii[0].start_col, 0);
        let lower_non_ascii = pane.search_scrollback("äbc");
        assert_eq!(lower_non_ascii.len(), 1);
        assert_eq!(lower_non_ascii[0].start_col, 4);
    }

    #[test]
    fn search_columns_preserve_combining_wide_and_control_cell_widths() {
        let mut pane = TerminalPane::new(10);
        pane.apply_server_resize(40, 2);
        pane.process_server_output("a\u{301}你\u{7}needle\r\n".as_bytes());
        let matches = pane.search_scrollback("needle");
        assert_eq!(matches.len(), 1);
        assert_eq!((matches[0].start_col, matches[0].end_col), (3, 9));
    }

    #[test]
    fn selection_display_text_spans_history_and_uses_display_columns() {
        let mut pane = TerminalPane::new(20);
        pane.apply_server_resize(20, 2);
        pane.process_server_output("a你b\r\n".as_bytes());
        pane.process_server_output("line-2\r\n".as_bytes());
        pane.process_server_output("line-3\r\n".as_bytes());

        let wide = TerminalSelection {
            anchor: TerminalPos { line: 0, col: 0 },
            cursor: TerminalPos { line: 0, col: 2 },
        };
        assert_eq!(
            pane.selection_display_text(&wide, SelectionEnd::Inclusive, true),
            "a你"
        );

        let spanning = TerminalSelection {
            anchor: TerminalPos { line: 1, col: 0 },
            cursor: TerminalPos { line: 2, col: 5 },
        };
        assert_eq!(
            pane.selection_display_text(&spanning, SelectionEnd::Inclusive, true),
            "line-2\nline-3"
        );
    }

    /// A pane decodes the kitty graphics the child writes, and sizes the result against the host
    /// cell rather than a guess - the wiring the server's PTY reports to the child in pixels.
    #[test]
    fn kitty_graphics_from_the_child_become_a_placement() {
        let mut pane = TerminalPane::new(100);
        pane.apply_server_resize(40, 20);
        let cell = tui_lipan::host_cell_size();
        assert_eq!(pane.screen.borrow().cell_size(), cell);

        // Two cells wide by three tall, in whatever the host's cell happens to be. All-zero RGB
        // keeps the base64 trivial (`A` per 6 bits) so the test needs no encoder.
        let (width, height) = (u32::from(cell.width) * 2, u32::from(cell.height) * 3);
        let payload = "A".repeat((width * height * 4) as usize);
        pane.process_server_output(
            format!("\x1b_Ga=T,f=24,s={width},v={height},t=d,i=1;{payload}\x1b\\").as_bytes(),
        );

        let snapshot = pane.screen.borrow_mut().render_snapshot();
        assert_eq!(snapshot.images.len(), 1);
        assert_eq!((snapshot.images[0].rows, snapshot.images[0].cols), (3, 2));
        // The escape is consumed, not painted.
        assert!(!snapshot.text.contains("_Ga="));
    }
}
