use std::collections::VecDeque;
use std::time::Duration;

use tui_lipan::core::event::MouseKind;
use tui_lipan::host::ServiceResult;
use tui_lipan::prelude::*;
use tui_lipan::{ClipboardContent, ForwardedMouseEvent, TerminalInputKind};

use crate::AppRoot;
use crate::pane::id::PaneId;
use crate::pane::lifecycle::{find_pane_in_namespace_mut, find_pane_mut};
use crate::pane::pty_events::notifications::{Notified, input_blocked};

/// Orders input for this PTY while one or more host clipboard reads are pending.
#[derive(Default)]
pub(crate) struct PendingPasteQueue {
    next_ticket: u64,
    entries: VecDeque<PendingPaneInput>,
}

enum PendingPaneInput {
    Read(u64),
    Ready(ReadyPaneInput),
}

pub(crate) enum ReadyPaneInput {
    Clipboard(ServiceResult<Option<ClipboardContent>>),
    Bytes(Vec<u8>),
}

impl PendingPasteQueue {
    pub(crate) fn reserve_read(&mut self) -> u64 {
        self.next_ticket = self.next_ticket.wrapping_add(1);
        self.entries
            .push_back(PendingPaneInput::Read(self.next_ticket));
        self.next_ticket
    }

    pub(crate) fn complete_read(
        &mut self,
        ticket: u64,
        answer: ServiceResult<Option<ClipboardContent>>,
    ) -> Vec<ReadyPaneInput> {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| matches!(entry, PendingPaneInput::Read(pending) if *pending == ticket))
        else {
            return Vec::new();
        };
        *entry = PendingPaneInput::Ready(ReadyPaneInput::Clipboard(answer));

        let mut ready = Vec::new();
        while let Some(PendingPaneInput::Ready(_)) = self.entries.front() {
            if let Some(PendingPaneInput::Ready(item)) = self.entries.pop_front() {
                ready.push(item);
            }
        }
        ready
    }

    pub(crate) fn reset(&mut self) {
        self.entries.clear();
    }
}

