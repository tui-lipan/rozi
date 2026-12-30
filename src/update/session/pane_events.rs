use tui_lipan::prelude::*;
use tui_lipan::{
    GraphicsDamage, GraphicsMediaPolicy, TerminalClipboardEvent, TerminalClipboardTarget,
    TerminalDamage, TerminalMutation,
};

use crate::AppRoot;
use crate::pane::id::PaneId;
use crate::pane::lifecycle::{find_pane_in_namespace_mut, remove_pane_after_exit};
use crate::pane::pty_events::maybe_notify_pane_exit;

struct PaneOutputEffects {
    indicator_raised: bool,
    chrome_changed: bool,
    live_title_changed: bool,
    mutation: TerminalMutation,
    clipboard_events: Vec<TerminalClipboardEvent>,
    bell_fired: bool,
    bell_alert_raised: bool,
}

enum CurrentPaneOutput {
    Applied(PaneOutputEffects),
    Orphan(Vec<tui_lipan::TerminalOutputMedia>),
    Consumed,
}

fn apply_current_pane_output(
    state: &mut crate::state::State,
    pane_id: PaneId,
    local: bool,
    generation: u64,
    bytes: &[u8],
    media: Vec<tui_lipan::TerminalOutputMedia>,
) -> CurrentPaneOutput {
    let attended = state.is_pane_attended(pane_id);
    // Sidebar rows and modal pickers can derive labels from the raw terminal title too. Their
    // composition stays on the full refresh path until they also bind live sources.
    let title_is_local =
        !state.sidebar_shown() && state.sidebar_slide.get() == 0.0 && !state.has_modal_overlay();
    let remote_attached = state.current().remote_target.is_some();
    let show_titles = state.pane_config_for(pane_id).show_titles;
    let bell_notifications = state.config.notifications.bell;
    // Reassert media policy on every path that can create or feed a pane.
    let policy = if local && crate::scratchpad::contains(state, pane_id) {
        GraphicsMediaPolicy::SHARED
    } else {
        state.current().image_media_policy()
    };
    let echo_target = crate::pane::predictive_echo::EchoTarget {
        epoch: state.runtime_epoch,
        pane_id,
        generation,
    };
    let tracks_echo = !local && state.predictive_echo.tracks(echo_target);
    let Some(pane) = find_pane_in_namespace_mut(state, pane_id, local) else {
        return CurrentPaneOutput::Orphan(media);
    };
    if pane.pty_generation < generation {
        return CurrentPaneOutput::Orphan(media);
    }
    if pane.pty_generation > generation {
        return CurrentPaneOutput::Consumed;
    }
    pane.terminal.set_media_policy(policy);
    let was_ready = pane.terminal.is_ready();
    #[cfg(all(unix, feature = "native-pane"))]
    let was_alternate = pane.terminal.is_alternate_screen();
    let output = match pane.terminal.process_server_output_media(bytes, media) {
        Ok(output) => output,
        Err(_) => {
            if let Some(client) = &state.current().session_client {
                client.end_for_replay();
            }
            return CurrentPaneOutput::Consumed;
        }
    };
    let mut chrome_changed = matches!(output.frame, crate::pane::OutputFrame::Rebuild);
    let mut live_title_changed = false;
    if chrome_changed
        && was_ready
        && title_is_local
        && (pane.live_title.bound.get() || !show_titles)
    {
        live_title_changed = show_titles && pane.live_title.bound.get();
        pane.live_title.refresh(pane.status_title(remote_attached));
        chrome_changed = false;
    }
    // The first native frame and the PTY alternate-screen switch arrive independently.
    // Rebuild on either transition even if a title-only update would otherwise suffice.
    #[cfg(all(unix, feature = "native-pane"))]
    if was_alternate != pane.terminal.is_alternate_screen() {
        chrome_changed = true;
    }
    let bell_fired = pane.terminal.take_bell();
    pane.activity.last_activity = Some(std::time::Instant::now());
    // An agent rings the bell to say it finished or needs an answer, and the agent's tracked state
    // already raises exactly that mark and cue. Letting the bell mark the pane too would paint a
    // finished run as urgent and play a second sound for it. A generic `rozi status` activity has
    // no such mark, so its bell still does.
    let bell_marks = bell_notifications && !pane.terminal.has_agent();

    let mut indicator_raised = false;
    let mut bell_alert_raised = false;
    if !attended && (output.mutation.is_visual() || output.mutation.title_changed || bell_fired) {
        indicator_raised = !pane.activity.has_unseen_output;
        pane.activity.has_unseen_output = true;
        if bell_fired && bell_marks {
            indicator_raised |= !pane.activity.bell;
            bell_alert_raised = !pane.activity.bell;
            pane.activity.bell = true;
        }
    }
    if tracks_echo {
        let snapshot = pane.terminal.snapshot();
        let alt = pane.terminal.is_alternate_screen();
        chrome_changed |=
            state
                .predictive_echo
                .on_output(&snapshot, alt, std::time::Instant::now());
    }
    CurrentPaneOutput::Applied(PaneOutputEffects {
        indicator_raised,
        chrome_changed,
        live_title_changed,
        mutation: output.mutation,
        clipboard_events: output.clipboard_events,
        bell_fired,
        bell_alert_raised,
    })
}

