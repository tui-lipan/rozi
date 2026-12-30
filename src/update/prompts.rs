use tui_lipan::prelude::*;

use crate::ops::focus::{
    request_askpass_focus, request_current_pane_focus, request_rename_focus,
    request_save_profile_focus, request_search_focus,
};
use crate::ops::identity::{apply_rename_pane, close_rename_pane as close_pane_rename};
use crate::ops::profile::{
    cancel_profile_picker, close_save_profile_prompt, profile_picker_delete_key,
    profile_picker_query_changed as change_profile_query, profile_picker_selection_changed,
    profile_picker_set_default as set_default_profile, select_profile as choose_profile,
    submit_save_profile as save_profile,
};
use crate::ops::search::{recompute_search, search_next as next_search, select_search_match};
use crate::{AppRoot, session};

pub(super) fn close_search(ctx: &mut Context<AppRoot>) -> Update {
    let from_copy_mode = ctx
        .state
        .search
        .as_ref()
        .is_some_and(|search| search.from_copy_mode);
    if from_copy_mode {
        crate::ops::search::finish_copy_mode_search(ctx, false);
        request_current_pane_focus(ctx);
        return Update::full();
    }
    ctx.state.search = None;
    ctx.state.commands_dirty = true;
    request_current_pane_focus(ctx);
    Update::full()
}

pub(super) fn search_query_changed(ctx: &mut Context<AppRoot>, query: String) -> Update {
    if let Some(search) = ctx.state.search.as_mut() {
        let cursor = query.len();
        search.input.set_text(query);
        search.input.set_cursor(cursor);
        search.input.set_anchor(None);
    }
    recompute_search(ctx)
}

pub(super) fn search_next(ctx: &mut Context<AppRoot>, backward: bool) -> Update {
    next_search(ctx, backward)
}

pub(super) fn search_select(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    select_search_match(ctx, index)
}

pub(super) fn search_activate(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    select_search_match(ctx, index);
    if ctx.state.search.as_ref().is_some_and(|search| {
        search.refresh_matches.is_some() || (search.matches.is_empty() && search.history_loading)
    }) {
        request_search_focus(ctx);
        return Update::full();
    }
    let from_copy_mode = ctx
        .state
        .search
        .as_ref()
        .is_some_and(|search| search.from_copy_mode);
    if from_copy_mode {
        crate::ops::search::finish_copy_mode_search(ctx, true);
        request_current_pane_focus(ctx);
        return Update::full();
    }
    ctx.state.search = None;
    ctx.state.commands_dirty = true;
    request_current_pane_focus(ctx);
    Update::full()
}

pub(super) fn search_cycle_scope(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::search::cycle_search_scope(ctx)
}

pub(super) fn close_rename_pane(ctx: &mut Context<AppRoot>) -> Update {
    let update = close_pane_rename(ctx);
    request_current_pane_focus(ctx);
    update
}

pub(super) fn rename_pane_changed(ctx: &mut Context<AppRoot>, event: InputEvent) -> Update {
    if let Some(rename) = ctx.state.rename.as_mut() {
        event.apply_to(&mut rename.input);
    }
    request_rename_focus(ctx);
    Update::full()
}

pub(super) fn submit_rename_pane(ctx: &mut Context<AppRoot>) -> Update {
    let update = apply_rename_pane(ctx);
    request_current_pane_focus(ctx);
    update
}

pub(super) fn close_rename_session(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::session::close_rename_session(ctx)
}

pub(super) fn rename_session_changed(ctx: &mut Context<AppRoot>, event: InputEvent) -> Update {
    if let Some(rename) = ctx.state.rename_session.as_mut() {
        event.apply_to(&mut rename.input);
        // Editing is a change of mind: an armed "close it" must not survive typing a name and
        // clearing it again, or the next Enter would close without ever having said so.
        if let Some(leave) = rename.leave.as_mut() {
            leave.armed = false;
        }
        // The rejection described the text that was there; once it changes, the verdict is stale.
        rename.error = None;
    }
    crate::ops::focus::request_rename_session_focus(ctx);
    Update::full()
}

