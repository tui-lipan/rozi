use super::*;
use crate::msg::HostMsg;
use crate::state::{SessionPickerRow, SessionPickerTab};
use tui_lipan::{SearchEntry, SearchHighlight, SearchMatchMode};

pub(crate) fn session_picker_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(picker) = ctx.state.session_picker.as_ref() else {
        return Text::new("").into();
    };
    match picker.host_form.as_ref() {
        Some(form) => super::remotes::host_form_overlay(ctx, form),
        None => session_picker_palette(ctx, picker),
    }
}

/// A row in the collaborators roster: one other client, plus what may be done to it from here.
#[derive(Clone, Copy, PartialEq)]
struct CollaboratorItem {
    /// Index into the shared roster, which is what the grant/decline/evict ops address.
    roster_index: usize,
    client_id: crate::layout::shared::ClientId,
    position: usize,
    grantable: bool,
    requesting: bool,
    kickable: bool,
}

/// Who else is on the session, and what this client may do about them.
pub(crate) fn collaboration_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(state) = ctx.state.collaboration.as_ref() else {
        return Text::new("").into();
    };
    let Some(shared) = ctx.state.current().shared.as_ref() else {
        return Text::new("").into();
    };
    let can_evict = crate::ops::session::can_evict(&ctx.state);
    let (rows, items) = collaborator_rows(shared, can_evict);
    let entries: Vec<_> = rows.iter().cloned().map(SearchEntry::Item).collect();

    // Rank the roster exactly as the widget does, so "the highlighted client" means the same thing
    // to the footer hints and the Ctrl chords as it does on screen. Without this the selection is an
    // index into the *unfiltered* roster, and a query that hides that row would leave `ctrl+k`
    // pointed at somebody the user can no longer see.
    let visible = rank_search_palette_indices_with_mode(
        &rows,
        &state.query,
        SearchMatchMode::Hybrid,
        |_, _, score| score as f64,
    );
    let selected = state.selected.min(items.len().saturating_sub(1));
    let selected_item = if visible.contains(&selected) {
        items.get(selected).copied()
    } else {
        // The filter moved the highlight off the recorded row; follow it to the top match.
        visible.first().and_then(|index| items.get(*index).copied())
    };
    let armed = state
        .pending_kick
        .filter(|id| selected_item.is_some_and(|item| item.client_id == *id));
    // An empty list means two different things and must not claim the wrong one: the roster really
    // is empty, or the query hid everyone in it.
    let query = state.query.trim();
    let empty_text = if items.is_empty() {
        "No other clients".to_string()
    } else {
        format!("No client matches `{query}`")
    };
    let actions = collaborator_actions(ctx, selected_item, armed.is_some());
    let fallback = ctx.link().key_handler(|key_event| {
        key_event
            .is(KeyCode::Esc)
            .then_some(Msg::CloseCollaboration)
    });

    OverlayPalette::new(
        "Collaborators",
        collaboration_key(),
        Msg::CloseCollaboration,
        64,
    )
    .header_right(self_tag(shared))
    .entries(entries)
    .actions(actions)
    .armed_row(armed.and(selected_item))
    .placeholder("Search other clients…")
    .empty_text(empty_text)
    .initial_query(state.query.clone())
    .selected(Some(selected))
    .fallback_interceptor(fallback)
    .on_query_change(
        ctx.link()
            .callback(|query: Arc<str>| Msg::CollaborationQueryChanged(query.to_string())),
    )
    .on_select(ctx.link().callback(|event: SearchEvent<CollaboratorItem>| {
        Msg::CollaborationSelect(event.item.value.position)
    }))
    .on_activate(ctx.link().callback(
        |event: SearchEvent<CollaboratorItem>| match event.item.value {
            CollaboratorItem {
                roster_index,
                grantable: true,
                ..
            } => Msg::CollaborationGrant(roster_index),
            CollaboratorItem { position, .. } => Msg::CollaborationSelect(position),
        },
    ))
    .render(ctx)
}

fn collaborator_rows(
    shared: &crate::state::SharedSessionState,
    can_evict: bool,
) -> (Vec<SearchItem<CollaboratorItem>>, Vec<CollaboratorItem>) {
    let mut rows = Vec::new();
    let mut items = Vec::new();
    for (roster_index, client) in shared.clients.iter().enumerate() {
        if client.id == shared.client_id {
            continue;
        }
        let item = CollaboratorItem {
            roster_index,
            client_id: client.id,
            position: items.len(),
            grantable: !shared.read_only
                && shared.is_controller()
                && !client.read_only
                && client
                    .role
                    .is_none_or(|role| role >= crate::session::protocol::SessionRole::Controller)
                && !client.parked,
            requesting: client.requesting_control,
            kickable: can_evict || shared.can_remove(client),
        };
        rows.push(
            SearchItem::new(client_tag(&client.label, client.id), item).description(
                picker_description(collaborator_markers(shared, client).join(" · ")),
            ),
        );
        items.push(item);
    }
    (rows, items)
}

