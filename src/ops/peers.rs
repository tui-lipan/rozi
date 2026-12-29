//! Operations and live status for the native `Agent peers…` overlay.

use tui_lipan::prelude::*;
use tui_lipan::{ItemDescription, SearchItem, SearchMatchMode};

use crate::AppRoot;
use crate::config::RemotePeerConfig;
use crate::session::remote::peer_bridge::PeerBridgeStatus;
use crate::session::remote::{parse_remote_target, valid_peer_identity, valid_peer_remote};
use crate::state::{
    AgentPeersOverlayState, PeerFormField, PeerFormState, PeerIdentityPromptState, PeerRowKey,
    PendingPeerRemove, State,
};
use crate::view::vocabulary::{SEPARATOR, fields};

const INCOMING_PEERS_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// UI events and actions routed through [`crate::Msg::Peers`].
#[derive(Clone)]
pub enum PeerMsg {
    CloseOverlay,
    QueryChanged(String),
    Select(PeerRowKey),
    Activate(PeerRowKey),
    OpenAddForm,
    OpenEditForm,
    CloseForm,
    FormChanged(PeerFormField, InputEvent),
    FormClicked(PeerFormField),
    FormToggleBridge,
    SubmitForm,
    OpenIdentityPrompt,
    CloseIdentityPrompt,
    IdentityChanged(InputEvent),
    SubmitIdentity,
    RemoveSelected,
    BridgeStatusChanged,
    IncomingRefreshed { epoch: u64, peers: Vec<String> },
}

/// Visual status for a configured peer row in `Agent peers…`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeerRowStatus {
    Bridged,
    Connecting,
    DirectSsh,
    Unsupported,
    Offline,
    Incoming,
}

/// Open the `Agent peers…` overlay, snapshotting any live incoming bridges on this machine.
pub(crate) fn open_overlay(ctx: &mut Context<AppRoot>) -> Update {
    crate::actions::clear_non_settings_overlays(ctx);
    let incoming = discover_incoming_peers();
    let selected = first_row_key(&ctx.state, &incoming);
    ctx.state.agent_peers_overlay = Some(AgentPeersOverlayState::new(selected, incoming));
    ctx.state.agent_peers_overlay_epoch = ctx.state.agent_peers_overlay_epoch.wrapping_add(1);
    let epoch = ctx.state.agent_peers_overlay_epoch;
    crate::ops::focus::request_agent_peers_focus(ctx);
    Update::full_with_command(incoming_watch_command(ctx.link(), epoch))
}