pub(super) fn submit_rename_session(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::session::apply_rename_session(ctx)
}

pub(super) fn close_save_profile(ctx: &mut Context<AppRoot>) -> Update {
    close_save_profile_prompt(ctx)
}

pub(super) fn save_profile_name_changed(ctx: &mut Context<AppRoot>, event: InputEvent) -> Update {
    if let Some(prompt) = ctx.state.save_profile_prompt.as_mut() {
        event.apply_to(&mut prompt.input);
        prompt.pending_overwrite = false;
    }
    request_save_profile_focus(ctx);
    Update::full()
}

pub(super) fn submit_save_profile(ctx: &mut Context<AppRoot>) -> Update {
    save_profile(ctx)
}

pub(super) fn close_profile_picker(ctx: &mut Context<AppRoot>) -> Update {
    let update = cancel_profile_picker(ctx);
    request_current_pane_focus(ctx);
    update
}

pub(super) fn profile_sessions_discovered(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    rows: Vec<crate::session::discovery::DiscoveredSession>,
) -> Update {
    crate::ops::profile::apply_profile_sessions(ctx, epoch, rows)
}

pub(super) fn profile_picker_apply(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::profile::apply_selected_profile_in_place(ctx)
}

pub(super) fn profile_picker_open_as(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::profile::open_selected_profile_as(ctx)
}

pub(super) fn profile_picker_new(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::profile::open_save_profile_prompt(ctx)
}

pub(super) fn profile_picker_query_changed(ctx: &mut Context<AppRoot>, query: String) -> Update {
    change_profile_query(ctx, query)
}

pub(super) fn profile_picker_select(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    profile_picker_selection_changed(ctx, index)
}

pub(super) fn profile_picker_set_default(ctx: &mut Context<AppRoot>) -> Update {
    set_default_profile(ctx)
}

pub(super) fn profile_picker_delete(ctx: &mut Context<AppRoot>) -> Update {
    profile_picker_delete_key(ctx)
}

pub(super) fn select_profile(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let update = choose_profile(ctx, index);
    if !ctx.state.show_profile_picker {
        request_current_pane_focus(ctx);
    }
    update
}

pub(super) fn close_session_picker(ctx: &mut Context<AppRoot>) -> Update {
    // While the tab waits for its host, closing calls that off first, so nothing asks for a
    // password on behalf of a connection the user has turned away from.
    let connecting = ctx
        .state
        .session_picker
        .as_ref()
        .and_then(|picker| picker.tab.remote_target().cloned());
    if let Some(target) = connecting
        && crate::ops::session::remotes::cancel_host_connection(ctx, &target)
    {
        return Update::full();
    }
    crate::ops::session::close_session_picker(ctx)
}

pub(super) fn sessions_discovered(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    rows: Vec<session::discovery::DiscoveredSession>,
    host_status: crate::ops::session::HostProbeStatus,
) -> Update {
    crate::ops::session::apply_discovered_sessions(ctx, epoch, rows, host_status)
}

pub(super) fn session_picker_query_changed(ctx: &mut Context<AppRoot>, query: String) -> Update {
    crate::ops::session::set_session_picker_query(ctx, query)
}

pub(super) fn session_picker_select(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    if let Some(picker) = ctx.state.session_picker.as_mut() {
        picker.host = None;
        picker.pending_forget = None;
        picker.selected = index.min(picker.entries.len().saturating_sub(1));
    }
    // Moving the highlight off an armed kill/restart row cancels its confirmation.
    let moved_off_armed = ctx.state.session_picker.as_ref().is_some_and(|picker| {
        picker
            .pending_kill
            .is_some_and(|index| index != picker.selected)
            || picker
                .pending_restart
                .is_some_and(|index| index != picker.selected)
    });
    if moved_off_armed {
        crate::ops::session::clear_pending_session_arms(ctx);
    }
    Update::full()
}

pub(super) fn session_picker_activate(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    crate::ops::session::activate_selected_session(ctx, index)
}

pub(super) fn session_picker_create_from_query(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::session::open_create_session(ctx)
}