fn send_or_queue_bytes(
    pane: &mut crate::state::Pane,
    client: &crate::session::client::SessionClient,
    id: PaneId,
    local: bool,
    bytes: Vec<u8>,
) {
    let queue = &mut pane.terminal.pending_paste_queue.entries;
    if !queue.is_empty() {
        queue.push_back(PendingPaneInput::Ready(ReadyPaneInput::Bytes(bytes)));
    } else {
        client.send_input(id, pane.pty_generation, local, bytes);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PressedKeyId {
    physical: Option<tui_lipan::PhysicalKey>,
    code: KeyCode,
}

impl PressedKeyId {
    fn from_key(key: KeyEvent) -> Self {
        match key.physical {
            Some(physical) => Self {
                physical: Some(physical),
                code: KeyCode::Unidentified,
            },
            None => Self {
                physical: None,
                code: unshifted_key_code(key.code),
            },
        }
    }
}

/// Mirror `TerminalKeyEncoder`'s unshifted key matching so releasing Shift before a character key
/// still resolves the same pressed-key record.
fn unshifted_key_code(code: KeyCode) -> KeyCode {
    match code {
        KeyCode::Char(ch) => KeyCode::Char(ch.to_lowercase().next().unwrap_or(ch)),
        KeyCode::BackTab => KeyCode::Tab,
        code => code,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PressedPaneTarget {
    id: PaneId,
    local: bool,
    generation: u64,
    epoch: u64,
}

/// Tracks which pane identities received each physical key press so its release reaches those
/// exact destinations even if pane synchronization or workspace focus changes before release.
#[derive(Default)]
pub(crate) struct PressedKeyTargets {
    entries: Vec<(PressedKeyId, Vec<PressedPaneTarget>)>,
}

impl PressedKeyTargets {
    fn record(&mut self, key: KeyEvent, targets: Vec<PressedPaneTarget>) {
        if targets.is_empty() {
            return;
        }
        let id = PressedKeyId::from_key(key);
        if let Some((_, existing)) = self
            .entries
            .iter_mut()
            .find(|(entry_id, _)| *entry_id == id)
        {
            for target in targets {
                if !existing.contains(&target) {
                    existing.push(target);
                }
            }
        } else {
            self.entries.push((id, targets));
        }
    }

    fn take(&mut self, key: KeyEvent) -> Vec<PressedPaneTarget> {
        let id = PressedKeyId::from_key(key);
        self.entries
            .iter()
            .position(|(entry_id, _)| *entry_id == id)
            .map(|index| self.entries.swap_remove(index).1)
            .unwrap_or_default()
    }
}

pub(crate) fn forward_key_to_pane(ctx: &mut Context<AppRoot>, id: PaneId, key: KeyEvent) -> Update {
    if key.is_dispatched()
        && let Some(update) = crate::ops::session::handle_offline_session_key(ctx, key)
    {
        return update;
    }
    if key.kind == tui_lipan::KeyEventKind::Release {
        return forward_key_release(ctx, key);
    }
    let track_press = key.kind == tui_lipan::KeyEventKind::Press;
    let mut pressed = Vec::new();
    let update = forward_keyboard_input(
        ctx,
        id,
        key.is_dispatched(),
        |terminal| {
            let modes = terminal.screen_handle().key_modes();
            terminal.key_encoder.encode(key, modes)
        },
        track_press.then_some(&mut pressed),
    );
    if track_press {
        ctx.state.pressed_key_targets.record(key, pressed);
    }
    update
}

fn forward_key_release(ctx: &mut Context<AppRoot>, key: KeyEvent) -> Update {
    let targets = ctx.state.pressed_key_targets.take(key);
    let allowed = ctx.state.pane_input_block_reason().is_none();
    let current_epoch = ctx.state.runtime_epoch;
    for target in targets {
        if !target.local && target.epoch != current_epoch {
            continue;
        }
        let client = ctx.state.pty_client_in_namespace(target.id, target.local);
        let Some(pane) = find_pane_in_namespace_mut(&mut ctx.state, target.id, target.local)
            .filter(|pane| pane.pty_generation == target.generation && !pane.closing)
        else {
            continue;
        };
        let modes = pane.terminal.screen_handle().key_modes();
        if let Some(bytes) = pane.terminal.key_encoder.encode(key, modes)
            && allowed
            && let Some(client) = client
        {
            send_or_queue_bytes(pane, &client, target.id, target.local, bytes);
        }
    }
    Update::none()
}

/// Send the result of the keyboard route to each destination. Their input modes may differ.
fn forward_keyboard_input(
    ctx: &mut Context<AppRoot>,
    source: PaneId,
    typing: bool,
    mut encode: impl FnMut(&mut crate::pane::TerminalPane) -> Option<Vec<u8>>,
    mut record_pressed: Option<&mut Vec<PressedPaneTarget>>,
) -> Update {
    if let Some(blocked) = input_blocked(ctx) {
        return blocked.notified.update();
    }
    if typing {
        crate::ops::focus::acknowledge_pane_input(&mut ctx.state, source);
    }
    let epoch = ctx.state.runtime_epoch;
    let mut repaint = false;
    for id in synchronized_key_targets(&ctx.state, source) {
        let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
        let scratch = crate::scratchpad::contains(&ctx.state, id);
        let client = ctx.state.pty_client_for_pane(id);
        if typing && !scratch {
            ctx.state.current_mut().engaged = true;
        }
        let Some(pane) = find_pane_mut(&mut ctx.state, id) else {
            continue;
        };
        if let Some(client) = client {
            if let Some(bytes) = encode(&mut pane.terminal) {
                if let Some(pressed) = record_pressed.as_deref_mut() {
                    pressed.push(PressedPaneTarget {
                        id,
                        local,
                        generation: pane.pty_generation,
                        epoch,
                    });
                }
                send_or_queue_bytes(pane, &client, id, local, bytes);
                if typing && pane.terminal.set_scrollback(0) {
                    repaint = true;
                }
            }
        } else if typing {
            pane.terminal.status = ManagedTerminalStatus::Error("session disconnected".into());
            repaint = true;
        }
    }
    if repaint {
        Update::full()
    } else {
        Update::none()
    }
}

/// Send raw bytes (paste payloads, user `Send` commands, control-socket text) to a pane's shell
/// through the session server. Returns an error string when no client is connected.
pub(crate) fn send_pane_bytes(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    bytes: Vec<u8>,
) -> std::result::Result<(), String> {
    let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
    send_pane_bytes_inner(ctx, id, local, bytes, true)
}

/// Send raw bytes directly to a pane's PTY without re-queuing behind later pending clipboard reads.
pub(crate) fn send_pane_bytes_now(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    local: bool,
    bytes: Vec<u8>,
) -> std::result::Result<(), String> {
    send_pane_bytes_inner(ctx, id, local, bytes, false)
}

fn send_pane_bytes_inner(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    local: bool,
    bytes: Vec<u8>,
    respect_paste_queue: bool,
) -> std::result::Result<(), String> {
    if let Some(blocked) = input_blocked(ctx) {
        return Err(blocked.reason);
    }
    let scratch = local && crate::scratchpad::contains(&ctx.state, id);
    let client = ctx.state.pty_client_in_namespace(id, local);
    if !scratch {
        ctx.state.current_mut().engaged = true;
    }
    let Some(pane) = find_pane_in_namespace_mut(&mut ctx.state, id, local) else {
        return Ok(());
    };
    let Some(client) = client else {
        pane.terminal.status = ManagedTerminalStatus::Error("session disconnected".into());
        return Err("session disconnected".to_string());
    };
    if respect_paste_queue {
        send_or_queue_bytes(pane, &client, id, local, bytes);
    } else {
        client.send_input(id, pane.pty_generation, local, bytes);
    }
    Ok(())
}

pub(crate) fn synchronized_key_targets(state: &crate::state::State, source: PaneId) -> Vec<PaneId> {
    if crate::scratchpad::contains(state, source) {
        return vec![source];
    }
    let workspace = state.current().active_workspace_ref();
    if !workspace.synchronized {
        return vec![source];
    }
    if !workspace
        .panes
        .iter()
        .any(|pane| pane.id == source && !pane.floating && !pane.closing)
    {
        return vec![source];
    }
    workspace
        .panes
        .iter()
        .filter(|pane| !pane.floating && !pane.closing)
        .map(|pane| pane.id)
        .collect()
}

pub(crate) fn handle_pane_input(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    input: TerminalInputEvent,
) -> Update {
    match input.kind {
        // Msg::PaneKey runs Rozi's mode handling and encodes for each synchronized pane.
        TerminalInputKind::Key => return Update::none(),
        TerminalInputKind::Text => {
            if ctx.state.mode != crate::state::Mode::Normal {
                return Update::none();
            }
            return forward_keyboard_input(ctx, id, true, |_| Some(input.bytes.to_vec()), None);
        }
        TerminalInputKind::Paste => return paste_pane_bytes(ctx, id, input.bytes.to_vec()),
        TerminalInputKind::FocusIn | TerminalInputKind::FocusOut => {}
    }
    if let Some(blocked) = input_blocked(ctx) {
        return blocked.notified.update();
    }
    let client = ctx.state.pty_client_for_pane(id);
    let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
    if let Some(pane) = find_pane_mut(&mut ctx.state, id) {
        if let Some(client) = client {
            client.send_input(id, pane.pty_generation, local, input.bytes.to_vec());
        } else {
            pane.terminal.status = ManagedTerminalStatus::Error("session disconnected".into());
            return Update::full();
        }
    }
    Update::none()
}

/// Admit a user paste before changing engagement, attention, or the visible scroll position.
/// Focus reports do not pass through this path because they are not user input.
/// Returns the connected client and whether attention or scrollback changed.
pub(crate) fn prepare_pane_paste_in_namespace(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    local: bool,
) -> std::result::Result<(crate::session::client::SessionClient, bool), Update> {
    // Copy mode owns the pane: like its keys, a middle-click or right-click paste reaches neither
    // the program nor the live view.
    if ctx
        .state
        .copy_mode
        .as_ref()
        .is_some_and(|copy| copy.target == id)
    {
        return Err(Update::none());
    }
    if let Some(blocked) = input_blocked(ctx) {
        return Err(blocked.notified.update());
    }
    if crate::pane::lifecycle::find_pane_in_namespace(&ctx.state, id, local).is_none() {
        return Err(Update::none());
    }
    let Some(client) = ctx.state.pty_client_in_namespace(id, local) else {
        if let Some(pane) =
            crate::pane::lifecycle::find_pane_in_namespace_mut(&mut ctx.state, id, local)
        {
            pane.terminal.status = ManagedTerminalStatus::Error("session disconnected".into());
        }
        crate::pane::pty_events::notify_error(ctx, "Paste failed", "session disconnected");
        return Err(Update::full());
    };
    // Only accepted input in the session itself counts; scratch panes are client-local.
    if !local {
        ctx.state.current_mut().engaged = true;
    }
    let acknowledged =
        crate::ops::focus::acknowledge_pane_input_in_namespace(&mut ctx.state, id, local);
    let scrolled = crate::pane::lifecycle::find_pane_in_namespace_mut(&mut ctx.state, id, local)
        .is_some_and(|pane| pane.terminal.set_scrollback(0));
    Ok((client, acknowledged || scrolled))
}

pub(crate) fn paste_pane_bytes(ctx: &mut Context<AppRoot>, id: PaneId, bytes: Vec<u8>) -> Update {
    let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
    paste_pane_bytes_in_namespace(ctx, id, local, bytes)
}

pub(crate) fn paste_pane_bytes_in_namespace(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    local: bool,
    bytes: Vec<u8>,
) -> Update {
    paste_pane_bytes_inner(ctx, id, local, bytes, true)
}

pub(crate) fn paste_pane_bytes_in_namespace_now(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    local: bool,
    bytes: Vec<u8>,
) -> Update {
    paste_pane_bytes_inner(ctx, id, local, bytes, false)
}

fn paste_pane_bytes_inner(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    local: bool,
    bytes: Vec<u8>,
    respect_paste_queue: bool,
) -> Update {
    let (client, repaint) = match prepare_pane_paste_in_namespace(ctx, id, local) {
        Ok(accepted) => accepted,
        Err(update) => return update,
    };
    let pane = crate::pane::lifecycle::find_pane_in_namespace_mut(&mut ctx.state, id, local)
        .expect("accepted paste has a pane");
    if respect_paste_queue {
        send_or_queue_bytes(pane, &client, id, local, bytes);
    } else {
        client.send_input(id, pane.pty_generation, local, bytes);
    }
    if repaint {
        Update::full()
    } else {
        Update::none()
    }
}

pub(crate) fn handle_pane_mouse(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    event: ForwardedMouseEvent,
) -> Update {
    // A pane running mouse tracking consumes forwarded events before this pane's `MouseRegion`.
    // The framework bubbles a left press that only focuses the terminal, but other focus-bearing
    // reports (right press, drag, scroll) arrive here after it has moved its own focus. Reconciling
    // from it keeps the two focus models together without turning plain motion into hover-focus
    // against the user's config.
    // The press half of this click was consumed to dismiss hint mode; the release completes the
    // same click and is consumed with it, rather than reaching the child or pulling focus along.
    if std::mem::take(&mut ctx.state.consumed_pointer_click) {
        return Update::none();
    }
    // Clicking or scrolling a pane answers its mark. A mouse-tracking child consumes these
    // interactions, so the forwarded report is the only sign of them. Pointer motion and button
    // releases leave marks intact.
    let acknowledged = matches!(
        event.kind,
        MouseKind::Down(_) | MouseKind::ScrollUp | MouseKind::ScrollDown
    ) && crate::ops::focus::acknowledge_pane_input(&mut ctx.state, id);
    // Forwarded activity also means the pointer is over this pane, so re-apply the hover policy.
    let hover = crate::ops::focus::hover_focus_pane(ctx, id, event.mods);
    let hover = if acknowledged { Update::full() } else { hover };
    if let Some(blocked) = input_blocked(ctx) {
        // Pointer motion arrives continuously; a renewed rejection draws nothing new, so fall back
        // to whatever focus already asked for.
        return match blocked.notified {
            Notified::Pushed => Update::full(),
            Notified::Renewed => hover,
        };
    }

    let client = ctx.state.pty_client_for_pane(id);
    let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
    let interval = crate::pane::pty_events::pointer_flow::interval_for_frame_rate(
        ctx.state.runtime_frame_rate(),
    );
    let mut hold = None;
    if let Some(pane) = find_pane_mut(&mut ctx.state, id) {
        if let Some(client) = client {
            // Motion is sampled at the active client frame cadence; state changes always go. See
            // `pty_events::pointer_flow`.
            if let Some(bytes) = pane.terminal.pointer_flow.admit(event, interval) {
                client.send_continuous_input(id, pane.pty_generation, local, bytes);
            } else {
                hold = pane.terminal.pointer_flow.arm(interval);
            }
        } else {
            pane.terminal.status = ManagedTerminalStatus::Error("session disconnected".into());
            return Update::full();
        }
    }
    if let Some(after) = hold {
        arm_pointer_flow(ctx, id, after);
    }
    hover
}

/// Ask to be woken when a pane's next pointer-motion interval begins.
pub(crate) fn arm_pointer_flow(ctx: &mut Context<AppRoot>, id: PaneId, after: Duration) {
    if let Some(link) = ctx.state.command_link.clone() {
        link.send_after(after, crate::Msg::PointerFlowTick(id));
    }
}

/// A pane's pointer wakeup fired. Forward its newest held position when the cadence permits.
pub(crate) fn pointer_flow_tick(ctx: &mut Context<AppRoot>, id: PaneId) -> Update {
    use crate::pane::pty_events::pointer_flow::Paced;

    let client = ctx.state.pty_client_for_pane(id);
    let local = crate::pane::lifecycle::pane_is_local(&ctx.state, id);
    let interval = crate::pane::pty_events::pointer_flow::interval_for_frame_rate(
        ctx.state.runtime_frame_rate(),
    );
    let mut retry = None;
    if let Some(pane) = find_pane_mut(&mut ctx.state, id) {
        match pane.terminal.pointer_flow.paced(interval) {
            Paced::Send(bytes) => {
                if let Some(client) = client {
                    client.send_continuous_input(id, pane.pty_generation, local, bytes);
                }
            }
            Paced::Retry(after) => retry = Some(after),
            Paced::Idle => {}
        }
    }
    if let Some(after) = retry {
        arm_pointer_flow(ctx, id, after);
    }
    // Nothing here changes what is on screen: the child may draw in response to the report.
    Update::none()
}

pub(crate) fn handle_pane_scroll(ctx: &mut Context<AppRoot>, id: PaneId, offset: usize) -> Update {
    let acknowledged = crate::ops::focus::acknowledge_pane_input(&mut ctx.state, id);
    let scrolled =
        find_pane_mut(&mut ctx.state, id).is_some_and(|pane| pane.terminal.set_scrollback(offset));
    if scrolled {
        crate::input::copy_mode::follow_scroll(ctx, id, offset);
    }
    if acknowledged || (scrolled && scroll_offset_shapes_view(&ctx.state, id)) {
        Update::full()
    } else if scrolled {
        // The terminal reads its screen at paint time, so a moved offset needs no `view()`. A
        // fast wheel or scrollbar drag lands here once per pointer report, and rebuilding every
        // pane, the workbar, and the sidebar for each one is what made scrolling cost half a core.
        Update::paint()
    } else {
        Update::none()
    }
}

/// Whether the view itself reads what `id` shows, so moving its scrollback needs a rebuild rather
/// than a repaint. Search highlights, hint labels, and the copy-mode cursor are all placed in the
/// rows on screen.
fn scroll_offset_shapes_view(state: &crate::state::State, id: PaneId) -> bool {
    let searched = state
        .search
        .as_ref()
        .is_some_and(|search| search.matches.iter().any(|matched| matched.pane == id));
    let hinted = state
        .hint_mode
        .as_ref()
        .is_some_and(|hints| hints.target == id);
    let copying = state
        .copy_mode
        .as_ref()
        .is_some_and(|copy| copy.target == id);
    searched || hinted || copying
}