pub(crate) fn close_overlay(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.agent_peers_overlay = None;
    ctx.state.agent_peers_overlay_epoch = ctx.state.agent_peers_overlay_epoch.wrapping_add(1);
    crate::ops::focus::request_current_pane_focus(ctx);
    Update::full()
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, msg: PeerMsg) -> Update {
    match msg {
        PeerMsg::CloseOverlay => close_overlay(ctx),
        PeerMsg::QueryChanged(text) => {
            if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
                overlay.query.set_text(&text);
                overlay.pending_remove = None;
            }
            Update::full()
        }
        PeerMsg::Select(key) => {
            if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
                if overlay.selected.as_ref() != Some(&key) {
                    overlay.pending_remove = None;
                }
                overlay.selected = Some(key);
            }
            Update::full()
        }
        PeerMsg::Activate(key) => toggle_bridge_for(ctx, &key),
        PeerMsg::OpenAddForm => open_add_form(ctx),
        PeerMsg::OpenEditForm => open_edit_form(ctx),
        PeerMsg::CloseForm => close_form(ctx),
        PeerMsg::FormClicked(field) => {
            if let Some(form) = ctx
                .state
                .agent_peers_overlay
                .as_mut()
                .and_then(|overlay| overlay.form.as_mut())
            {
                form.focus = field;
            }
            Update::full()
        }
        PeerMsg::FormChanged(field, event) => {
            if let Some(form) = ctx
                .state
                .agent_peers_overlay
                .as_mut()
                .and_then(|overlay| overlay.form.as_mut())
            {
                if let Some(input) = form.input_mut(field) {
                    event.apply_to(input);
                    form.focus = field;
                }
                form.error = None;
            }
            Update::full()
        }
        PeerMsg::FormToggleBridge => {
            if let Some(form) = ctx
                .state
                .agent_peers_overlay
                .as_mut()
                .and_then(|overlay| overlay.form.as_mut())
            {
                form.focus = PeerFormField::Bridge;
                form.bridge = !form.bridge;
                form.error = None;
            }
            Update::full()
        }
        PeerMsg::SubmitForm => submit_form(ctx),
        PeerMsg::OpenIdentityPrompt => open_identity_prompt(ctx),
        PeerMsg::CloseIdentityPrompt => close_identity_prompt(ctx),
        PeerMsg::IdentityChanged(event) => {
            if let Some(prompt) = ctx
                .state
                .agent_peers_overlay
                .as_mut()
                .and_then(|overlay| overlay.identity_prompt.as_mut())
            {
                event.apply_to(&mut prompt.input);
                prompt.error = None;
            }
            Update::full()
        }
        PeerMsg::SubmitIdentity => submit_identity(ctx),
        PeerMsg::RemoveSelected => remove_selected(ctx),
        PeerMsg::BridgeStatusChanged => {
            if ctx.state.agent_peers_overlay.is_some() {
                let incoming = discover_incoming_peers();
                if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
                    overlay.incoming_peers = incoming;
                }
                Update::full()
            } else {
                Update::none()
            }
        }
        PeerMsg::IncomingRefreshed { epoch, peers } => {
            if ctx.state.agent_peers_overlay.is_none()
                || epoch != ctx.state.agent_peers_overlay_epoch
            {
                return Update::none();
            }
            let changed = ctx
                .state
                .agent_peers_overlay
                .as_mut()
                .is_some_and(|overlay| {
                    let changed = overlay.incoming_peers != peers;
                    if changed {
                        overlay.incoming_peers = peers;
                    }
                    changed
                });
            let watch = incoming_watch_command(ctx.link(), epoch);
            if changed {
                Update::full_with_command(watch)
            } else {
                Update::command_only(watch)
            }
        }
    }
}

pub(crate) fn peer_form_is_open(state: &State) -> bool {
    state
        .agent_peers_overlay
        .as_ref()
        .is_some_and(|overlay| overlay.form.is_some())
}

pub(crate) fn peer_form_cycle_focus(ctx: &mut Context<AppRoot>, forward: bool) -> Update {
    let Some(form) = ctx
        .state
        .agent_peers_overlay
        .as_mut()
        .and_then(|overlay| overlay.form.as_mut())
    else {
        return Update::none();
    };
    form.cycle_focus(forward);
    crate::ops::focus::request_peer_form_focus(ctx);
    Update::full()
}

pub(crate) fn peer_form_handle_bridge_key(
    ctx: &mut Context<AppRoot>,
    key: &KeyEvent,
) -> Option<Update> {
    let form = ctx
        .state
        .agent_peers_overlay
        .as_ref()
        .and_then(|overlay| overlay.form.as_ref())?;
    if form.focus != PeerFormField::Bridge {
        return None;
    }
    if key.is(KeyCode::Esc) {
        return Some(close_form(ctx));
    }
    if key.code == KeyCode::Enter && !key.mods.ctrl && !key.mods.alt {
        return Some(submit_form(ctx));
    }
    if matches!(
        key.code,
        KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
    ) && !key.mods.ctrl
        && !key.mods.alt
    {
        return Some(handle(ctx, PeerMsg::FormToggleBridge));
    }
    None
}