pub(super) fn session_picker_kill_selected(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::session::kill_selected_session(ctx)
}

pub(super) fn session_picker_restart_selected(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::session::restart_selected_session(ctx)
}

pub(super) fn session_picker_disconnect_attachment(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::session::disconnect_selected_attachment(ctx)
}

pub(super) fn session_picker_name_current(ctx: &mut Context<AppRoot>) -> Update {
    crate::ops::session::open_rename_session(ctx)
}

pub(super) fn close_collaboration(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.collaboration = None;
    ctx.state.commands_dirty = true;
    request_current_pane_focus(ctx);
    Update::full()
}

pub(super) fn collaboration_query_changed(ctx: &mut Context<AppRoot>, query: String) -> Update {
    if let Some(collaboration) = ctx.state.collaboration.as_mut() {
        collaboration.query = query;
        // Re-filtering moves what is highlighted; an arming aimed at the old row must not survive.
        collaboration.pending_kick = None;
    }
    Update::full()
}

pub(super) fn collaboration_select(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    if let Some(list) = ctx.state.collaboration.as_mut() {
        // The view clamps this against its state-dependent mix of control actions and other
        // clients. Keeping the requested item here avoids duplicating that derivation in update.
        // Moving the highlight off an armed removal cancels its confirmation.
        if list.selected != index {
            list.pending_kick = None;
        }
        list.selected = index;
    }
    Update::full()
}

pub(super) fn collaboration_grant(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    crate::ops::session::grant_control(ctx, index)
}

pub(super) fn collaboration_decline(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    crate::ops::session::decline_control(ctx, index)
}

pub(super) fn collaboration_kick(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    crate::ops::session::evict_client(ctx, index)
}

/// Show an ssh prompt, or queue it behind the one already on screen.
///
/// Raised from the askpass broker's worker thread while some other overlay may be open. The picker
/// the user was driving stays dimmed underneath; only focus moves, so answering a prompt returns
/// them where they were.
///
/// A prompt from a connection the user already refused is declined for them: `ssh` re-asks
/// whatever the helper says, so showing it again would make Esc mean "ask me a fourth time".
fn install_attempt_is_current(state: &crate::state::State, probe_epoch: Option<u64>) -> bool {
    state.config.remote.install != crate::config::RemoteInstallPolicy::Never
        && probe_epoch.is_none_or(|epoch| state.remote.connection_at(epoch).is_some())
}

fn attach_attempt_is_current(state: &crate::state::State, attach_epoch: Option<u64>) -> bool {
    attach_epoch.is_none_or(|epoch| {
        state.runtime_epoch == epoch
            && state
                .current()
                .pending_session_attach
                .as_ref()
                .is_some_and(|pending| pending.epoch == epoch && pending.request.is_reconnect())
            && !crate::session::bootstrap::remote_attach_cancelled(epoch)
    })
}

pub(crate) fn askpass_prompt(
    ctx: &mut Context<AppRoot>,
    mut entry: crate::state::AskpassPrompt,
) -> Update {
    let id = entry.id;
    let wanted = attach_attempt_is_current(&ctx.state, entry.attach_epoch)
        && entry
            .connect_epoch
            .is_none_or(|epoch| ctx.state.remote.connection_at(epoch).is_some());
    if !wanted {
        crate::session::remote::askpass::cancel(id);
        return Update::none();
    }
    if let crate::session::remote::AskpassKind::Install { probe_epoch, .. } = entry.kind {
        if !install_attempt_is_current(&ctx.state, probe_epoch) {
            crate::session::remote::askpass::cancel(id);
            return Update::none();
        }
        if ctx.state.config.remote.install == crate::config::RemoteInstallPolicy::Always {
            crate::session::remote::askpass::answer(id, "yes".into());
            return Update::none();
        }
    }
    if ctx.state.askpass_history.refuses(&entry.session) {
        crate::session::remote::askpass::cancel(id);
        return Update::none();
    }
    entry.error = ctx
        .state
        .askpass_history
        .is_retry_of(&entry.session, &entry.prompt)
        .then(|| "Rejected - try again".to_string());
    // What ssh asks cannot wait. This can, and would cover how the last thing agreed to ended.
    if matches!(
        entry.kind,
        crate::session::remote::AskpassKind::KeyLogin { .. }
    ) {
        match crate::ops::task_card::hold(ctx, entry) {
            Some(offer) => entry = offer,
            None => return Update::none(),
        }
    }
    match ctx.state.askpass.as_mut() {
        Some(askpass) => askpass.queued.push_back(entry),
        None => {
            ctx.state.askpass = Some(crate::state::AskpassState::new(entry));
            ctx.state.commands_dirty = true;
            request_askpass_focus(ctx);
        }
    }
    Update::full()
}