fn collaborator_markers(
    shared: &crate::state::SharedSessionState,
    client: &crate::session::protocol::ClientInfo,
) -> Vec<String> {
    let mut markers = Vec::new();
    if Some(client.id) == shared.controller {
        markers.push("ctrl".to_string());
    }
    // A guest's label is its account, so its role is the only thing left to say. The owner's own
    // clients are all owners: for them only a read-only attach is worth a token.
    match client.role.filter(|_| client.user.is_some()) {
        Some(role) => markers.push(role.as_str().to_string()),
        None if client.read_only => markers.push("ro".to_string()),
        None => {}
    }
    // A parked client is connected but not here: it holds no control and is not competing
    // for the session, which is worth flagging rather than listing it like an active viewer.
    if client.parked {
        markers.push("parked".to_string());
    }
    if client.requesting_control && Some(client.id) != shared.controller {
        markers.push("wants ctrl".to_string());
    }
    markers
}

fn collaborator_actions(
    ctx: &Context<AppRoot>,
    selected: Option<CollaboratorItem>,
    armed: bool,
) -> Vec<OverlayAction> {
    let Some(item) = selected else {
        return Vec::new();
    };
    vec![
        OverlayAction::new(
            "enter",
            "grant control",
            Msg::CollaborationGrant(item.roster_index),
            item.grantable,
        )
        .hint_only(),
        OverlayAction::new(
            "ctrl-d",
            "decline",
            Msg::CollaborationDecline(item.roster_index),
            item.grantable && item.requesting,
        ),
        OverlayAction::destructive(
            ctx,
            "kick",
            Msg::CollaborationKick(item.roster_index),
            item.kickable,
            armed,
        ),
    ]
}

/// One client as a compact token: `razuer #2077`.
fn client_tag(label: &str, id: crate::layout::shared::ClientId) -> String {
    format!("{label} #{id}")
}

/// This client's own row of the roster, for the dialog's right header: `razuer #2077 · ctrl`.
fn self_tag(shared: &crate::state::SharedSessionState) -> String {
    let me = shared.me();
    let label = me
        .map(|client| client_tag(&client.label, client.id))
        .unwrap_or_else(|| format!("#{}", shared.client_id));
    let mut markers = Vec::new();
    let guest_role = shared.role.filter(|_| shared.is_guest());
    if shared.is_controller() {
        markers.push("ctrl");
    } else if shared.read_only {
        // A guest viewer's role says it already.
        if guest_role.is_none() {
            markers.push("ro");
        }
    } else {
        markers.push("follow");
    }
    if let Some(role) = guest_role {
        markers.push(role.as_str());
    }
    format!("{label} · {}", markers.join(" · "))
}

/// The choice offered when an attach lands on a session another client is driving.
pub(crate) fn follow_prompt_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(prompt) = ctx.state.follow_prompt.as_ref() else {
        return Text::new("").into();
    };
    let entries = crate::state::FollowChoice::ALL
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            SearchEntry::item(choice.label(prompt.allow_takeover).to_string(), index).description(
                picker_description(choice.description(prompt.allow_takeover)),
            )
        })
        .collect::<Vec<_>>();
    let selected = prompt.selected;
    let last = crate::state::FollowChoice::ALL.len() - 1;
    let fallback = ctx.link().key_handler(move |key_event| {
        if key_event.is(KeyCode::Esc) {
            // Backing out of the prompt is itself a choice: cancel, not a silent follow.
            Some(Msg::FollowPromptChoose(last))
        } else if key_event.is(KeyCode::Char('j')) {
            Some(Msg::FollowPromptSelect((selected + 1).min(last)))
        } else if key_event.is(KeyCode::Char('k')) {
            Some(Msg::FollowPromptSelect(selected.saturating_sub(1)))
        } else {
            None
        }
    });
    let title = format!("`{}` in use by {}", prompt.session, prompt.controller_label);
    OverlayPalette::new(
        title,
        crate::view::follow_prompt_key(),
        Msg::FollowPromptChoose(last),
        64,
    )
    .entries(entries)
    .placeholder("")
    .selected(Some(selected))
    .fallback_interceptor(fallback)
    .on_select(
        ctx.link()
            .callback(|event: SearchEvent<usize>| Msg::FollowPromptSelect(event.item.value)),
    )
    .on_activate(
        ctx.link()
            .callback(|event: SearchEvent<usize>| Msg::FollowPromptChoose(event.item.value)),
    )
    .render(ctx)
}