fn incoming_watch_command(link: &tui_lipan::Link<crate::Msg>, epoch: u64) -> Command {
    link.command_after(
        INCOMING_PEERS_REFRESH_INTERVAL,
        move |link: CommandLink<crate::Msg>| {
            let peers = crate::session::remote::peer_bridge::list_live_incoming_peers();
            link.send(crate::Msg::Peers(PeerMsg::IncomingRefreshed {
                epoch,
                peers,
            }));
        },
    )
}

fn discover_incoming_peers() -> Vec<String> {
    crate::session::remote::peer_bridge::list_live_incoming_peers()
}

fn first_row_key(state: &State, incoming: &[String]) -> Option<PeerRowKey> {
    state
        .config
        .remote
        .peers
        .keys()
        .next()
        .map(|id| PeerRowKey::Configured(id.clone()))
        .or_else(|| {
            incoming
                .iter()
                .find(|peer| !state.config.remote.peers.contains_key(*peer))
                .map(|peer| PeerRowKey::Incoming(peer.clone()))
        })
}

/// Live status and concise right-aligned description for a configured peer row, combining both
/// outbound bridge state (if any) and live incoming reverse-bridge presence.
pub(crate) fn configured_peer_status(
    state: &State,
    overlay: &AgentPeersOverlayState,
    peer_id: &str,
    peer: &RemotePeerConfig,
) -> (PeerRowStatus, String) {
    let has_incoming = overlay
        .incoming_peers
        .iter()
        .any(|candidate| candidate == peer_id);
    let active_bridge = state
        .remote
        .peer_bridges
        .iter()
        .find(|bridge| bridge.peer_id == peer_id);
    if let Some(bridge) = active_bridge {
        return match bridge.status() {
            PeerBridgeStatus::Connected => {
                let description = if has_incoming {
                    fields(["Bridged", peer.remote.as_str(), "incoming"])
                } else {
                    fields(["Bridged", peer.remote.as_str()])
                };
                (PeerRowStatus::Bridged, description)
            }
            PeerBridgeStatus::Connecting => {
                if has_incoming {
                    (
                        PeerRowStatus::Incoming,
                        fields(["Incoming", peer.remote.as_str(), "connecting…"]),
                    )
                } else {
                    (
                        PeerRowStatus::Connecting,
                        fields(["Connecting…", peer.remote.as_str()]),
                    )
                }
            }
            PeerBridgeStatus::Unsupported => {
                if has_incoming {
                    (
                        PeerRowStatus::Incoming,
                        fields(["Incoming", peer.remote.as_str(), "update rozi"]),
                    )
                } else {
                    (
                        PeerRowStatus::Unsupported,
                        fields(["Unsupported", peer.remote.as_str(), "update rozi"]),
                    )
                }
            }
            PeerBridgeStatus::Disconnected => {
                if has_incoming {
                    (
                        PeerRowStatus::Incoming,
                        fields(["Incoming", peer.remote.as_str(), "outbound offline"]),
                    )
                } else {
                    (
                        PeerRowStatus::Offline,
                        fields(["Offline", peer.remote.as_str()]),
                    )
                }
            }
        };
    }
    if has_incoming {
        let description = if !peer.bridge {
            fields(["Incoming", peer.remote.as_str(), "bridge off"])
        } else if state.config.remote.identity.is_none() {
            fields(["Incoming", peer.remote.as_str(), "needs identity"])
        } else {
            fields(["Incoming", peer.remote.as_str()])
        };
        return (PeerRowStatus::Incoming, description);
    }
    if !peer.bridge {
        return (
            PeerRowStatus::DirectSsh,
            fields(["Direct SSH", peer.remote.as_str(), "bridge off"]),
        );
    }
    if state.config.remote.identity.is_none() {
        return (
            PeerRowStatus::DirectSsh,
            fields(["Direct SSH", peer.remote.as_str(), "needs identity"]),
        );
    }
    (
        PeerRowStatus::DirectSsh,
        fields(["Direct SSH", peer.remote.as_str()]),
    )
}

