use std::collections::VecDeque;
use std::time::Duration;

use tui_lipan::core::event::MouseKind;
use tui_lipan::host::ServiceResult;
use tui_lipan::prelude::*;
use tui_lipan::{ClipboardContent, ForwardedMouseEvent, TerminalInputKind, TerminalKeyModes};

use crate::AppRoot;
use crate::control::LinkedPaneRef;
use crate::pane::id::PaneId;
use crate::pane::lifecycle::{
    find_pane_in_namespace, find_pane_in_namespace_mut, find_pane_mut, pane_is_local,
};
use crate::pane::pty_events::notifications::{Notified, input_blocked};
use crate::session::client::SessionClient;
use crate::state::{AttachmentId, Pane, State, ToastChannel};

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

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn send_or_queue_bytes(
    pane: &mut Pane,
    client: &SessionClient,
    id: PaneId,
    local: bool,
    bytes: Vec<u8>,
) {
    let queue = &mut pane.terminal.pending_paste_queue.entries;
    if !queue.is_empty() {
        queue.push_back(PendingPaneInput::Ready(ReadyPaneInput::Bytes(bytes)));
    } else if let Some(link) = &pane.linked {
        client.send_linked_input(link.pane_id, link.generation, link.launch, bytes, true);
    } else {
        client.send_input(id, pane.pty_generation, local, bytes);
    }
}

pub(crate) fn linked_tile(state: &State, id: PaneId, local: bool) -> Option<&LinkedPaneRef> {
    find_pane_in_namespace(state, id, local)?.linked.as_ref()
}

/// The source terminal supplies the scroll position, alternate-screen flag and paste modes.
pub(crate) fn input_screen(state: &State, id: PaneId, local: bool) -> Option<&Pane> {
    let pane = find_pane_in_namespace(state, id, local)?;
    match &pane.linked {
        Some(link) => state.linked_screen(link).ok().map(|(_, _, source)| source),
        None => Some(pane),
    }
}

/// Resolve visible pane IDs for commands that operate on terminal content, keeping the
/// tile's own ID for focus, selections, and search results.
pub(crate) fn pane_screen(state: &State, id: PaneId) -> Option<&Pane> {
    input_screen(state, id, pane_is_local(state, id))
}

pub(crate) fn pane_screen_mut(state: &mut State, id: PaneId) -> Option<&mut Pane> {
    let local = pane_is_local(state, id);
    input_screen_mut(state, id, local)
}

fn input_screen_mut(state: &mut State, id: PaneId, local: bool) -> Option<&mut Pane> {
    if let Some(link) = linked_tile(state, id, local) {
        let (epoch, _, pane) = state.linked_screen(link).ok()?;
        let source = pane.id;
        state.attachment_for_epoch_mut(epoch)?.find_pane_mut(source)
    } else {
        find_pane_in_namespace_mut(state, id, local)
    }
}

/// Never authorize a linked tile using the foreground session's permissions or client.
pub(crate) fn linked_client(
    state: &State,
    link: &LinkedPaneRef,
) -> std::result::Result<(AttachmentId, SessionClient), &'static str> {
    let (epoch, source, pane) = state.linked_screen(link)?;
    if let Some(reason) = source.pane_input_block_reason() {
        return Err(reason);
    }
    if !pane.terminal.is_running() {
        return Err("The linked pane is not running");
    }
    let client = source
        .session_client
        .as_ref()
        .filter(|client| client.supports(crate::session::protocol::Capability::LinkedWorkspaces))
        .ok_or("Linked input is unavailable")?;
    Ok((epoch, client.clone()))
}