/// Progress chrome while an automatic reconnect preserves the panes underneath, or the offline
/// prompt after that window ends on a remote host. Neither is dismissible with a bare click: the
/// first is in-flight, the second is the only honest reading of a retained session whose host is
/// gone. `Esc` abandons an in-flight reconnect (and opens Sessions) so the overlay cannot trap
/// the user for the whole retry window. From offline, `Enter` retries; `Esc` opens Sessions.
pub(crate) fn reconnecting_overlay(ctx: &Context<AppRoot>) -> Element {
    let name = ctx
        .state
        .current()
        .session_name
        .as_deref()
        .unwrap_or("session");
    let offline = ctx.state.current().connection == crate::state::ConnectionState::Unreachable;
    let lost = ctx.state.current().remote_session_lost;
    let host_reached = ctx
        .state
        .current()
        .remote_target
        .as_ref()
        .is_some_and(|target| ctx.state.host_is_reached(target));
    let mut modal = styled_modal(ctx, &format!("Session · {name}"), 42).dismiss_on_escape(false);
    if offline && lost {
        modal = crate::view::error_modal_chrome(&ctx.state.theme, modal);
    }
    let actions = if offline {
        vec![
            OverlayAction::new(
                "enter",
                if lost { "recreate" } else { "reconnect" },
                if lost {
                    Msg::RecreateLostRemoteSession
                } else {
                    Msg::RetrySessionReconnect
                },
                true,
            ),
            OverlayAction::new(
                "esc",
                "sessions",
                Msg::RunAction(Action::OpenSessionPicker),
                true,
            ),
        ]
    } else {
        vec![OverlayAction::new(
            "esc",
            "sessions",
            Msg::AbandonSessionReconnect,
            true,
        )]
    };
    let status: Element = if offline {
        let status = &ctx.state.theme.status;
        Text::new(if lost {
            "Session lost"
        } else if host_reached {
            "Disconnected"
        } else {
            "Offline"
        })
        .style(Style::new().fg(if lost { status.error } else { status.warning }))
        .into()
    } else {
        Spinner::new()
            .spinner_style(SpinnerStyle::Dots)
            .label(if lost {
                "Recreating…"
            } else {
                "Reconnecting…"
            })
            .style(Style::new().fg(ctx.state.theme.status.warning))
            .label_style(fg_only(&ctx.state.theme.primary))
            .into()
    };
    let status = status.semantic_live(tui_lipan::automation::SemanticLive::Polite);
    modal
        .child(
            VStack::new()
                .height(Length::Auto)
                .padding((1, 0, 0, 0))
                // A modal with no focus target traps keys before root routing. Bind the same
                // actions the clickable hints use, including Esc, inside the modal's focus ring.
                .child(
                    KeyCapture::new()
                        .on_key(overlay_interceptor(ctx, &actions))
                        .key("session-connection-keys"),
                )
                .child(
                    HStack::new()
                        .height(Length::Auto)
                        .padding((0, 1))
                        .child(status),
                )
                .child(overlay_hints(ctx, &actions)),
        )
        .into()
}

/// The footer hint row only advertises keys that would actually act on the current state, so a
/// hint never lies. Enter is **switch** for a background-connected session, **restore** for a
/// resurrection snapshot, and **connect** when establishing a connection; **disconnect** closes
/// this client's attachment; **kill** destroys a live session and **forget** drops a snapshot or a
/// last-seen cache entry; **restart** recreates a live session.
///
/// Row actions for a restorable snapshot lead the bar (`restore`, `forget`) because those are the
/// verbs that apply to the highlighted recipe. A last-seen remote row leads with `connect` and
/// `forget` the same way: it is local cached knowledge, not a live server. Global picker actions
/// follow. Restart is omitted when there is no live server to recreate.
///
/// With an unmatched query, keep recovery actions visible and reuse the typed name. Enter
/// starts a temporary shell only when the query is empty; Ctrl+T remains explicit during search.
fn session_picker_actions(ctx: &Context<AppRoot>) -> Vec<OverlayAction> {
    let Some(picker) = ctx.state.session_picker.as_ref() else {
        return Vec::new();
    };
    let selected = selected_session(&ctx.state, picker)
        .filter(|entry| !ctx.state.remote.session_is_killing(entry));
    let restorable = selected.is_some_and(crate::ops::session::session_row_is_restorable);
    let last_seen = selected.is_some_and(crate::ops::session::session_row_is_last_seen);
    let mut actions = Vec::new();
    if picker.tab == SessionPickerTab::Hosts || picker.host.is_some() {
        push_host_actions(ctx, picker, &mut actions);
        return actions;
    }
    push_session_activation(ctx, picker, selected, restorable, last_seen, &mut actions);
    push_session_creation_actions(ctx, picker, &mut actions);
    push_session_management_actions(ctx, picker, selected, restorable, last_seen, &mut actions);
    actions
}

fn session_forget_action(ctx: &Context<AppRoot>, picker: &SessionPickerState) -> OverlayAction {
    OverlayAction::destructive(
        ctx,
        "forget",
        Msg::SessionPickerKillSelected,
        true,
        picker.pending_kill == Some(picker.selected),
    )
}