/// Build search items for configured peers and unconfigured incoming live bridges.
pub(crate) fn configured_peer_items(
    state: &State,
    overlay: &AgentPeersOverlayState,
) -> Vec<SearchItem<PeerRowKey>> {
    state
        .config
        .remote
        .peers
        .iter()
        .map(|(id, peer)| {
            let (_, description) = configured_peer_status(state, overlay, id, peer);
            SearchItem::new(id.clone(), PeerRowKey::Configured(id.clone()))
                .description(ItemDescription::new().right(description))
        })
        .collect()
}

pub(crate) fn incoming_peer_items(
    state: &State,
    overlay: &AgentPeersOverlayState,
) -> Vec<SearchItem<PeerRowKey>> {
    overlay
        .incoming_peers
        .iter()
        .filter(|peer| !state.config.remote.peers.contains_key(*peer))
        .map(|peer| {
            SearchItem::new(peer.clone(), PeerRowKey::Incoming(peer.clone()))
                .description(ItemDescription::new().right(fields(["Incoming", "reverse bridge"])))
        })
        .collect()
}

/// The highlighted row key that is currently visible under the active filter query.
pub(crate) fn selected_row_key(
    state: &State,
    overlay: &AgentPeersOverlayState,
) -> Option<PeerRowKey> {
    let query = overlay.query.text().trim();
    let items: Vec<SearchItem<PeerRowKey>> = configured_peer_items(state, overlay)
        .into_iter()
        .chain(incoming_peer_items(state, overlay))
        .collect();
    let visible: Vec<&SearchItem<PeerRowKey>> = if query.is_empty() {
        items.iter().collect()
    } else {
        tui_lipan::rank_search_palette_indices_with_mode(
            &items,
            query,
            SearchMatchMode::Hybrid,
            |_, _, score| score as f64,
        )
        .into_iter()
        .filter_map(|index| items.get(index))
        .collect()
    };
    overlay
        .selected
        .as_ref()
        .filter(|selected| visible.iter().any(|item| &item.value == *selected))
        .cloned()
        .or_else(|| visible.first().map(|item| item.value.clone()))
}

pub(crate) fn row_status(
    state: &State,
    overlay: &AgentPeersOverlayState,
    key: &PeerRowKey,
) -> Option<PeerRowStatus> {
    match key {
        PeerRowKey::Configured(id) => {
            let peer = state.config.remote.peers.get(id)?;
            Some(configured_peer_status(state, overlay, id, peer).0)
        }
        PeerRowKey::Incoming(_) => Some(PeerRowStatus::Incoming),
    }
}

fn toggle_bridge_for(ctx: &mut Context<AppRoot>, key: &PeerRowKey) -> Update {
    let Some(id) = key.configured_id().map(str::to_string) else {
        return Update::none();
    };
    let Some(orig_peer) = ctx.state.config.remote.peers.get(&id).cloned() else {
        return Update::none();
    };
    let mut peer = orig_peer.clone();
    peer.bridge = !peer.bridge;
    if let Err(error) = crate::config::persist_remote_peer_checked(
        Some(&id),
        &id,
        &peer,
        crate::config::RemotePeerExpectation::Matches(&id, &orig_peer),
    ) {
        crate::pane::pty_events::notify_warning(ctx, "Peer setting not saved", error);
        return Update::full();
    }
    ctx.state.config.remote.peers.insert(id.clone(), peer);
    if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
        overlay.pending_remove = None;
        overlay.selected = Some(PeerRowKey::Configured(id));
    }
    // `update::hosts::sync` runs automatically after every update cycle to reconcile bridges.
    Update::full()
}