/// Cancel prompts that belong to an attach which can no longer accept their answers. This covers
/// prompts already visible as well as queued ones; future arrivals are rejected by
/// [`attach_attempt_is_current`].
pub(crate) fn cancel_attach_askpass(ctx: &mut Context<AppRoot>, epoch: u64) {
    cancel_askpass_where(ctx, |prompt| prompt.attach_epoch == Some(epoch));
}

/// Cancel the prompts of a host connection that was called off.
pub(crate) fn cancel_connect_askpass(ctx: &mut Context<AppRoot>, epoch: u64) {
    cancel_askpass_where(ctx, |prompt| prompt.connect_epoch == Some(epoch));
}

fn cancel_askpass_where(
    ctx: &mut Context<AppRoot>,
    cancelled: impl Fn(&crate::state::AskpassPrompt) -> bool,
) {
    cancel_queued_askpass_where(ctx, &cancelled);
    let Some(current) = ctx.state.askpass.as_ref().map(|askpass| &askpass.current) else {
        return;
    };
    if cancelled(current) {
        crate::session::remote::askpass::cancel(current.id);
        let _ = close_or_advance_askpass(ctx);
    }
}

fn cancel_queued_askpass_where(
    ctx: &mut Context<AppRoot>,
    cancelled: impl Fn(&crate::state::AskpassPrompt) -> bool,
) {
    if let Some(askpass) = ctx.state.askpass.as_mut() {
        askpass.queued.retain(|prompt| {
            let cancel = cancelled(prompt);
            if cancel {
                crate::session::remote::askpass::cancel(prompt.id);
            }
            !cancel
        });
    }
}

/// The helper stopped waiting. Only the prompt it names goes away; a queued one behind it is a
/// different ssh still waiting on an answer.
pub(super) fn askpass_expired(ctx: &mut Context<AppRoot>, id: u64) -> Update {
    if let Some(card) = ctx.state.task_card.as_mut() {
        card.held.retain(|offer| offer.id != id);
    }
    let Some(askpass) = ctx.state.askpass.as_mut() else {
        return Update::none();
    };
    if askpass.discard(id) {
        return close_or_advance_askpass(ctx);
    }
    Update::full()
}

pub(super) fn askpass_changed(ctx: &mut Context<AppRoot>, event: InputEvent) -> Update {
    if let Some(askpass) = ctx.state.askpass.as_mut() {
        event.apply_to(&mut askpass.input);
    }
    request_askpass_focus(ctx);
    Update::full()
}

pub(super) fn submit_askpass(ctx: &mut Context<AppRoot>) -> Update {
    let Some(askpass) = ctx.state.askpass.as_ref() else {
        return Update::none();
    };
    let answer = askpass.input.text().to_string();
    send_askpass_answer(ctx, answer)
}

/// Answer a chosen-rather-than-typed prompt.
///
/// Both answers are sent as words, because both ends of every question this reaches read words: a
/// host-key `confirm` compares the reply against `yes`, `ask_permission` treats anything that is
/// not `yes` (or empty) as a refusal, and rozi's own install prompt matches on `y`/`yes`. A
/// refusal is deliberately an *answer* rather than a cancellation — the ssh that asked gets its
/// no and fails on its own terms, instead of the whole connection being called off.
pub(super) fn answer_askpass(ctx: &mut Context<AppRoot>, affirmative: bool) -> Update {
    let answer = if affirmative { "yes" } else { "no" };
    send_askpass_answer(ctx, answer.to_string())
}