fn push_session_activation(
    ctx: &Context<AppRoot>,
    picker: &SessionPickerState,
    selected: Option<&crate::session::discovery::DiscoveredSession>,
    restorable: bool,
    last_seen: bool,
    actions: &mut Vec<OverlayAction>,
) {
    if picker.input.text().trim().is_empty() && picker_list_is_empty(&ctx.state, picker) {
        // A host still connecting offers neither: its tab fills in once it answers.
        if crate::ops::session::session_picker_can_create(&ctx.state) {
            actions.push(OverlayAction::new(
                "enter",
                session_creation_label(ctx, picker, "ephemeral shell"),
                Msg::SessionPickerEphemeral,
                true,
            ));
        } else if let Some(target) = crate::ops::session::session_picker_unreached_host(&ctx.state)
        {
            actions.push(OverlayAction::new(
                "enter",
                "connect",
                Msg::Host(HostMsg::Open(target)),
                true,
            ));
        }
    }
    let Some(entry) = selected else {
        return;
    };
    // The host is saying which of its remembered sessions still run.
    if last_seen
        && entry
            .remote_target
            .as_ref()
            .is_some_and(|target| ctx.state.remote.is_connecting(target))
    {
        return;
    }
    if restorable {
        // A snapshot this build cannot read offers no restore; Enter explains why.
        let readable = !matches!(
            entry.status,
            crate::session::discovery::DiscoveredSessionStatus::Unreadable
        );
        actions.push(
            OverlayAction::new(
                "enter",
                if readable { "restore" } else { "explain" },
                Msg::SessionPickerActivate(picker.selected),
                true,
            )
            .hint_only(),
        );
        actions.push(OverlayAction::new(
            "ctrl-enter",
            "new window",
            Msg::SessionPickerActivateInNewWindow(picker.selected),
            readable && ctx.host().supports_windows(),
        ));
        actions.push(session_forget_action(ctx, picker));
    } else if crate::ops::session::session_row_is_current_offline(&ctx.state, entry) {
        actions.push(
            OverlayAction::new(
                "enter",
                if ctx.state.current().remote_session_lost {
                    "open"
                } else {
                    "reconnect"
                },
                Msg::SessionPickerActivate(picker.selected),
                true,
            )
            .hint_only(),
        );
    } else if !crate::ops::session::session_row_is_current(&ctx.state, entry) {
        let label =
            vocabulary::session_presence_for(&ctx.state, &entry.name, entry.remote_target.as_ref())
                .discovered(&entry.status)
                .verb()
                .unwrap_or("attach");
        actions.push(
            OverlayAction::new(
                "enter",
                label,
                Msg::SessionPickerActivate(picker.selected),
                true,
            )
            .hint_only(),
        );
        actions.push(OverlayAction::new(
            "ctrl-enter",
            "new window",
            Msg::SessionPickerActivateInNewWindow(picker.selected),
            ctx.host().supports_windows(),
        ));
        if last_seen {
            actions.push(session_forget_action(ctx, picker));
        }
    }
}

/// Actions on a highlighted host, or on the list of hosts with nothing highlighted. A host found by
/// a search keeps the search's own actions beside its own: the name typed may be a new session's.
fn push_host_actions(
    ctx: &Context<AppRoot>,
    picker: &SessionPickerState,
    actions: &mut Vec<OverlayAction>,
) {
    let listing = picker.tab == SessionPickerTab::Hosts;
    let host = ctx.state.session_picker_host();
    let connected =
        host.is_some_and(|host| crate::ops::session::remotes::host_is_connected(&ctx.state, host));
    if let Some(host) = host {
        actions.push(
            OverlayAction::new(
                "enter",
                if connected || ctx.state.remote.is_connecting(host) {
                    "open"
                } else {
                    "connect"
                },
                Msg::Host(HostMsg::Open(host.clone())),
                true,
            )
            .hint_only(),
        );
    }
    if listing {
        actions.push(OverlayAction::new(
            "ctrl-n",
            "add host",
            Msg::Host(HostMsg::Add),
            true,
        ));
    } else {
        push_session_creation_actions(ctx, picker, actions);
    }
    if listing {
        actions.push(OverlayAction::new(
            "ctrl-r",
            "reconnect",
            Msg::Host(HostMsg::Reconnect),
            connected,
        ));
    }
    push_host_management_actions(ctx, picker, actions);
}