fn open_add_form(ctx: &mut Context<AppRoot>) -> Update {
    let (prefill_id, prefill_remote) = suggested_new_peer(&ctx.state);
    let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() else {
        return Update::none();
    };
    overlay.pending_remove = None;
    overlay.identity_prompt = None;
    overlay.form = Some(PeerFormState::add(&prefill_id, &prefill_remote));
    crate::ops::focus::request_peer_form_focus(ctx);
    Update::full()
}

fn open_edit_form(ctx: &mut Context<AppRoot>) -> Update {
    let selected = ctx
        .state
        .agent_peers_overlay
        .as_ref()
        .and_then(|overlay| selected_row_key(&ctx.state, overlay))
        .and_then(|key| key.configured_id().map(str::to_string));
    let Some(id) = selected else {
        return Update::none();
    };
    let Some(config) = ctx.state.config.remote.peers.get(&id).cloned() else {
        return Update::none();
    };
    let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() else {
        return Update::none();
    };
    overlay.pending_remove = None;
    overlay.identity_prompt = None;
    overlay.form = Some(PeerFormState::edit(&id, &config));
    crate::ops::focus::request_peer_form_focus(ctx);
    Update::full()
}

fn close_form(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
        overlay.form = None;
    }
    crate::ops::focus::request_agent_peers_focus(ctx);
    Update::full()
}

fn submit_form(ctx: &mut Context<AppRoot>) -> Update {
    let Some((editing_id, original_peer, parsed)) = ctx
        .state
        .agent_peers_overlay
        .as_ref()
        .and_then(|overlay| overlay.form.as_ref())
        .map(|form| {
            (
                form.editing_id.clone(),
                form.original_peer.clone(),
                form.parse_peer(),
            )
        })
    else {
        return Update::none();
    };
    let (id, peer) = match parsed {
        Ok(value) => value,
        Err(error) => return reject_form(ctx, error),
    };
    if ctx.state.config.remote.identity.as_deref() == Some(id.as_str()) {
        return reject_form(
            ctx,
            format!("`{id}` is this machine's own identity; choose the remote peer's name"),
        );
    }
    if editing_id.as_deref() != Some(id.as_str()) && ctx.state.config.remote.peers.contains_key(&id)
    {
        return reject_form(ctx, format!("Peer `{id}` already exists"));
    }
    let persist_result = match (editing_id.as_deref(), original_peer.as_ref()) {
        (Some(orig_id), Some(orig_peer)) => {
            if ctx.state.config.remote.peers.get(orig_id) != Some(orig_peer) {
                return reject_form(
                    ctx,
                    format!(
                        "Peer `{orig_id}` changed or was removed; close and reopen Edit peer to review"
                    ),
                );
            }
            crate::config::persist_remote_peer_checked(
                Some(orig_id),
                &id,
                &peer,
                crate::config::RemotePeerExpectation::Matches(orig_id, orig_peer),
            )
        }
        _ => crate::config::persist_remote_peer_checked(
            None,
            &id,
            &peer,
            crate::config::RemotePeerExpectation::Absent,
        ),
    };
    if let Err(error) = persist_result {
        return reject_form(ctx, error);
    }
    if let Some(old_id) = editing_id.as_deref().filter(|old| *old != id.as_str()) {
        ctx.state.config.remote.peers.remove(old_id);
    }
    ctx.state.config.remote.peers.insert(id.clone(), peer);
    let incoming = discover_incoming_peers();
    if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
        overlay.form = None;
        overlay.selected = Some(PeerRowKey::Configured(id));
        overlay.incoming_peers = incoming;
    }
    // `update::hosts::sync` runs automatically after every update cycle to reconcile bridges.
    crate::ops::focus::request_agent_peers_focus(ctx);
    Update::full()
}