fn relay_output_clipboard(ctx: &mut Context<AppRoot>, events: Vec<TerminalClipboardEvent>) {
    if !ctx.state.config.clipboard.enable_osc52 {
        return;
    }
    let host = ctx.host().for_pane();
    for event in events {
        if matches!(event.target, TerminalClipboardTarget::Clipboard) {
            let _ = host.relay_clipboard(&event.text);
        }
    }
}

fn emit_output_bell(
    ctx: &mut Context<AppRoot>,
    pane_id: PaneId,
    focused: Option<PaneId>,
    alert_raised: bool,
    local: bool,
) {
    // A shared pane's bell is a session event the server records and delivers once to every
    // attached UI. Only a client-owned pane (scratchpad, popup) still raises it here.
    if local {
        crate::events::emit(
            &ctx.state,
            crate::events::Event::new(
                crate::events::EventKind::Bell,
                vec![
                    ("pane", pane_id.to_string()),
                    ("focused", (focused == Some(pane_id)).to_string()),
                ],
            ),
        );
    }
    if alert_raised && !ctx.state.do_not_disturb {
        // Native desktop hosts map `ring_bell` to visual window attention (taskbar flash, dock
        // bounce, or urgency) rather than audio, so keep it separate from `[sounds]` playback.
        let _ = ctx.host().for_pane().ring_bell();
        crate::ops::sound::cue(ctx, crate::platform::sound::Cue::Bell);
    }
}

fn apply_stale_output(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    pane_id: PaneId,
    local: bool,
    generation: u64,
    bytes: &[u8],
    media: Vec<tui_lipan::TerminalOutputMedia>,
) {
    // A popup belongs to the outgoing attachment. Scratch frames are retagged when drained.
    if local {
        return;
    }
    if let Some(attachment) = ctx.state.background.get_mut(&epoch) {
        attachment.apply_background_media_output(pane_id, generation, bytes, media);
    }
}

fn buffer_orphan_output(
    state: &mut crate::state::State,
    pane_id: PaneId,
    local: bool,
    generation: u64,
    bytes: &[u8],
    media: Vec<tui_lipan::TerminalOutputMedia>,
) {
    if !local
        && let Some(shared) = state.current_mut().shared.as_mut()
        && !shared.buffer_orphan_media(pane_id, generation, bytes, media)
        && let Some(client) = &state.current().session_client
    {
        client.end_for_replay();
    }
}

fn output_frame_update(
    state: &crate::state::State,
    pane_id: PaneId,
    indicator_raised: bool,
    chrome_changed: bool,
    mutation: &TerminalMutation,
    live_title_changed: bool,
) -> Update {
    if indicator_raised || chrome_changed {
        Update::full()
    } else if state.pane_is_rendered(pane_id) {
        if live_title_changed || mutation.cells != TerminalDamage::None || mutation.cursor_changed {
            Update::terminal_paint()
        } else if mutation.graphics != GraphicsDamage::None {
            Update::terminal_graphics()
        } else {
            Update::none()
        }
    } else {
        Update::none()
    }
}