/// Editing, forgetting, and disconnecting the host the picker is on.
fn push_host_management_actions(
    ctx: &Context<AppRoot>,
    picker: &SessionPickerState,
    actions: &mut Vec<OverlayAction>,
) {
    if let Some(host) = ctx.state.session_picker_host() {
        actions.push(OverlayAction::new(
            "ctrl-e",
            "edit",
            Msg::Host(HostMsg::Edit),
            crate::ops::session::remotes::host_can_edit(&ctx.state, host),
        ));
        actions.push(OverlayAction::destructive(
            ctx,
            "forget",
            Msg::Host(HostMsg::Forget),
            crate::ops::session::remotes::host_can_forget(&ctx.state, host),
            picker.pending_forget.as_ref() == Some(host),
        ));
    }
    if let Some(target) = crate::ops::session::session_picker_disconnect_target(&ctx.state)
        .filter(|target| crate::ops::session::host_can_disconnect(&ctx.state, target))
    {
        actions.push(OverlayAction::new(
            "ctrl-x",
            if ctx.state.remote.is_connecting(target) {
                "stop connecting"
            } else {
                "disconnect host"
            },
            Msg::Host(HostMsg::Disconnect),
            true,
        ));
    }
}

fn session_creation_label(
    ctx: &Context<AppRoot>,
    picker: &SessionPickerState,
    action: &str,
) -> String {
    if picker.tab != crate::state::SessionPickerTab::All
        && !picker_has_unmatched_query(&ctx.state, picker)
    {
        return action.to_string();
    }
    let host = crate::ops::session::session_picker_creation_target(&ctx.state).map_or_else(
        || "Local".to_string(),
        |target| ctx.state.remote_target_label(&target),
    );
    format!("{action} on {host}")
}

fn push_session_creation_actions(
    ctx: &Context<AppRoot>,
    picker: &SessionPickerState,
    actions: &mut Vec<OverlayAction>,
) {
    // A host that has not answered creates nothing until it does.
    let reached = crate::ops::session::session_picker_can_create(&ctx.state);
    actions.push(OverlayAction::new(
        "ctrl-n",
        session_creation_label(ctx, picker, "new"),
        Msg::SessionPickerCreateFromQuery,
        reached,
    ));
    let show_ephemeral = reached
        && (picker_has_unmatched_query(&ctx.state, picker)
            || (!picker_list_is_empty(&ctx.state, picker)
                && crate::ops::session::held_ephemeral_session_in(
                    &ctx.state,
                    crate::ops::session::session_picker_creation_target(&ctx.state).as_ref(),
                )
                .is_none()));
    actions.push(OverlayAction::new(
        "ctrl-t",
        session_creation_label(ctx, picker, "ephemeral shell"),
        Msg::SessionPickerEphemeral,
        show_ephemeral,
    ));
    if ctx.state.current().session_attached && ctx.state.is_ephemeral_session() {
        actions.push(OverlayAction::new(
            "ctrl-s",
            "name current",
            Msg::SessionPickerNameCurrent,
            true,
        ));
    }
    actions.push(OverlayAction::new(
        "ctrl-r",
        "hosts",
        Msg::Host(HostMsg::Browse),
        true,
    ));
}

fn push_session_management_actions(
    ctx: &Context<AppRoot>,
    picker: &SessionPickerState,
    selected: Option<&crate::session::discovery::DiscoveredSession>,
    restorable: bool,
    last_seen: bool,
    actions: &mut Vec<OverlayAction>,
) {
    if let Some(entry) = selected
        && !restorable
        && !last_seen
    {
        if crate::ops::session::session_row_can_disconnect(&ctx.state, entry) {
            actions.push(OverlayAction::new(
                "ctrl-w",
                "disconnect",
                Msg::SessionPickerDisconnectAttachment,
                true,
            ));
        }
        actions.push(
            OverlayAction::new(
                "ctrl-e",
                "restart",
                Msg::SessionPickerRestartSelected,
                crate::ops::session::session_row_can_restart(entry),
            )
            .confirm_if(
                picker.pending_restart == Some(picker.selected),
                "again to restart",
                ctx.state.theme.status.warning,
                false,
            ),
        );
        actions.push(OverlayAction::destructive(
            ctx,
            "kill",
            Msg::SessionPickerKillSelected,
            crate::ops::session::session_row_can_kill(entry),
            picker.pending_kill == Some(picker.selected),
        ));
    }
    push_host_management_actions(ctx, picker, actions);
}

use crate::view::vocabulary::{self, SessionPresence};

/// The currently highlighted session, if it is still on screen after filtering.
fn selected_session<'a>(
    state: &crate::state::State,
    picker: &'a SessionPickerState,
) -> Option<&'a crate::session::discovery::DiscoveredSession> {
    let query_lower = picker.input.text().trim().to_ascii_lowercase();
    picker
        .selected_entry()
        .map(|(_, entry)| entry)
        .filter(|entry| state.matches_session_query(entry, &query_lower))
}

/// Whether the active tab is showing no session at all — nothing discovered, or nothing left by the
/// query. With an empty query, Enter can start a temporary shell.
fn picker_list_is_empty(state: &crate::state::State, picker: &SessionPickerState) -> bool {
    let query = picker.input.text().trim().to_ascii_lowercase();
    !picker
        .entries
        .iter()
        .any(|entry| picker.in_tab(entry) && state.matches_session_query(entry, &query))
}