/// "Never" to the key login offer, the one question here with a third answer.
pub(super) fn never_offer_key_login(ctx: &mut Context<AppRoot>) -> Update {
    let offered = ctx.state.askpass.as_ref().is_some_and(|askpass| {
        matches!(
            askpass.current.kind,
            crate::session::remote::AskpassKind::KeyLogin { .. }
        )
    });
    if !offered {
        return Update::none();
    }
    send_askpass_answer(ctx, "never".to_string())
}

/// Move focus within the answer row of the prompt on screen. Focus is the selection, so this is
/// the whole of its cursor movement.
pub(super) fn askpass_focus_answer(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    if ctx.state.askpass.is_some() {
        crate::ops::focus::request_dialog_answer_focus(ctx, index);
    }
    Update::full()
}

fn send_askpass_answer(ctx: &mut Context<AppRoot>, answer: String) -> Update {
    let Some(askpass) = ctx.state.askpass.as_ref() else {
        return Update::none();
    };
    if let crate::session::remote::AskpassKind::Install { probe_epoch, .. } = askpass.current.kind
        && !install_attempt_is_current(&ctx.state, probe_epoch)
    {
        crate::session::remote::askpass::cancel(askpass.current.id);
        return close_or_advance_askpass(ctx);
    }
    let session = askpass.current.session.clone();
    let (id, prompt) = (askpass.current.id, askpass.current.prompt.clone());
    let card = match askpass.current.kind {
        _ if answer != "yes" => None,
        crate::session::remote::AskpassKind::KeyLogin { plan } => {
            Some(crate::ops::key_login::card(session.clone(), &prompt, plan))
        }
        crate::session::remote::AskpassKind::Install { plan, .. } => Some(
            crate::ops::remote_install::card(session.clone(), &prompt, plan),
        ),
        _ => None,
    };
    if let Some(card) = card {
        crate::ops::task_card::start(ctx, card);
    }
    crate::session::remote::askpass::answer(id, answer);
    ctx.state.askpass_history.answered(&session, &prompt);
    close_or_advance_askpass(ctx)
}

/// Refusing the prompt fails the ssh behind it, which is the only way out of a host that keeps
/// asking for something the user cannot supply.
///
/// The refusal is the end of the whole attempt, not of one dialog: it silences the prompts `ssh`
/// will keep raising, and gives up on the host probe that raised them, so the picker stops
/// spinning on a connection the user has just called off. The ssh itself still runs to its own
/// conclusion; its answer no longer matches a connection, so it lands nowhere.
pub(super) fn cancel_askpass(ctx: &mut Context<AppRoot>) -> Update {
    let Some(askpass) = ctx.state.askpass.as_ref() else {
        return Update::none();
    };
    let id = askpass.current.id;
    let session = askpass.current.session.clone();
    let connection = askpass
        .current
        .connect_epoch
        .and_then(|epoch| ctx.state.remote.connection_at(epoch))
        .map(|connection| connection.target.clone());
    let connect_epoch = askpass.current.connect_epoch;
    crate::session::remote::askpass::cancel(id);
    ctx.state.askpass_history.refused(&session);
    // Anything queued from the same connection is that connection's retries arriving early, so it
    // goes with the refusal. A prompt from some other connection is a different question and stays.
    cancel_queued_askpass_where(ctx, |prompt| {
        prompt.session == session
            || (connect_epoch.is_some() && prompt.connect_epoch == connect_epoch)
    });
    if let Some(target) = connection {
        crate::ops::session::remotes::call_off(ctx, &target);
    }
    close_or_advance_askpass(ctx)
}

/// Retire the prompt on screen: show the next one waiting, or take the modal down and hand focus
/// back to whatever the prompt interrupted.
fn close_or_advance_askpass(ctx: &mut Context<AppRoot>) -> Update {
    let more = ctx
        .state
        .askpass
        .as_mut()
        .is_some_and(crate::state::AskpassState::advance);
    if more {
        request_askpass_focus(ctx);
        return Update::full();
    }
    ctx.state.askpass = None;
    ctx.state.commands_dirty = true;
    if ctx.state.task_card.is_some() {
        crate::ops::focus::request_dialog_answer_focus(ctx, crate::view::DIALOG_REFUSE);
    } else {
        focus_beneath_ssh_prompts(ctx);
    }
    Update::full()
}