fn record_output(
    attachment: &mut crate::state::Attachment,
    terminal_id: u64,
    pane_id: PaneId,
    local: bool,
    generation: u64,
    sequence: u64,
) {
    let bindings = &mut attachment.presentation_bindings;
    let progress = bindings
        .entry(terminal_id)
        .or_insert(crate::state::PresentationProgress {
            output: crate::session::protocol::PresentationAck {
                local,
                pane_id,
                generation,
                sequence: 0,
            },
            acknowledged: 0,
        });
    if progress.output.generation != generation {
        progress.output.generation = generation;
        progress.acknowledged = 0;
    }
    progress.output.sequence = sequence;
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn output(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    pane_id: PaneId,
    local: bool,
    generation: u64,
    metadata: crate::session::protocol::OutputMetadata,
    bytes: Vec<u8>,
    media: Option<crate::session::protocol::OutputMedia>,
) -> Update {
    let media = media.map_or_else(Vec::new, |m| m.acquired);
    if epoch != ctx.state.runtime_epoch {
        apply_stale_output(ctx, epoch, pane_id, local, generation, &bytes, media);
        let search = if !local && !bytes.is_empty() {
            crate::ops::search::restart_search_after_output(ctx, epoch, pane_id)
        } else {
            None
        };
        if local || !ctx.state.background_visible(epoch, pane_id, generation) {
            return search.unwrap_or_else(Update::none);
        }
        if metadata.sequence != 0
            && let Some(source) = ctx.state.background.get_mut(&epoch)
            && let Some(pane) = source.find_pane_mut(pane_id)
            && pane.pty_generation == generation
        {
            pane.terminal.set_presentation_token(metadata.sequence);
            let terminal_id = pane.terminal.stable_terminal_id();
            record_output(
                source,
                terminal_id,
                pane_id,
                false,
                generation,
                metadata.sequence,
            );
        }
        return search.map_or_else(Update::terminal_paint, |update| {
            Update::terminal_paint().merge(update)
        });
    }
    let focused = ctx.state.focused_pane();
    // Activity/bell indicators are workspace-agnostic (the workbar counts them across every
    // workspace), so an off-screen pane still needs a frame on the chunk that first raises one.
    // Both flags only ever go false -> true here, so that is a single frame per quiet period
    // rather than one per output chunk.
    let effects = match apply_current_pane_output(
        &mut ctx.state,
        pane_id,
        local,
        generation,
        &bytes,
        media,
    ) {
        CurrentPaneOutput::Applied(effects) => effects,
        CurrentPaneOutput::Orphan(media) => {
            // Output arrived before the layout commit that introduces this pane (or its new
            // generation). Buffer it so the reconciler can replay it when the pane appears;
            // dropping it would leave a follower's fresh pane blank until the next redraw. Nothing
            // draws it yet, so no frame. Local output never joins that shared-layout race: the
            // owner created the pane itself.
            buffer_orphan_output(&mut ctx.state, pane_id, local, generation, &bytes, media);
            return Update::none();
        }
        CurrentPaneOutput::Consumed => return Update::none(),
    };
    if metadata.sequence != 0
        && (effects.mutation.is_visual() || effects.chrome_changed || effects.live_title_changed)
        && let Some(pane) = find_pane_in_namespace_mut(&mut ctx.state, pane_id, local)
    {
        pane.terminal.set_presentation_token(metadata.sequence);
    }
    if metadata.sequence != 0 {
        let terminal_id = find_pane_in_namespace_mut(&mut ctx.state, pane_id, local)
            .map(|pane| pane.terminal.stable_terminal_id());
        if let Some(terminal_id) = terminal_id {
            record_output(
                ctx.state.current_mut(),
                terminal_id,
                pane_id,
                local,
                generation,
                metadata.sequence,
            );
        }
    }
    relay_output_clipboard(ctx, effects.clipboard_events);
    // Output skips the post-update sweep, so the focused pane's own title change resyncs here.
    if effects.mutation.title_changed && focused == Some(pane_id) {
        crate::update::host_title::sync(ctx);
    }
    crate::ops::capture_wait::pane_output(ctx, pane_id, local);
    if effects.bell_fired {
        emit_output_bell(ctx, pane_id, focused, effects.bell_alert_raised, local);
    }
    if effects.indicator_raised {
        // Session output bypasses the global post-update sweep. An unseen-output or bell edge is
        // the only output-side mutation that can start the shared alert animation, so arm it here
        // once on that edge instead of scanning all panes after every ordinary chunk.
        crate::update::panes::arm_alert_pulse(ctx);
    }
    // Search coordinates are absolute within the retained terminal grid. Apply output first, drop
    // the pane borrow, then rebuild any affected scan so no result can address the pre-output grid.
    if !bytes.is_empty()
        && let Some(update) = crate::ops::search::restart_search_after_pane_output(ctx, pane_id)
    {
        return update;
    }
    // The screen is already updated above; only ask for a frame when the result reaches the
    // display. A chatty pane on an inactive workspace would otherwise drive the renderer at full
    // rate painting a view its output never appears in (see `State::pane_is_rendered`).
    //
    // Parser mutations select the narrowest frame after activity and chrome effects are known.
    // Native graphics can present directly; invisible responses and metadata need no frame.
    output_frame_update(
        &ctx.state,
        pane_id,
        effects.indicator_raised,
        effects.chrome_changed,
        &effects.mutation,
        effects.live_title_changed,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resized(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    pane_id: PaneId,
    local: bool,
    generation: u64,
    cols: u16,
    rows: u16,
    cell: Option<tui_lipan::TerminalCellSize>,
) -> Update {
    let geometry = crate::state::PaneGeometry { cols, rows, cell };
    if epoch != ctx.state.runtime_epoch {
        if local {
            return Update::none();
        }
        // Keep a retained background attachment's screen at the server's size for an instant, correct
        // switch-back.
        if let Some(attachment) = ctx.state.background.get_mut(&epoch)
            && apply_or_hold_geometry(attachment, pane_id, generation, geometry)
            && ctx.state.background_visible(epoch, pane_id, generation)
        {
            return Update::full();
        }
        return Update::none();
    }
    if local {
        let changed =
            find_pane_in_namespace_mut(&mut ctx.state, pane_id, true).is_some_and(|pane| {
                pane.pty_generation == generation
                    && pane.terminal.apply_server_geometry(cols, rows, cell)
            });
        return if changed && ctx.state.pane_is_rendered(pane_id) {
            Update::full()
        } else {
            Update::none()
        };
    }
    if apply_or_hold_geometry(ctx.state.current_mut(), pane_id, generation, geometry) {
        let cleared = ctx
            .state
            .predictive_echo
            .reset_if_target(epoch, pane_id, generation);
        if let Some(pane) = find_pane_in_namespace_mut(&mut ctx.state, pane_id, false)
            && pane.terminal.take_history_hydration_failed()
            && let Some(client) = &ctx.state.current().session_client
        {
            client.request_pane_replay(pane_id, generation);
        }
        if cleared || ctx.state.pane_is_rendered(pane_id) {
            return Update::full();
        }
    }
    Update::none()
}

/// Note who borrows a shared pane's size, which its title says. The size itself arrives as
/// [`resized`].
pub(crate) fn pane_fit_changed(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    pane_id: PaneId,
    generation: u64,
    fit: Option<crate::session::protocol::PaneFit>,
) -> Update {
    let current = epoch == ctx.state.runtime_epoch;
    let Some(attachment) = ctx.state.attachment_for_epoch_mut(epoch) else {
        return Update::none();
    };
    let mine = fit.as_ref().is_some_and(|fit| {
        attachment
            .shared
            .as_ref()
            .is_some_and(|s| s.client_id == fit.client)
    });
    let borrowed = fit.map(|fit| attachment.borrowed_grid(fit));
    let Some(pane) = attachment
        .find_pane_mut(pane_id)
        .filter(|pane| pane.pty_generation == generation)
    else {
        return Update::none();
    };
    pane.terminal.borrowed = borrowed;
    crate::ops::linked_fit::holder_changed(&mut ctx.state, epoch, pane_id, generation, mine);
    if current || ctx.state.background_visible(epoch, pane_id, generation) {
        ctx.state.commands_dirty = true;
        return Update::full();
    }
    Update::none()
}

/// Apply a shared pane's server geometry, or hold it when the pane's layout commit has not created
/// the pane, or its new generation, yet. Output that arrives in between is buffered the same way,
/// and the held geometry is applied before that output is parsed, so an early picture is laid out
/// against the session's cells rather than this client's own. Returns whether a live pane changed.
pub(super) fn apply_or_hold_geometry(
    attachment: &mut crate::state::Attachment,
    pane_id: PaneId,
    generation: u64,
    geometry: crate::state::PaneGeometry,
) -> bool {
    let redraw = attachment.path_family.prompt_redraw_on_resize();
    // Another client arranges this pane and has sized it since this one last drew it.
    if attachment
        .shared
        .as_ref()
        .is_some_and(|shared| shared.controller.is_some() && !shared.is_controller())
    {
        attachment.pending_resizes.remove(&(false, pane_id));
    }
    match attachment.find_pane_mut(pane_id) {
        Some(pane) if pane.pty_generation == generation => {
            pane.terminal.set_prompt_redraw_on_resize(redraw);
            pane.terminal
                .apply_server_geometry(geometry.cols, geometry.rows, geometry.cell)
        }
        Some(pane) if pane.pty_generation > generation => false,
        // No pane yet, or the one shown is an older generation the layout will replace: the
        // geometry belongs to a screen this client does not have, never to the old one.
        _ => {
            if let Some(shared) = attachment.shared.as_mut() {
                shared.hold_orphan_geometry(pane_id, generation, geometry);
            }
            false
        }
    }
}

/// The server is about to replay a shared pane from its own screen: after an attach, or after this
/// client fell far enough behind that its output was shed. Start the pane over so the replay lands
/// on an empty parser.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pane_reset(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    pane_id: PaneId,
    generation: u64,
    cols: u16,
    rows: u16,
    cell: Option<tui_lipan::TerminalCellSize>,
    history_pending: bool,
) -> Update {
    if epoch != ctx.state.runtime_epoch {
        if let Some(attachment) = ctx.state.background.get_mut(&epoch) {
            reset_attachment_pane(
                attachment,
                pane_id,
                generation,
                (cols, rows),
                cell,
                history_pending,
            );
        }
        return Update::none();
    }
    if !reset_attachment_pane(
        ctx.state.current_mut(),
        pane_id,
        generation,
        (cols, rows),
        cell,
        history_pending,
    ) {
        return Update::none();
    }
    let cleared = ctx
        .state
        .predictive_echo
        .reset_if_target(epoch, pane_id, generation);
    if let Some(update) = crate::ops::search::restart_search_after_pane_output(ctx, pane_id) {
        return update;
    }
    if cleared || ctx.state.pane_is_rendered(pane_id) {
        Update::full()
    } else {
        Update::none()
    }
}

fn reset_attachment_pane(
    attachment: &mut crate::state::Attachment,
    pane_id: PaneId,
    generation: u64,
    (cols, rows): (u16, u16),
    cell: Option<tui_lipan::TerminalCellSize>,
    history_pending: bool,
) -> bool {
    match attachment.find_pane_mut(pane_id) {
        Some(pane) if pane.pty_generation == generation => {
            // The replay is parsed against the pane's own cell size, so set it before the reset.
            if let Some(cell) = cell {
                pane.terminal.apply_session_cell(cell);
            }
            pane.terminal.reset_for_replay(cols, rows);
            pane.terminal.set_history_loading(history_pending);
            true
        }
        Some(pane) if pane.pty_generation > generation => false,
        _ => {
            // Output buffered before the layout introduced this pane, or its new generation,
            // predates the replay, which is parsed at the reset's geometry once the layout creates it.
            if let Some(shared) = attachment.shared.as_mut() {
                shared.discard_orphan_output(pane_id, generation);
                shared.hold_orphan_geometry(
                    pane_id,
                    generation,
                    crate::state::PaneGeometry { cols, rows, cell },
                );
            }
            false
        }
    }
}

pub(crate) fn exited(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    pane_id: PaneId,
    local: bool,
    generation: u64,
    code: i32,
) -> Update {
    if epoch != ctx.state.runtime_epoch {
        if local {
            return Update::none();
        }
        let hold_on_exit = ctx.state.config.pane.hold_on_exit;
        if let Some(attachment) = ctx.state.background.get_mut(&epoch) {
            let should_defer = match attachment.find_pane_mut(pane_id) {
                Some(pane) if pane.pty_generation == generation => {
                    pane.terminal.status = ManagedTerminalStatus::Exited(code);
                    !should_hold_on_exit(hold_on_exit, pane.closing)
                }
                Some(pane) if pane.pty_generation > generation => false,
                // The layout that creates this pane waits until its session is on screen again.
                _ => {
                    if let Some(shared) = attachment.shared.as_mut() {
                        shared.hold_orphan_exit(pane_id, generation, code);
                    }
                    !should_hold_on_exit(hold_on_exit, false)
                }
            };
            if should_defer {
                attachment
                    .recent_pane_exits
                    .record(pane_id, generation, code);
                attachment.defer_close(crate::state::DeferredClose {
                    pane_id,
                    generation,
                    placed: true,
                });
            }
        }
        if ctx.state.background_visible(epoch, pane_id, generation) {
            return Update::full();
        }
        return Update::none();
    }
    let hold_on_exit = ctx.state.config.pane.hold_on_exit;
    let Some(pane) = find_pane_in_namespace_mut(&mut ctx.state, pane_id, local) else {
        // A pane closed by the app has already been removed; its later server exit frame is stale.
        return Update::none();
    };
    if pane.pty_generation != generation {
        return Update::none();
    }
    pane.terminal.status = ManagedTerminalStatus::Exited(code);
    pane.terminal.clear_held_keys();
    let was_history_loading = pane.terminal.is_history_loading();
    let _ = pane.terminal.finish_history_hydration();
    pane.terminal.set_history_loading(false);
    let already_closing = pane.closing;
    if !local {
        ctx.state
            .predictive_echo
            .reset_if_target(epoch, pane_id, generation);
    }
    if !local && !already_closing {
        ctx.state
            .current_mut()
            .recent_pane_exits
            .record(pane_id, generation, code);
    }
    crate::ops::capture_wait::pane_exited(ctx, pane_id, local);
    let should_close = local || !should_hold_on_exit(hold_on_exit, already_closing);
    if !local && ctx.state.focused_pane_target() == Some((pane_id, false)) {
        ctx.state.current_mut().exited_while_focused.push(pane_id);
    }
    if local {
        crate::events::emit(
            &ctx.state,
            crate::events::Event::new(
                crate::events::EventKind::PaneExited,
                vec![
                    ("pane", pane_id.to_string()),
                    ("code", code.to_string()),
                    (
                        "focused",
                        (ctx.state.current().focused_pane == Some(pane_id)).to_string(),
                    ),
                ],
            ),
        );
    }
    ctx.state.commands_dirty = true;
    // A user-initiated close already tore this pane down; the exit is expected, so skip the exit
    // notification/toast and the redundant close call.
    if already_closing {
        return Update::full();
    }
    // The scratchpad is a local overlay (never in the shared layout), so every client that owns it
    // closes it directly. Shared exits never consult overlay membership: a colliding numeric id
    // must not close the owner's scratch or popup.
    if local && pane_id == crate::pane::id::POPUP_PANE_ID {
        return crate::ops::popup::handle_exit(ctx);
    }
    if local && crate::scratchpad::contains(&ctx.state, pane_id) {
        return remove_pane_after_exit(ctx, pane_id, true);
    }
    // Closing a tiled/floating pane is a structural layout change: only the controller acts on the
    // exit and commits the new layout; followers close it when that commit arrives. While nobody
    // holds the lease no commit is coming, so a follower keeps the close for when it takes control,
    // as a parked attachment does.
    if !ctx.state.is_controller() {
        let attachment = ctx.state.current_mut();
        let lease_free = attachment
            .shared
            .as_ref()
            .is_some_and(|shared| shared.controller.is_none());
        if lease_free && should_close {
            attachment.defer_close(crate::state::DeferredClose {
                pane_id,
                generation,
                placed: true,
            });
        }
        return Update::full();
    }
    if !ctx.state.do_not_disturb {
        maybe_notify_pane_exit(ctx, pane_id, code);
    }
    if code != 0 {
        crate::ops::sound::cue(ctx, crate::platform::sound::Cue::Error);
    }
    if !should_close {
        if !local && was_history_loading {
            let _ = crate::ops::search::restart_search_after_pane_output(ctx, pane_id);
        }
        return Update::full();
    }
    // A clean exit closes the pane on its own; only a failure code is worth surfacing.
    if code != 0 {
        crate::pane::pty_events::notify_error(
            ctx,
            format!("Pane {pane_id} exited"),
            format!("Status {code}"),
        );
    }
    remove_pane_after_exit(ctx, pane_id, false)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pane_logging_changed(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    pane_id: PaneId,
    local: bool,
    generation: u64,
    enabled: bool,
    path: Option<String>,
    error: Option<String>,
) -> Update {
    if epoch != ctx.state.runtime_epoch {
        return Update::none();
    }
    if let Some(pane) = find_pane_in_namespace_mut(&mut ctx.state, pane_id, local)
        && pane.pty_generation == generation
    {
        pane.logging = enabled;
    }
    // Starting logging is worth a toast because it reports the log path, which is chosen by the
    // server and knowable nowhere else. Stopping reveals nothing the user did not just ask for.
    match error {
        Some(error) => {
            crate::pane::pty_events::notify_error(ctx, "Logging failed", error);
        }
        None if enabled => match path {
            Some(path) => {
                crate::pane::pty_events::notify_path_info(
                    ctx,
                    format!("Logging pane {pane_id}"),
                    path.clone(),
                    path,
                );
            }
            None => {
                crate::pane::pty_events::notify_info(
                    ctx,
                    format!("Logging pane {pane_id} to log file"),
                );
            }
        },
        None => {}
    }
    Update::full()
}

pub(crate) fn predictive_echo_timeout(ctx: &mut Context<AppRoot>, seq: u64) -> Update {
    let (view_changed, rearm) = ctx
        .state
        .predictive_echo
        .on_timeout(seq, std::time::Instant::now());
    let command = rearm.map(|(next_seq, delay)| {
        ctx.link()
            .command_after(delay, move |link: CommandLink<crate::Msg>| {
                link.send(crate::Msg::PredictiveEchoTimeout(next_seq));
            })
    });
    match (view_changed, command) {
        (true, Some(command)) => Update::full_with_command(command),
        (true, None) => Update::full(),
        (false, Some(command)) => Update::command_only(command),
        (false, None) => Update::none(),
    }
}

pub(crate) fn flush_pane_resizes(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    generation: u64,
) -> Update {
    if epoch != ctx.state.runtime_epoch {
        return crate::pane::pty_events::flush_background_resizes(
            &mut ctx.state,
            epoch,
            generation,
        );
    }
    crate::pane::pty_events::flush_pending_resizes(ctx, generation);
    Update::none()
}

/// Work units of binary scrollback history applied per UI tick so large snapshots never stall
/// keyboard input or live PTY echo.
const HISTORY_HYDRATION_WORK_BUDGET: usize = 4_096;

fn schedule_history_hydration(ctx: &mut Context<AppRoot>, epoch: u64) -> Update {
    let Some(attachment) = ctx.state.attachment_for_epoch_mut(epoch) else {
        return Update::none();
    };
    if attachment.history_hydration_scheduled {
        return Update::none();
    }
    attachment.history_hydration_scheduled = true;
    let command = ctx.link().command_after(
        std::time::Duration::from_millis(1),
        move |link: CommandLink<crate::Msg>| {
            link.send(crate::Msg::HistoryHydrationTick { epoch });
        },
    );
    Update::command_only(command)
}

fn request_single_pane_replay(
    ctx: &crate::state::State,
    epoch: u64,
    pane_id: PaneId,
    generation: u64,
) {
    if let Some(client) = ctx
        .attachment_for_epoch(epoch)
        .and_then(|attachment| attachment.session_client.as_ref())
    {
        client.request_pane_replay(pane_id, generation);
    }
}

/// Queue a reader-thread-decoded binary scrollback history snapshot onto `pane_id` and apply one
/// bounded slice immediately, scheduling incremental hydration ticks if rows remain.
pub(crate) fn pane_history_snapshot(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    pane_id: PaneId,
    generation: u64,
    snapshot: std::sync::Arc<std::sync::Mutex<Option<tui_lipan::TerminalHistorySnapshot>>>,
) -> Update {
    let Some(snapshot) = snapshot.lock().ok().and_then(|mut guard| guard.take()) else {
        return Update::none();
    };
    enum StepOutcome {
        Ignore,
        Fallback,
        Done { paint: bool },
        More { paint: bool },
    }
    let is_current = epoch == ctx.state.runtime_epoch;
    let outcome = match ctx
        .state
        .attachment_for_epoch_mut(epoch)
        .and_then(|attachment| attachment.find_pane_mut(pane_id))
    {
        Some(pane) if pane.pty_generation == generation => {
            match pane.terminal.queue_history_snapshot(snapshot) {
                crate::pane::HistoryQueueOutcome::ClearInvalidated => {
                    StepOutcome::Done { paint: is_current }
                }
                crate::pane::HistoryQueueOutcome::Fallback => StepOutcome::Fallback,
                crate::pane::HistoryQueueOutcome::Queued => {
                    pane.mouse_selection = None;
                    match pane
                        .terminal
                        .step_history_hydration(HISTORY_HYDRATION_WORK_BUDGET)
                    {
                        Ok(true) => StepOutcome::More { paint: is_current },
                        Ok(false) => StepOutcome::Done { paint: is_current },
                        Err(_) => StepOutcome::Fallback,
                    }
                }
            }
        }
        Some(pane) if pane.pty_generation < generation => StepOutcome::Fallback,
        _ => StepOutcome::Ignore,
    };
    match outcome {
        StepOutcome::Ignore => Update::none(),
        StepOutcome::Fallback => {
            request_single_pane_replay(&ctx.state, epoch, pane_id, generation);
            Update::none()
        }
        StepOutcome::Done { paint } => {
            if paint
                && let Some(copy) = ctx.state.copy_mode.as_mut()
                && copy.target == pane_id
            {
                copy.search_matches.clear();
                copy.search_current = 0;
            }
            let mut update = if paint && ctx.state.pane_is_rendered(pane_id) {
                Update::terminal_paint()
            } else {
                Update::none()
            };
            if paint
                && let Some(search_update) =
                    crate::ops::search::restart_search_after_pane_output(ctx, pane_id)
            {
                update = update.merge(search_update);
            }
            update
        }
        StepOutcome::More { paint } => {
            // If scrollback search is already open with a query, finish hydrating immediately and
            // rescan so the user sees results right away instead of waiting for tick slices.
            if paint
                && ctx
                    .state
                    .search
                    .as_ref()
                    .is_some_and(|search| !search.input.text().trim().is_empty())
                && let Some(search_update) =
                    crate::ops::search::restart_search_after_pane_output(ctx, pane_id)
            {
                let mut update = if ctx.state.pane_is_rendered(pane_id) {
                    Update::terminal_paint().merge(search_update)
                } else {
                    search_update
                };
                if ctx
                    .state
                    .attachment_for_epoch_mut(epoch)
                    .and_then(|attachment| attachment.find_pane_mut(pane_id))
                    .is_some_and(|pane| pane.terminal.take_history_hydration_failed())
                {
                    request_single_pane_replay(&ctx.state, epoch, pane_id, generation);
                } else if ctx
                    .state
                    .attachment_for_epoch_mut(epoch)
                    .and_then(|attachment| attachment.find_pane_mut(pane_id))
                    .is_some_and(|pane| pane.terminal.has_pending_history())
                {
                    update = update.merge(schedule_history_hydration(ctx, epoch));
                }
                return update;
            }
            let tick = schedule_history_hydration(ctx, epoch);
            if paint && ctx.state.pane_is_rendered(pane_id) {
                Update::terminal_paint().merge(tick)
            } else {
                tick
            }
        }
    }
}

/// Reader-thread binary history reassembly or decode failed: request a single-pane full VT replay
/// without disconnecting the session.
pub(crate) fn pane_history_fallback(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    pane_id: PaneId,
    generation: u64,
) -> Update {
    request_single_pane_replay(&ctx.state, epoch, pane_id, generation);
    Update::none()
}

/// Apply one bounded slice of pending binary scrollback history on `epoch`, then reschedule only if
/// additional rows remain.
pub(crate) fn history_hydration_tick(ctx: &mut Context<AppRoot>, epoch: u64) -> Update {
    let is_current = epoch == ctx.state.runtime_epoch;
    let mut painted_pane: Option<PaneId> = None;
    let mut finished_pane: Option<PaneId> = None;
    let mut fallbacks: Vec<(PaneId, u64)> = Vec::new();
    let mut more_pending = false;

    if let Some(attachment) = ctx.state.attachment_for_epoch_mut(epoch) {
        attachment.history_hydration_scheduled = false;
        let active_ws = attachment.active_workspace;
        let ws_len = attachment.workspaces.len();
        let mut stepped = false;
        for offset in 0..ws_len {
            let ws_idx = if offset == 0 && active_ws < ws_len {
                active_ws
            } else {
                let candidate = if active_ws < ws_len && offset <= active_ws {
                    offset - 1
                } else {
                    offset
                };
                if candidate >= ws_len {
                    continue;
                }
                candidate
            };
            for pane in &mut attachment.workspaces[ws_idx].panes {
                if pane.terminal.take_history_hydration_failed() {
                    fallbacks.push((pane.id, pane.pty_generation));
                }
                if !pane.terminal.has_pending_history() {
                    continue;
                }
                if !stepped {
                    stepped = true;
                    pane.mouse_selection = None;
                    match pane
                        .terminal
                        .step_history_hydration(HISTORY_HYDRATION_WORK_BUDGET)
                    {
                        Ok(true) => {
                            more_pending = true;
                            painted_pane = Some(pane.id);
                        }
                        Ok(false) => {
                            painted_pane = Some(pane.id);
                            finished_pane = Some(pane.id);
                        }
                        Err(_) => {
                            fallbacks.push((pane.id, pane.pty_generation));
                        }
                    }
                } else {
                    more_pending = true;
                }
            }
        }
    }

    for (pane_id, generation) in fallbacks {
        request_single_pane_replay(&ctx.state, epoch, pane_id, generation);
    }
    let mut update =
        if is_current && painted_pane.is_some_and(|pane_id| ctx.state.pane_is_rendered(pane_id)) {
            Update::terminal_paint()
        } else {
            Update::none()
        };
    if is_current && let Some(pane_id) = finished_pane {
        if let Some(copy) = ctx.state.copy_mode.as_mut()
            && copy.target == pane_id
        {
            copy.search_matches.clear();
            copy.search_current = 0;
        }
        if let Some(search_update) =
            crate::ops::search::restart_search_after_pane_output(ctx, pane_id)
        {
            update = update.merge(search_update);
        }
    }
    if more_pending {
        update = update.merge(schedule_history_hydration(ctx, epoch));
    }
    update
}

/// A pane the user already closed is expected to exit, so `hold_on_exit` must not keep its shell
/// around and the exit must not be surfaced.
pub(crate) fn should_hold_on_exit(hold_on_exit: bool, closing: bool) -> bool {
    hold_on_exit && !closing
}