fn picker_has_unmatched_query(state: &crate::state::State, picker: &SessionPickerState) -> bool {
    !picker.input.text().trim().is_empty() && picker_list_is_empty(state, picker)
}

/// The armed row still carries the second-press cue. Give the consequence
/// its own wrapping line so long session names cannot crowd it out.
fn linked_session_warning(ctx: &Context<AppRoot>, picker: &SessionPickerState) -> Option<Element> {
    let restart = picker.pending_restart == Some(picker.selected);
    if !restart && picker.pending_kill != Some(picker.selected) {
        return None;
    }
    let entry = selected_session(&ctx.state, picker)?;
    // A snapshot or a last-seen row only offers Forget.
    if !crate::ops::session::can_restart_discovered_session(&ctx.state, entry) {
        return None;
    }
    let warning =
        ctx.state
            .linked_kill_warning(&entry.name, entry.remote_target.as_ref(), restart)?;
    Some(
        HStack::new()
            .height(Length::Auto)
            .padding((1, 1, 0, 1))
            .child(
                Text::new(warning)
                    .overflow(Overflow::Wrap)
                    .width(Length::Flex(1))
                    .style(Style::new().fg(ctx.state.theme.status.warning)),
            )
            .into(),
    )
}

fn session_picker_palette(ctx: &Context<AppRoot>, picker: &SessionPickerState) -> Element {
    let theme = &ctx.state.theme;
    let query = picker.input.text().trim().to_ascii_lowercase();
    let links = vocabulary::SessionLinkRows::new(&ctx.state);
    let statuses: Vec<SessionPresence> = picker
        .entries
        .iter()
        .map(|entry| vocabulary::session_row_presence(&ctx.state, entry))
        .collect();
    let killing_entries: Vec<_> = picker
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| ctx.state.remote.session_is_killing(entry).then_some(index))
        .collect();
    let ephemeral_entries = picker
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| entry.ephemeral.then_some(index))
        .collect::<Vec<_>>();
    let rows = ctx.state.session_picker_rows(picker);
    // The palette's highlight is a position among the rows it draws, which on a tab is not the
    // row's index into every host's entries.
    let selected_position = rows.iter().position(|row| match &picker.host {
        Some(host) => row.host() == Some(host),
        None => *row == SessionPickerRow::Session(picker.selected),
    });
    let mut entries = Vec::new();
    for row in &rows {
        let SessionPickerRow::Session(index) = row else {
            entries.push(SearchEntry::Item(host_item(ctx, picker, row)));
            continue;
        };
        let (index, entry) = (*index, &picker.entries[*index]);
        // Ephemeral sessions carry an ugly generated `eph-<id>` name shown as "ephemeral" (they
        // stay reattachable - activation is by row index, not this label).
        let name = if entry.ephemeral {
            vocabulary::EPHEMERAL
        } else {
            entry.name.as_str()
        };
        let label = if picker.tab == crate::state::SessionPickerTab::All {
            entry.remote_target.as_ref().map_or_else(
                || name.to_string(),
                |target| format!("{name}@{}", ctx.state.remote_target_label(target)),
            )
        } else {
            name.to_string()
        };
        // Host pages use bare names; All identifies remote destinations in the visible label.
        // The raw name and `name@host` remain searchable on every page.
        let mut aliases = Vec::new();
        if let Some(target) = &entry.remote_target {
            aliases.push(target.to_spec());
            aliases.push(format!("{}@{}", entry.name, target.to_spec()));
        }
        if entry.ephemeral {
            aliases.push(entry.name.clone());
        }
        if let Some(host) = entry.host.as_deref() {
            aliases.push(format!("{}@{host}", entry.name));
        }
        let agents = vocabulary::host_agent_label(&ctx.state, entry);
        entries.push(SearchEntry::Item(
            SearchItem::new(label, SessionPickerRow::Session(index))
                .aliases(aliases)
                .priority(SESSION_PRIORITY)
                .description(picker_description(session_description(
                    entry,
                    statuses[index],
                    agents.as_deref(),
                    links.get(entry),
                ))),
        ));
    }
    // Say what is (not) there, nothing more: the footer already advertises `new ctrl+n`, and
    // repeating it in the body says the same thing twice in a longer sentence.
    let failure = crate::ops::session::session_picker_unreached_host(&ctx.state)
        .and_then(|target| ctx.state.remote.hosts.get(&target))
        .and_then(|host| host.probe.error())
        .map(crate::session::discovery::probe_failure_reason);
    let connecting = picker.tab.remote_target().and_then(|target| {
        let status = vocabulary::host_connection_status(&ctx.state, target, false);
        matches!(
            status,
            crate::state::HostStatus::Connecting | crate::state::HostStatus::Installing
        )
        .then(|| vocabulary::host_progress_label(&ctx.state, target, status))
    });
    let empty_text = if let Some(refusal) = ctx.state.session_picker_refusal(picker) {
        refusal
    } else if !query.is_empty() {
        format!("Nothing matches `{}`", picker.input.text().trim())
    } else if let Some(progress) = connecting {
        progress.to_string()
    } else if let Some(reason) = failure {
        reason.to_string()
    } else if picker.tab == SessionPickerTab::Hosts {
        "No known hosts".to_string()
    } else {
        "No sessions".to_string()
    };

    let pending_kill = picker.pending_kill;
    let pending_restart = picker.pending_restart;
    let ephemeral_style = fg_only(&theme.primary).italic();
    let description_style = fg_only(&theme.muted);
    let status_styles = vocabulary::SessionStatusStyles::from_theme(theme);
    let fallback = ctx.link().key_handler(|key| {
        if key.is(KeyCode::Esc) {
            Some(Msg::CloseSessionPicker)
        } else if ctrl_letter(&key, 't') {
            // This remains intentionally usable when its redundant footer pill is hidden.
            Some(Msg::SessionPickerEphemeral)
        } else {
            None
        }
    });
    let render_item = (!ephemeral_entries.is_empty() || !killing_entries.is_empty()).then(|| {
        Arc::new(
            move |item: &SearchItem<SessionPickerRow>, _hl: &SearchHighlight| {
                let SessionPickerRow::Session(index) = &item.value else {
                    return None;
                };
                if killing_entries.contains(index) {
                    return Some(
                        ListItem::from_spans([Span::new(item.label.to_string())])
                            .description(vocabulary::KILLING)
                            .description_style(description_style)
                            .description_spinner(vocabulary::picker_circle_spinner(
                                description_style,
                            )),
                    );
                }
                ephemeral_entries.contains(index).then(|| {
                    render_ephemeral_session_item(item, &ephemeral_style, &description_style)
                        .primary_truncate_description_first(false)
                        .primary_min_label_width(Length::Percent(SESSION_LABEL_SHARE))
                })
            },
        ) as OverlayItemRenderer<SessionPickerRow>
    });

    let tabs = crate::ops::session::session_picker_tabs(&ctx.state);
    let mut overlay = OverlayPalette::new(
        "Sessions",
        session_picker_key(),
        Msg::CloseSessionPicker,
        64,
    )
    .entries(entries)
    .description_wins(Length::Percent(SESSION_LABEL_SHARE))
    .actions(session_picker_actions(ctx))
    .detail(linked_session_warning(ctx, picker))
    .armed_row(
        pending_kill
            .or(pending_restart)
            .map(SessionPickerRow::Session)
            .or_else(|| picker.pending_forget.clone().map(SessionPickerRow::Host)),
    )
    .placeholder(if picker.tab == SessionPickerTab::Hosts {
        "Search hosts, or type user@host…"
    } else {
        "Search sessions and hosts…"
    })
    .initial_query(picker.input.text().to_string())
    .selected(selected_position)
    .empty_text(empty_text)
    .fallback_interceptor(fallback)
    .on_query_change(
        ctx.link()
            .callback(|query: Arc<str>| Msg::SessionPickerQueryChanged(query.to_string())),
    )
    .on_select(ctx.link().callback(
        |event: SearchEvent<SessionPickerRow>| match &event.item.value {
            SessionPickerRow::Session(index) => Msg::SessionPickerSelect(*index),
            row => host_message(row, HostMsg::Select),
        },
    ))
    .on_activate(ctx.link().callback(
        |event: SearchEvent<SessionPickerRow>| match &event.item.value {
            SessionPickerRow::Session(index) => Msg::SessionPickerActivate(*index),
            row => host_message(row, HostMsg::Open),
        },
    ))
    .on_context_menu(
        ctx,
        ctx.link().callback(
            |(event, mouse): (SearchEvent<SessionPickerRow>, MouseEvent)| {
                match &event.item.value {
                    SessionPickerRow::Session(index) => {
                        Msg::ContextMenu(crate::ops::context_menu::ContextMenuMsg::SessionRow {
                            index: *index,
                            anchor: (mouse.x, mouse.y),
                        })
                    }
                    // Hosts have no menu. Their actions are the footer's, on the highlighted row.
                    row => host_message(row, HostMsg::Select),
                }
            },
        ),
    )
    .item_gutter(Arc::new({
        let host_styles = vocabulary::HostStatusStyles::from_theme(theme);
        let hosts: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                SessionPickerRow::Host(target) => Some((
                    target.clone(),
                    vocabulary::host_connection_status(&ctx.state, target, false),
                )),
                _ => None,
            })
            .collect();
        move |item: &SearchItem<SessionPickerRow>, _hl| match &item.value {
            SessionPickerRow::Session(index) => Some(statuses.get(*index)?.gutter(status_styles)),
            row => {
                let status = hosts
                    .iter()
                    .find(|(target, _)| row.host() == Some(target))
                    .map_or(crate::state::HostStatus::Disconnected, |(_, status)| {
                        *status
                    });
                Some(vocabulary::host_status_gutter(status, host_styles))
            }
        }
    }));
    if let Some(render_item) = render_item {
        overlay = overlay.render_item(render_item);
    }
    if tabs.len() > 1 {
        let active = tabs.iter().position(|tab| *tab == picker.tab).unwrap_or(0);
        let labels = tabs.iter().map(|tab| tab.label(&ctx.state)).collect();
        let mut overlay_tabs = OverlayTabs::new(labels, active, Msg::SessionPickerTab);
        // All is the union of the host tabs (remembered rows of a host without a tab never reach
        // the picker), so Local + All alone is redundant and the strip hides.
        overlay_tabs = if tabs.contains(&SessionPickerTab::Hosts) {
            overlay_tabs.with_last_pinned()
        } else {
            overlay_tabs.with_all()
        };
        overlay = overlay.tabs(overlay_tabs);
    }
    if let Some(target) = picker.tab.remote_target() {
        overlay = overlay.header_right(remote_tab_status(ctx, target));
    }
    overlay.render(ctx)
}