/// Hand focus to the dialog an SSH prompt or a task card was covering, or to the pane.
pub(crate) fn focus_beneath_ssh_prompts(ctx: &mut Context<AppRoot>) {
    if ctx.state.show_release_notes {
        crate::ops::focus::request_release_notes_focus(ctx);
    } else if ctx.state.saved_picker.is_some() {
        crate::ops::focus::focus_key(ctx, crate::ops::saved::KEY);
    } else if ctx.state.linked.picking {
        crate::ops::linked::request_focus(ctx);
    } else if ctx.state.pane_preview.is_some() {
        ctx.request_focus(crate::view::PANE_PREVIEW_KEYS);
    } else if ctx
        .state
        .ports_overlay
        .as_ref()
        .is_some_and(|overlay| overlay.form.is_some())
    {
        crate::ops::focus::request_port_form_focus(ctx);
    } else if ctx.state.ports_overlay.is_some() {
        crate::ops::focus::request_ports_overlay_focus(ctx);
    } else if ctx
        .state
        .agent_peers_overlay
        .as_ref()
        .is_some_and(|overlay| overlay.identity_prompt.is_some())
    {
        crate::ops::focus::request_peer_identity_focus(ctx);
    } else if ctx
        .state
        .agent_peers_overlay
        .as_ref()
        .is_some_and(|overlay| overlay.form.is_some())
    {
        crate::ops::focus::request_peer_form_focus(ctx);
    } else if ctx.state.agent_peers_overlay.is_some() {
        crate::ops::focus::request_agent_peers_focus(ctx);
    } else if ctx.state.show_session_picker {
        crate::ops::focus::request_session_picker_focus(ctx);
    } else if ctx.state.agent_picker.is_some() {
        crate::ops::focus::request_agent_picker_focus(ctx);
    } else if ctx.state.agent_conversations.is_some() {
        crate::ops::agent_conversations::request_focus(ctx);
    } else if ctx.state.sharing.is_some() {
        crate::ops::focus::request_sharing_focus(ctx);
    } else if ctx.state.phone_pairing.is_some() {
        crate::ops::focus::request_phone_pairing_focus(ctx);
    } else {
        request_current_pane_focus(ctx);
    }
}

pub(super) fn follow_prompt_select(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    if let Some(prompt) = ctx.state.follow_prompt.as_mut() {
        prompt.selected = index.min(crate::state::FollowChoice::ALL.len() - 1);
    }
    Update::full()
}

pub(super) fn follow_prompt_choose(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(choice) = crate::state::FollowChoice::ALL.get(index).copied() else {
        return Update::full();
    };
    crate::ops::session::resolve_follow_prompt(ctx, choice)
}

#[cfg(test)]
mod askpass_scope_tests {
    use super::attach_attempt_is_current;

    #[test]
    fn only_the_current_reconnect_may_raise_a_scoped_askpass_prompt() {
        let mut state = crate::state::State::new(
            crate::config::Config::default(),
            tui_lipan::Theme::default(),
        );
        let epoch = state.runtime_epoch;
        assert!(attach_attempt_is_current(&state, None));
        assert!(!attach_attempt_is_current(&state, Some(epoch)));

        state.current_mut().pending_session_attach = Some(crate::state::PendingSessionAttach {
            epoch,
            request: crate::state::AttachRequest::new("dev", crate::state::AttachMode::Reconnect)
                .on_host(Some(crate::session::remote::RemoteTarget::Alias(
                    "workbox".into(),
                ))),
            client: None,
            left: None,
            parked_epoch: None,
        });
        assert!(attach_attempt_is_current(&state, Some(epoch)));
        assert!(!attach_attempt_is_current(
            &state,
            Some(epoch.wrapping_add(1))
        ));
    }
}