/// Invalidate a stale Edit peer form, identity prompt, or armed removal when a config reload
/// removes or alters the underlying entry on disk.
pub(crate) fn reconcile_on_config_reload(ctx: &mut Context<AppRoot>) {
    let (stale_edit, stale_identity) = {
        let peers = &ctx.state.config.remote.peers;
        let current_identity = &ctx.state.config.remote.identity;
        let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() else {
            return;
        };
        if let Some(pending) = overlay.pending_remove.as_ref()
            && pending.key.configured_id().and_then(|id| peers.get(id)) != Some(&pending.peer)
        {
            overlay.pending_remove = None;
        }
        let stale_edit = overlay.form.as_ref().and_then(|form| {
            let orig_id = form.editing_id.as_deref()?;
            let orig_peer = form.original_peer.as_ref()?;
            (peers.get(orig_id) != Some(orig_peer)).then(|| orig_id.to_string())
        });
        let stale_identity = overlay
            .identity_prompt
            .as_ref()
            .is_some_and(|prompt| &prompt.original_identity != current_identity);
        (stale_edit, stale_identity)
    };
    if stale_edit.is_some() || stale_identity {
        let should_focus_overlay = if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
            if stale_edit.is_some() {
                overlay.form = None;
            }
            if stale_identity {
                overlay.identity_prompt = None;
            }
            overlay.form.is_none() && overlay.identity_prompt.is_none()
        } else {
            false
        };
        if should_focus_overlay {
            crate::ops::focus::request_agent_peers_focus(ctx);
        }
        if let Some(orig_id) = stale_edit {
            crate::pane::pty_events::notify_warning(
                ctx,
                "Peer edit cancelled",
                format!("`{orig_id}` changed or was removed in config.toml"),
            );
        }
        if stale_identity {
            crate::pane::pty_events::notify_warning(
                ctx,
                "Identity edit cancelled",
                "Local peer identity changed or was cleared in config.toml",
            );
        }
    }
}

fn reject_form(ctx: &mut Context<AppRoot>, error: String) -> Update {
    if let Some(form) = ctx
        .state
        .agent_peers_overlay
        .as_mut()
        .and_then(|overlay| overlay.form.as_mut())
    {
        form.error = Some(error);
        crate::ops::focus::request_peer_form_focus(ctx);
    }
    Update::full()
}

fn open_identity_prompt(ctx: &mut Context<AppRoot>) -> Update {
    let current = ctx.state.config.remote.identity.clone();
    let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() else {
        return Update::none();
    };
    overlay.pending_remove = None;
    overlay.form = None;
    overlay.identity_prompt = Some(PeerIdentityPromptState::new(current.as_deref()));
    crate::ops::focus::request_peer_identity_focus(ctx);
    Update::full()
}

fn close_identity_prompt(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
        overlay.identity_prompt = None;
    }
    crate::ops::focus::request_agent_peers_focus(ctx);
    Update::full()
}

fn submit_identity(ctx: &mut Context<AppRoot>) -> Update {
    let Some((original_identity, parsed)) = ctx
        .state
        .agent_peers_overlay
        .as_ref()
        .and_then(|overlay| overlay.identity_prompt.as_ref())
        .map(|prompt| (prompt.original_identity.clone(), prompt.parse_identity()))
    else {
        return Update::none();
    };
    let identity = match parsed {
        Ok(value) => value,
        Err(error) => return reject_identity_prompt(ctx, error),
    };
    if let Some(ref id) = identity
        && ctx.state.config.remote.peers.contains_key(id)
    {
        return reject_identity_prompt(
            ctx,
            format!(
                "`{id}` is already configured as a remote peer; choose this machine's own name"
            ),
        );
    }
    if ctx.state.config.remote.identity != original_identity {
        return reject_identity_prompt(
            ctx,
            "Local peer identity changed in config.toml; close and reopen Peer identity to review"
                .into(),
        );
    }
    if let Err(error) = crate::config::persist_remote_identity_checked(
        identity.as_deref(),
        original_identity.as_deref(),
    ) {
        return reject_identity_prompt(ctx, error);
    }
    ctx.state.config.remote.identity = identity;
    if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
        overlay.identity_prompt = None;
    }
    // `update::hosts::sync` runs automatically after every update cycle to reconcile bridges.
    crate::ops::focus::request_agent_peers_focus(ctx);
    Update::full()
}