/// The source owns key modes and scrollback. Held keys and clipboard requests belong
/// to the view that initiated them, so removing that tile also discards its pending input.
fn linked_keyboard_input(
    state: &mut State,
    id: PaneId,
    link: &LinkedPaneRef,
    typing: bool,
    respect_paste_queue: bool,
    encode: impl FnOnce(&mut Pane, TerminalKeyModes) -> Option<Vec<u8>>,
) -> std::result::Result<bool, &'static str> {
    let (epoch, client) = linked_client(state, link)?;
    let source = state
        .attachment_for_epoch_mut(epoch)
        .ok_or("Session disconnected")?;
    let pane = source
        .find_pane_mut(link.pane_id)
        .ok_or("The linked pane closed")?;
    let modes = pane.terminal.screen_handle().key_modes();
    let scrolled = typing && pane.terminal.set_scrollback(0);
    if typing {
        source.engaged = true;
    }
    let tile = find_pane_in_namespace_mut(state, id, false)
        .filter(|tile| !tile.closing && tile.linked.as_ref() == Some(link))
        .ok_or("The linked tile closed")?;
    if let Some(bytes) = encode(tile, modes) {
        if respect_paste_queue {
            send_or_queue_bytes(tile, &client, id, false, bytes);
        } else {
            client.send_linked_input(link.pane_id, link.generation, link.launch, bytes, true);
        }
    }
    Ok(scrolled)
}

fn linked_update(
    ctx: &mut Context<AppRoot>,
    result: std::result::Result<bool, &'static str>,
) -> Update {
    match result {
        Ok(true) => Update::full(),
        Ok(false) => Update::none(),
        Err(reason) => super::notify_on(ctx, ToastChannel::InputState, None, reason).update(),
    }
}

fn printable_key_char(key: KeyEvent) -> Option<char> {
    if key.mods.ctrl || key.mods.alt || key.mods.super_key {
        return None;
    }
    match key.code {
        KeyCode::Char(ch) if crate::pane::predictive_echo::is_simple_printable(ch) => Some(ch),
        _ => None,
    }
}

pub(crate) fn forward_key_to_pane(ctx: &mut Context<AppRoot>, id: PaneId, key: KeyEvent) -> Update {
    if key.is_dispatched()
        && let Some(update) = crate::ops::session::handle_offline_session_key(ctx, key)
    {
        return update;
    }
    if key.kind == tui_lipan::KeyEventKind::Release {
        forward_key_release(&mut ctx.state, key);
        return Update::none();
    }
    forward_keyboard_input(
        ctx,
        id,
        key.is_dispatched(),
        printable_key_char(key),
        |pane, modes| match modes {
            Some(modes) => pane.terminal.encode_key_with_modes(key, modes),
            None => pane.terminal.encode_key(pane.pty_generation, key),
        },
    )
}

fn forward_key_release(state: &mut State, key: KeyEvent) {
    let allowed = state.pane_input_block_reason().is_none();
    let client = state.current().session_client.clone();
    let scratch_client = state.scratch_client();
    let client = client.as_ref().filter(|_| allowed);
    let scratch_client = scratch_client.as_ref().filter(|_| allowed);

    // Each encoder admits releases for its own presses. Visit the whole attachment so a
    // workspace switch or a change to synchronization cannot hide a press from its release.
    let mut links = Vec::new();
    for pane in state
        .current_mut()
        .workspaces
        .iter_mut()
        .flat_map(|ws| &mut ws.panes)
    {
        if let Some(link) = &pane.linked {
            if !pane.closing && pane.terminal.key_encoder.is_some() {
                links.push((pane.id, link.clone()));
            }
        } else {
            release_pane_key(pane, key, false, client);
        }
    }
    for (id, link) in links {
        if linked_keyboard_input(state, id, &link, false, true, |tile, modes| {
            tile.terminal.encode_key_with_modes(key, modes)
        })
        .is_err()
            && let Some(tile) = find_pane_in_namespace_mut(state, id, false)
        {
            tile.terminal.clear_held_keys();
        }
    }
    if let Some(pane) = &mut state.popup {
        release_pane_key(pane, key, true, client);
    }
    for pane in &mut state.scratch.panes {
        release_pane_key(pane, key, true, scratch_client);
    }
}

fn release_pane_key(pane: &mut Pane, key: KeyEvent, local: bool, client: Option<&SessionClient>) {
    if !pane.closing
        && let Some(bytes) = pane.terminal.encode_key(pane.pty_generation, key)
        && let Some(client) = client
    {
        send_or_queue_bytes(pane, client, pane.id, local, bytes);
    }
}