/// A remote tab's status, in the frame's right header: what this client's link to the host is
/// doing.
///
/// It is the *host's* news rather than any row's, and it has to be said at all because this picker
/// never probes: it replays remembered rows for every host it holds no attachment on (see
/// [`crate::ops::session::discovery::push_cached_known_remote_rows`]). Without it a tab of those
/// looks exactly like a tab of live ones. Same vocabulary the sidebar badges its hosts with.
///
/// The rows are passed as *no* evidence of reachability, deliberately: a memory of a session is not
/// proof that anything answers there now, and must not talk the status into "reached".
fn remote_tab_status(
    ctx: &Context<AppRoot>,
    target: &crate::session::remote::RemoteTarget,
) -> String {
    let status = vocabulary::host_connection_status(&ctx.state, target, false);
    vocabulary::host_progress_label(&ctx.state, target, status).to_string()
}

/// A search ranks sessions among themselves and hosts among themselves, but never a host over a
/// session: `Enter` on a name both share has to go to the session.
const SESSION_PRIORITY: i32 = 4;

fn host_item(
    ctx: &Context<AppRoot>,
    picker: &SessionPickerState,
    row: &SessionPickerRow,
) -> SearchItem<SessionPickerRow> {
    let typed = picker.input.text().trim().to_string();
    let (label, description, priority) = match row {
        SessionPickerRow::Host(target) => {
            let entry = ctx.state.remote.hosts.get(target);
            (
                super::remotes::remote_host_label(
                    ctx,
                    entry.map_or(target.host(), |entry| &entry.alias),
                    target,
                ),
                entry.map(|entry| super::remotes::remote_host_description(ctx, entry)),
                2,
            )
        }
        SessionPickerRow::SshConfig(target) => (
            target.display_label(),
            Some(picker_description("SSH config")),
            1,
        ),
        SessionPickerRow::Typed(target) => {
            (format!("Connect to `{}`", target.display_label()), None, 0)
        }
        SessionPickerRow::Session(_) => unreachable!("sessions are drawn as sessions"),
    };
    // The query decided which rows these are, including ones it only names in ssh's own syntax, so
    // the palette must not filter them again.
    let mut aliases = vec![typed];
    aliases.extend(
        row.host()
            .map(crate::session::remote::RemoteTarget::to_spec),
    );
    let priority = if ctx.state.is_spelled_out(picker, row) {
        SESSION_PRIORITY - 1
    } else {
        priority
    };
    let item = SearchItem::new(label, row.clone())
        .aliases(aliases)
        .priority(priority);
    match description {
        Some(description) => item.description(description),
        None => item,
    }
}

fn host_message(
    row: &SessionPickerRow,
    message: fn(crate::session::remote::RemoteTarget) -> HostMsg,
) -> Msg {
    match row.host() {
        Some(target) => Msg::Host(message(target.clone())),
        None => Msg::Host(HostMsg::Browse),
    }
}

/// How much of a session row its name keeps when the description wins the row.
const SESSION_LABEL_SHARE: u16 = 40;

/// What a session row says about the session. The gutter already marks a live or held session, so
/// only a session with nothing running to connect to leads with its status word; the facts follow.
fn session_description(
    entry: &crate::session::discovery::DiscoveredSession,
    presence: SessionPresence,
    agents: Option<&str>,
    links: vocabulary::SessionLinks,
) -> String {
    let status = match presence {
        SessionPresence::Lost
        | SessionPresence::Restorable
        | SessionPresence::Unreadable
        | SessionPresence::LastSeen
        | SessionPresence::Busy
        | SessionPresence::Unavailable => presence.label(),
        _ => "",
    };
    let others = vocabulary::other_clients(entry, presence);
    vocabulary::fields([
        status,
        vocabulary::session_facts(entry, agents, others, links).as_str(),
    ])
}