fn reject_identity_prompt(ctx: &mut Context<AppRoot>, error: String) -> Update {
    if let Some(prompt) = ctx
        .state
        .agent_peers_overlay
        .as_mut()
        .and_then(|overlay| overlay.identity_prompt.as_mut())
    {
        prompt.error = Some(error);
    }
    crate::ops::focus::request_peer_identity_focus(ctx);
    Update::full()
}

fn remove_selected(ctx: &mut Context<AppRoot>) -> Update {
    let selected = ctx
        .state
        .agent_peers_overlay
        .as_ref()
        .and_then(|overlay| selected_row_key(&ctx.state, overlay));
    let Some(PeerRowKey::Configured(id)) = selected else {
        return Update::none();
    };
    let Some(current_peer) = ctx.state.config.remote.peers.get(&id).cloned() else {
        return Update::none();
    };
    let key = PeerRowKey::Configured(id.clone());
    let armed_peer = ctx
        .state
        .agent_peers_overlay
        .as_ref()
        .and_then(|overlay| overlay.pending_remove.as_ref())
        .filter(|pending| pending.key == key)
        .map(|pending| pending.peer.clone());
    let Some(expected_peer) = armed_peer else {
        if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
            overlay.pending_remove = Some(PendingPeerRemove {
                key,
                peer: current_peer,
            });
        }
        return Update::full();
    };
    if current_peer != expected_peer {
        if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
            overlay.pending_remove = None;
        }
        crate::pane::pty_events::notify_warning(
            ctx,
            "Peer not removed",
            format!("`{id}` changed in config.toml; press remove again to confirm"),
        );
        return Update::full();
    }
    if let Err(error) = crate::config::remove_remote_peer_checked(&id, &expected_peer) {
        crate::pane::pty_events::notify_warning(ctx, "Peer not removed", error);
        if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
            overlay.pending_remove = None;
        }
        return Update::full();
    }
    ctx.state.config.remote.peers.remove(&id);
    let incoming = discover_incoming_peers();
    let next_selected = first_row_key(&ctx.state, &incoming);
    if let Some(overlay) = ctx.state.agent_peers_overlay.as_mut() {
        overlay.pending_remove = None;
        overlay.incoming_peers = incoming;
        overlay.selected = next_selected;
    }
    // `update::hosts::sync` runs automatically after every update cycle to reconcile bridges.
    Update::full()
}

/// Suggest a default `(peer_id, remote)` pair for *Add peer* from the currently attached remote
/// host when it is not already configured as a peer.
fn suggested_new_peer(state: &State) -> (String, String) {
    let Some(target) = state.current().remote_target.as_ref() else {
        return (String::new(), String::new());
    };
    let already_configured = state
        .config
        .remote
        .peers
        .values()
        .any(|peer| parse_remote_target(&peer.remote).is_ok_and(|parsed| parsed == *target));
    if already_configured {
        return (String::new(), String::new());
    }
    let remote = target.to_spec();
    if !valid_peer_remote(&remote) {
        return (String::new(), String::new());
    }
    let candidate_id = target.host();
    let peer_id = if valid_peer_identity(candidate_id)
        && !state.config.remote.peers.contains_key(candidate_id)
        && state.config.remote.identity.as_deref() != Some(candidate_id)
    {
        candidate_id.to_string()
    } else {
        String::new()
    };
    (peer_id, remote)
}

/// Right-aligned header summary showing this machine's local peer identity.
pub(crate) fn header_identity(state: &State) -> String {
    match state.config.remote.identity.as_deref() {
        Some(identity) => format!("this host{SEPARATOR}{identity}"),
        None => "identity not set".to_string(),
    }
}