/// Send the result of the keyboard route to each destination. Their input modes may differ.
fn forward_keyboard_input(
    ctx: &mut Context<AppRoot>,
    source: PaneId,
    typing: bool,
    printable: Option<char>,
    mut encode: impl FnMut(&mut Pane, Option<TerminalKeyModes>) -> Option<Vec<u8>>,
) -> Update {
    if crate::ops::spatial::is_preview(&ctx.state, source) {
        return Update::none();
    }
    if let Some(link) = linked_tile(&ctx.state, source, pane_is_local(&ctx.state, source)).cloned()
    {
        let result = linked_keyboard_input(
            &mut ctx.state,
            source,
            &link,
            typing,
            true,
            |tile, modes| encode(tile, Some(modes)),
        );
        return linked_update(ctx, result);
    }
    if let Some(blocked) = input_blocked(ctx) {
        return blocked.notified.update();
    }
    if typing {
        crate::ops::focus::acknowledge_pane_input(&mut ctx.state, source);
    }
    let mut repaint = false;
    let mut sent_to_source = false;
    for id in synchronized_key_targets(&ctx.state, source) {
        let local = pane_is_local(&ctx.state, id);
        let scratch = crate::scratchpad::contains(&ctx.state, id);
        let client = ctx.state.pty_client_for_pane(id);
        if typing && !scratch {
            ctx.state.current_mut().engaged = true;
        }
        let Some(pane) = find_pane_mut(&mut ctx.state, id) else {
            continue;
        };
        if let Some(client) = client {
            if let Some(bytes) = encode(pane, None) {
                sent_to_source |= typing && !local && id == source;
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
    let mut arm_timeout = None;
    if sent_to_source
        && ctx.state.config.remote.predictive_echo != crate::config::PredictiveEcho::Never
    {
        let state = &mut ctx.state;
        if let Some(ch) = printable
            && let Some(target) = crate::pane::predictive_echo::eligible_target(state)
            && target.pane_id == source
            && let Some(pane) = state.attachment.find_pane_mut(source)
        {
            let outcome = state.predictive_echo.on_printable_key(
                target,
                state.config.remote.predictive_echo,
                ch,
                &pane.terminal,
                std::time::Instant::now(),
            );
            repaint |= outcome.view_changed;
            arm_timeout = outcome.arm_timeout;
        } else {
            repaint |= state.predictive_echo.reset();
        }
    }
    let command = arm_timeout.map(|seq| {
        ctx.link().command_after(
            crate::pane::predictive_echo::PENDING_TIMEOUT,
            move |link: CommandLink<crate::Msg>| {
                link.send(crate::Msg::PredictiveEchoTimeout(seq));
            },
        )
    });
    match (repaint, command) {
        (true, Some(command)) => Update::full_with_command(command),
        (true, None) => Update::full(),
        (false, Some(command)) => Update::command_only(command),
        (false, None) => Update::none(),
    }
}

/// Send raw bytes (paste payloads, user `Send` commands, control-socket text) to a pane's shell
/// through the session server. Returns an error string when no client is connected.
pub(crate) fn send_pane_bytes(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    bytes: Vec<u8>,
) -> std::result::Result<(), String> {
    let local = pane_is_local(&ctx.state, id);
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
    if let Some(link) = linked_tile(&ctx.state, id, local).cloned() {
        return linked_keyboard_input(
            &mut ctx.state,
            id,
            &link,
            true,
            respect_paste_queue,
            |_, _| Some(bytes),
        )
        .map(|_| ())
        .map_err(str::to_string);
    }
    if let Some(blocked) = input_blocked(ctx) {
        return Err(blocked.reason);
    }
    let scratch = local && crate::scratchpad::contains(&ctx.state, id);
    let client = ctx.state.pty_client_in_namespace(id, local);
    if !scratch {
        ctx.state.current_mut().engaged = true;
    }
    if !local {
        ctx.state.predictive_echo.invalidate(id);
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

pub(crate) fn synchronized_key_targets(state: &State, source: PaneId) -> Vec<PaneId> {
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
        .any(|pane| pane.id == source && !pane.floating && !pane.closing && pane.linked.is_none())
    {
        return vec![source];
    }
    workspace
        .panes
        .iter()
        .filter(|pane| !pane.floating && !pane.closing && pane.linked.is_none())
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
            let printable = (input.bytes.len() == 1)
                .then(|| input.bytes[0] as char)
                .filter(|&ch| crate::pane::predictive_echo::is_simple_printable(ch));
            return forward_keyboard_input(ctx, id, true, printable, |_, _| {
                Some(input.bytes.to_vec())
            });
        }
        TerminalInputKind::Paste => return paste_pane_bytes(ctx, id, input.bytes.to_vec()),
        TerminalInputKind::FocusIn | TerminalInputKind::FocusOut => {}
    }
    let local = pane_is_local(&ctx.state, id);
    if let Some(link) = linked_tile(&ctx.state, id, local) {
        if let Ok((_, client)) = linked_client(&ctx.state, link) {
            client.send_linked_input(
                link.pane_id,
                link.generation,
                link.launch,
                input.bytes.to_vec(),
                true,
            );
        }
        return Update::none();
    }
    if let Some(blocked) = input_blocked(ctx) {
        return blocked.notified.update();
    }
    let client = ctx.state.pty_client_for_pane(id);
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
) -> std::result::Result<(SessionClient, bool), Update> {
    // The attachment upload protocol takes native pane ids only.
    if paste_suppressed(&ctx.state, id) || linked_tile(&ctx.state, id, local).is_some() {
        return Err(Update::none());
    }
    if let Some(blocked) = input_blocked(ctx) {
        return Err(blocked.notified.update());
    }
    if find_pane_in_namespace(&ctx.state, id, local).is_none() {
        return Err(Update::none());
    }
    let Some(client) = ctx.state.pty_client_in_namespace(id, local) else {
        if let Some(pane) = find_pane_in_namespace_mut(&mut ctx.state, id, local) {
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
    let cleared = ctx.state.predictive_echo.reset();
    let scrolled = find_pane_in_namespace_mut(&mut ctx.state, id, local)
        .is_some_and(|pane| pane.terminal.set_scrollback(0));
    Ok((client, acknowledged || cleared || scrolled))
}

pub(crate) fn paste_pane_bytes(ctx: &mut Context<AppRoot>, id: PaneId, bytes: Vec<u8>) -> Update {
    let local = pane_is_local(&ctx.state, id);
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

// Copy mode owns the pane. A paste reaches neither the program nor the live view.
fn paste_suppressed(state: &State, id: PaneId) -> bool {
    crate::ops::spatial::is_preview(state, id)
        || state
            .copy_mode
            .as_ref()
            .is_some_and(|copy| copy.target == id)
}

fn paste_pane_bytes_inner(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    local: bool,
    bytes: Vec<u8>,
    respect_paste_queue: bool,
) -> Update {
    if let Some(link) = linked_tile(&ctx.state, id, local).cloned() {
        if paste_suppressed(&ctx.state, id) {
            return Update::none();
        }
        let result = linked_keyboard_input(
            &mut ctx.state,
            id,
            &link,
            true,
            respect_paste_queue,
            |_, _| Some(bytes),
        );
        return linked_update(ctx, result);
    }
    let (client, repaint) = match prepare_pane_paste_in_namespace(ctx, id, local) {
        Ok(accepted) => accepted,
        Err(update) => return update,
    };
    let pane =
        find_pane_in_namespace_mut(&mut ctx.state, id, local).expect("accepted paste has a pane");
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

fn send_pointer(client: &SessionClient, pane: &Pane, local: bool, bytes: Vec<u8>, button: bool) {
    if let Some(link) = &pane.linked {
        client.send_linked_input(link.pane_id, link.generation, link.launch, bytes, button);
    } else if button {
        client.send_input(pane.id, pane.pty_generation, local, bytes);
    } else {
        client.send_continuous_input(pane.id, pane.pty_generation, local, bytes);
    }
}

pub(crate) fn handle_pane_mouse(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    event: ForwardedMouseEvent,
) -> Update {
    if crate::ops::spatial::is_preview(&ctx.state, id) {
        return Update::none();
    }
    crate::ops::presence::acted(&mut ctx.state);
    // A pane running mouse tracking consumes forwarded events before this pane's `MouseRegion`.
    // The framework bubbles a left press that only focuses the terminal, but other focus-bearing
    // reports (right press, drag, scroll) arrive here after it has moved its own focus. Reconciling
    // from it keeps the two focus models together without turning plain motion into hover-focus
    // against the user's config.
    // The press half of this click was consumed to dismiss hint mode; the release completes the
    // same click and is consumed with it, rather than reaching the child or pulling focus along.
    if std::mem::take(&mut ctx.state.consumed_pointer_click) {
        // The release had to reach this guard through terminal forwarding.
        // Restore the native surfaces omitted for that one gesture.
        #[cfg(all(unix, feature = "native-pane"))]
        if ctx.state.native_panes.has_frames() {
            return Update::full();
        }
        return Update::none();
    }
    // Clicking or scrolling a pane answers its mark. A mouse-tracking child consumes these
    // interactions, so the forwarded report is the only sign of them. Pointer motion and button
    // releases leave marks intact.
    let acknowledged = matches!(
        event.kind,
        MouseKind::Down(_) | MouseKind::ScrollUp | MouseKind::ScrollDown
    ) && (crate::ops::focus::acknowledge_pane_input(&mut ctx.state, id)
        | ctx.state.predictive_echo.reset());
    // Forwarded activity also means the pointer is over this pane, so re-apply the hover policy.
    let hover = crate::ops::focus::hover_focus_pane(ctx, id, event.mods);
    let hover = if acknowledged { Update::full() } else { hover };
    let local = pane_is_local(&ctx.state, id);
    let client = if let Some(link) = linked_tile(&ctx.state, id, local) {
        match linked_client(&ctx.state, link) {
            Ok((_, client)) => Some(client),
            Err(reason) => return hover.merge(linked_update(ctx, Err(reason))),
        }
    } else {
        if let Some(blocked) = input_blocked(ctx) {
            return match blocked.notified {
                Notified::Pushed => Update::full(),
                Notified::Renewed => hover,
            };
        }
        ctx.state.pty_client_for_pane(id)
    };
    let interval = crate::pane::pty_events::pointer_flow::interval_for_frame_rate(
        ctx.state.runtime_frame_rate(),
    );
    let mut hold = None;
    if let Some(pane) = find_pane_mut(&mut ctx.state, id) {
        if let Some(client) = client {
            // Motion is sampled at the active client frame cadence; state changes always go. See
            // `pty_events::pointer_flow`.
            // Let the server read a click response immediately, just as for keys. Motion and
            // wheel streams must leave graphics pacing in place.
            let button = matches!(event.kind, MouseKind::Down(_) | MouseKind::Up(_));
            if let Some(bytes) = pane.terminal.pointer_flow.admit(event, interval) {
                send_pointer(&client, pane, local, bytes, button);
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

    let local = pane_is_local(&ctx.state, id);
    let client = match linked_tile(&ctx.state, id, local) {
        Some(link) => linked_client(&ctx.state, link)
            .ok()
            .map(|(_, client)| client),
        None => ctx.state.pty_client_for_pane(id),
    };
    let interval = crate::pane::pty_events::pointer_flow::interval_for_frame_rate(
        ctx.state.runtime_frame_rate(),
    );
    let mut retry = None;
    if let Some(pane) = find_pane_mut(&mut ctx.state, id) {
        match pane.terminal.pointer_flow.paced(interval) {
            Paced::Send(bytes) => {
                if let Some(client) = client {
                    send_pointer(&client, pane, local, bytes, false);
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
    let local = pane_is_local(&ctx.state, id);
    scroll_pane_in_namespace(ctx, id, local, offset)
}

/// Move the scrollback of the pane `id` in the namespace focus resolved it in (`local` for the
/// scratch workspace or popup), as [`handle_pane_scroll`] does for the wheel.
pub(crate) fn scroll_pane_in_namespace(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    local: bool,
    offset: usize,
) -> Update {
    let acknowledged = crate::ops::focus::acknowledge_pane_input(&mut ctx.state, id)
        | (offset > 0 && ctx.state.predictive_echo.reset());
    let pane = input_screen_mut(&mut ctx.state, id, local);
    let scrolled = pane.is_some_and(|pane| pane.terminal.set_scrollback(offset));
    finish_pane_scroll(ctx, id, offset, acknowledged, scrolled)
}

fn finish_pane_scroll(
    ctx: &mut Context<AppRoot>,
    id: PaneId,
    offset: usize,
    acknowledged: bool,
    scrolled: bool,
) -> Update {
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
fn scroll_offset_shapes_view(state: &State, id: PaneId) -> bool {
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
