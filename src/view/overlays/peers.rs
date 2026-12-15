use super::*;
use tui_lipan::{ListItemGutter, SearchEntry};

use crate::ops::peers::{
    PeerMsg, PeerRowStatus, configured_peer_items, header_identity, incoming_peer_items,
    row_status, selected_row_key,
};
use crate::state::{
    AgentPeersOverlayState, PeerFormField, PeerFormState, PeerIdentityPromptState, PeerRowKey,
};
use crate::view::vocabulary::{
    CLIENT_PROCESS_MARKER, MARKER_FAILED, MARKER_LIVE, picker_circle_spinner_gutter,
    picker_marker_gutter,
};

const PEER_FORM_LABEL_WIDTH: u16 = 10;

fn peer_gutter(ctx: &Context<AppRoot>, status: PeerRowStatus) -> ListItemGutter {
    let theme = &ctx.state.theme;
    match status {
        PeerRowStatus::Bridged | PeerRowStatus::Incoming => {
            picker_marker_gutter(MARKER_LIVE, Style::new().fg(theme.status.success))
        }
        PeerRowStatus::Connecting => {
            picker_circle_spinner_gutter(Style::new().fg(theme.status.warning))
        }
        PeerRowStatus::DirectSsh => {
            picker_marker_gutter(CLIENT_PROCESS_MARKER, Style::new().fg(theme.status.info))
        }
        PeerRowStatus::Unsupported | PeerRowStatus::Offline => {
            picker_marker_gutter(MARKER_FAILED, Style::new().fg(theme.status.error))
        }
    }
}

fn peers_list_overlay(ctx: &Context<AppRoot>, overlay: &AgentPeersOverlayState) -> Element {
    let configured: Vec<SearchEntry<PeerRowKey>> = configured_peer_items(&ctx.state, overlay)
        .into_iter()
        .map(SearchEntry::Item)
        .collect();
    let incoming: Vec<SearchEntry<PeerRowKey>> = incoming_peer_items(&ctx.state, overlay)
        .into_iter()
        .map(SearchEntry::Item)
        .collect();
    let entries: Vec<SearchEntry<PeerRowKey>> = match (configured.is_empty(), incoming.is_empty()) {
        (false, false) => search_entries_with_groups(vec![
            ("Trusted peers".to_string(), configured),
            ("Incoming bridges".to_string(), incoming),
        ]),
        (false, true) => configured,
        (true, false) => {
            search_entries_with_groups(vec![("Incoming bridges".to_string(), incoming)])
        }
        (true, true) => Vec::new(),
    };

    let selected_key = selected_row_key(&ctx.state, overlay);
    let selected_index = selected_key.as_ref().and_then(|selected| {
        entries
            .iter()
            .filter_map(|entry| match entry {
                SearchEntry::Item(item) => Some(item),
                _ => None,
            })
            .position(|item| &item.value == selected)
    });
    let selected_configured = selected_key
        .as_ref()
        .and_then(|key| key.configured_id())
        .and_then(|id| ctx.state.config.remote.peers.get(id));

    let toggle_label = match selected_configured {
        Some(peer) if peer.bridge => "disable bridge",
        Some(_) => "enable bridge",
        None => "toggle bridge",
    };
    let is_configured = selected_configured.is_some();
    let armed_row = overlay
        .pending_remove
        .as_ref()
        .filter(|armed| selected_key.as_ref() == Some(&armed.key))
        .map(|armed| armed.key.clone());
    let armed = armed_row.is_some();

    let query = overlay.query.text().trim();
    let empty_text = if query.is_empty() {
        "No agent peers configured".to_string()
    } else {
        format!("No peers match `{query}`")
    };
    let fallback = ctx.link().key_handler(|key| {
        key.is(KeyCode::Esc)
            .then_some(Msg::Peers(PeerMsg::CloseOverlay))
    });
    let actions = vec![
        OverlayAction::new(
            "enter",
            toggle_label,
            selected_key
                .clone()
                .map(|key| Msg::Peers(PeerMsg::Activate(key)))
                .unwrap_or(Msg::Peers(PeerMsg::CloseOverlay)),
            is_configured,
        )
        .hint_only(),
        OverlayAction::new("ctrl-n", "add peer", Msg::Peers(PeerMsg::OpenAddForm), true),
        OverlayAction::new(
            "ctrl-e",
            "edit",
            Msg::Peers(PeerMsg::OpenEditForm),
            is_configured,
        ),
        OverlayAction::new(
            "ctrl-d",
            "identity",
            Msg::Peers(PeerMsg::OpenIdentityPrompt),
            true,
        ),
        OverlayAction::destructive(
            ctx,
            "remove",
            Msg::Peers(PeerMsg::RemoveSelected),
            is_configured,
            armed,
        ),
    ];

    let statuses: Vec<(PeerRowKey, PeerRowStatus)> = entries
        .iter()
        .filter_map(|entry| match entry {
            SearchEntry::Item(item) => row_status(&ctx.state, overlay, &item.value)
                .map(|status| (item.value.clone(), status)),
            _ => None,
        })
        .collect();
    let bridged_gutter = peer_gutter(ctx, PeerRowStatus::Bridged);
    let connecting_gutter = peer_gutter(ctx, PeerRowStatus::Connecting);
    let direct_gutter = peer_gutter(ctx, PeerRowStatus::DirectSsh);
    let failed_gutter = peer_gutter(ctx, PeerRowStatus::Unsupported);

    OverlayPalette::new(
        "Agent peers",
        crate::view::agent_peers_key(),
        Msg::Peers(PeerMsg::CloseOverlay),
        72,
    )
    .header_right(header_identity(&ctx.state))
    .entries(entries)
    .description_wins(Length::Percent(46))
    .actions(actions)
    .armed_row(armed_row)
    .placeholder("Filter peers…")
    .initial_query(overlay.query.text().to_string())
    .selected(selected_index)
    .empty_text(empty_text)
    .fallback_interceptor(fallback)
    .item_gutter(Arc::new(move |item: &SearchItem<PeerRowKey>, _hl| {
        let status = statuses
            .iter()
            .find(|(key, _)| key == &item.value)
            .map(|(_, status)| *status)?;
        Some(match status {
            PeerRowStatus::Bridged | PeerRowStatus::Incoming => bridged_gutter.clone(),
            PeerRowStatus::Connecting => connecting_gutter.clone(),
            PeerRowStatus::DirectSsh => direct_gutter.clone(),
            PeerRowStatus::Unsupported | PeerRowStatus::Offline => failed_gutter.clone(),
        })
    }))
    .on_query_change(
        ctx.link()
            .callback(|query: Arc<str>| Msg::Peers(PeerMsg::QueryChanged(query.to_string()))),
    )
    .on_select(ctx.link().callback(|event: SearchEvent<PeerRowKey>| {
        Msg::Peers(PeerMsg::Select(event.item.value.clone()))
    }))
    .on_activate(ctx.link().callback(|event: SearchEvent<PeerRowKey>| {
        Msg::Peers(PeerMsg::Activate(event.item.value.clone()))
    }))
    .render(ctx)
}

fn peer_form_row(ctx: &Context<AppRoot>, form: &PeerFormState, field: PeerFormField) -> Element {
    let theme = &ctx.state.theme;
    let focused = form.focus == field;
    let label_style = if focused {
        fg_only(&theme.primary).bold()
    } else {
        fg_only(&theme.muted)
    };
    let control: Element = if let Some(input_state) = form.input(field) {
        if focused {
            Input::bound(input_state)
                .placeholder(field.placeholder())
                .style(theme.primary.patch(Style::new().bg(theme.surface.element)))
                .focus_style(
                    Style::new()
                        .fg(theme.border_active)
                        .bg(theme.surface.element),
                )
                .selection_style(theme.text_selection)
                .width(Length::Flex(1))
                .border(false)
                .padding((0, 0))
                .on_change(ctx.link().callback(move |event: InputEvent| {
                    Msg::Peers(PeerMsg::FormChanged(field, event))
                }))
                .on_key(ctx.link().key_handler(|key| {
                    if key.is(KeyCode::Esc) {
                        Some(Msg::Peers(PeerMsg::CloseForm))
                    } else if key.code == KeyCode::Enter && !key.mods.ctrl && !key.mods.alt {
                        Some(Msg::Peers(PeerMsg::SubmitForm))
                    } else {
                        None
                    }
                }))
                .key(crate::view::peer_form_input_key())
        } else {
            let text = input_state.text();
            let (text, style) = if text.is_empty() {
                (field.placeholder(), fg_only(&theme.muted).italic())
            } else {
                (text, fg_only(&theme.primary))
            };
            Text::new(text)
                .overflow(Overflow::Clip)
                .width(Length::Flex(1))
                .style(style)
                .into()
        }
    } else {
        let value_text = if form.bridge { "Enabled" } else { "Disabled" };
        let value_style = if form.bridge {
            Style::new().fg(theme.status.success)
        } else {
            fg_only(&theme.muted)
        };
        let value_style = if focused {
            value_style.bold()
        } else {
            value_style
        };
        let toggle = Button::new(value_text)
            .variant(ButtonVariant::Filled)
            .style(value_style.bg(theme.surface.panel))
            .focus_style(value_style.bold().bg(theme.surface.element))
            .padding(0)
            .focusable(focused)
            .on_click(
                ctx.link()
                    .callback(|_| Msg::Peers(PeerMsg::FormToggleBridge)),
            )
            .on_key(ctx.link().key_handler(|key| {
                if key.is(KeyCode::Esc) {
                    Some(Msg::Peers(PeerMsg::CloseForm))
                } else if key.code == KeyCode::Enter && !key.mods.ctrl && !key.mods.alt {
                    Some(Msg::Peers(PeerMsg::SubmitForm))
                } else if !key.mods.ctrl
                    && !key.mods.alt
                    && matches!(
                        key.code,
                        KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
                    )
                {
                    Some(Msg::Peers(PeerMsg::FormToggleBridge))
                } else {
                    None
                }
            }));
        let toggle_el: Element = if focused {
            toggle.key(crate::view::peer_form_bridge_key())
        } else {
            toggle.into()
        };
        let mut row = HStack::new()
            .height(Length::Auto)
            .width(Length::Flex(1))
            .child(toggle_el);
        if focused {
            row = row.child(
                Text::new("  reverse bridge over SSH")
                    .overflow(Overflow::Clip)
                    .style(fg_only(&theme.muted)),
            );
        }
        row.into()
    };

    HStack::new()
        .height(Length::Auto)
        .padding((0, 1, 0, 0))
        .child(
            Text::new(if focused { "› " } else { "  " })
                .overflow(Overflow::Clip)
                .width(Length::Px(2))
                .style(fg_only(&theme.accent)),
        )
        .child(
            Text::new(field.label())
                .overflow(Overflow::Clip)
                .width(Length::Px(PEER_FORM_LABEL_WIDTH))
                .style(label_style),
        )
        .child(control)
        .into()
}

fn peer_form_overlay(ctx: &Context<AppRoot>, form: &PeerFormState) -> Element {
    let theme = &ctx.state.theme;
    let mut body = VStack::new().height(Length::Auto).padding((1, 0, 0, 0));
    for field in PeerFormField::ORDER {
        body = body.child(peer_form_row(ctx, form, field));
    }
    if let Some(error) = form.error.as_deref() {
        body = body.child(
            HStack::new()
                .height(Length::Auto)
                .padding((1, 1, 0, 1))
                .child(
                    Text::new(error)
                        .overflow(Overflow::Wrap)
                        .width(Length::Flex(1))
                        .style(Style::new().fg(theme.status.warning).italic()),
                ),
        );
    }
    let mut hints = hint_row().child(hint_button(
        ctx,
        "save",
        "enter",
        Msg::Peers(PeerMsg::SubmitForm),
    ));
    if form.focus == PeerFormField::Bridge {
        hints = hints.child(hint_button(
            ctx,
            "toggle",
            "space",
            Msg::Peers(PeerMsg::FormToggleBridge),
        ));
    }
    hints = hints.child(hint_pill(theme, "next field", "tab"));
    body = body.child(hints);

    action_palette_modal(ctx, form.title())
        .on_close(ctx.link().callback(|_| Msg::Peers(PeerMsg::CloseForm)))
        .child(body)
        .key("rozi-peer-form-modal")
}

fn peer_identity_overlay(ctx: &Context<AppRoot>, prompt: &PeerIdentityPromptState) -> Element {
    prompt_overlay(
        ctx,
        PromptChrome::new(
            "Peer identity",
            "e.g. laptop (empty clears)",
            &[("save", "enter")],
        )
        .detail("Name this machine for cross-machine agent write-back and reverse peer bridges.")
        .caption(prompt.error.as_deref().map(PromptCaption::Note)),
        &prompt.input,
        crate::view::peer_identity_input_key(),
        |event| Msg::Peers(PeerMsg::IdentityChanged(event)),
        Msg::Peers(PeerMsg::CloseIdentityPrompt),
        Msg::Peers(PeerMsg::SubmitIdentity),
    )
}

pub(crate) fn agent_peers_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(overlay) = ctx.state.agent_peers_overlay.as_ref() else {
        return Text::new("").into();
    };
    if let Some(prompt) = overlay.identity_prompt.as_ref() {
        return peer_identity_overlay(ctx, prompt);
    }
    if let Some(form) = overlay.form.as_ref() {
        return peer_form_overlay(ctx, form);
    }
    peers_list_overlay(ctx, overlay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{InputFrontend, RemotePeerConfig, config_path, load_config_candidate};
    use crate::input::Action;
    use crate::ops::peers::PeerMsg;
    use crate::platform::ipc::EndpointRegistry;
    use crate::session::remote::RemoteTarget;
    use crate::session::remote::peer_bridge::{
        PeerBridge, PeerBridgeStatus, list_live_incoming_peers_in,
    };
    use tui_lipan::TestBackend;

    struct RestoreConfigFile {
        path: std::path::PathBuf,
        previous: Option<Vec<u8>>,
    }

    impl RestoreConfigFile {
        fn capture(path: std::path::PathBuf) -> Self {
            let previous = std::fs::read(&path).ok();
            Self { path, previous }
        }
    }

    impl Drop for RestoreConfigFile {
        fn drop(&mut self) {
            match &self.previous {
                Some(bytes) => {
                    let _ = std::fs::write(&self.path, bytes);
                }
                None => {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }
    }

    fn test_backend() -> TestBackend<AppRoot> {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.state_mut().config.animations.picker =
            crate::layout::anim::PickerAnimationStyle::Off;
        backend.state_mut().config.animations.enabled = false;
        backend
    }

    #[test]
    fn agent_peers_overlay_renders_statuses_groups_filtering_and_forms() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());
        std::fs::write(
            &path,
            "[remote]\nidentity = \"laptop\"\n\n[remote.peers.workstation]\nremote = \"workbox\"\nbridge = true\n\n[remote.peers.builder]\nremote = \"build-host\"\nbridge = false\n\n[remote.peers.legacy]\nremote = \"old-box\"\nbridge = true\n",
        )
        .unwrap();

        let mut backend = test_backend();
        backend.state_mut().config.remote.identity = Some("laptop".into());
        backend.state_mut().config.remote.peers.insert(
            "workstation".into(),
            RemotePeerConfig {
                remote: "workbox".into(),
                bridge: true,
            },
        );
        backend.state_mut().config.remote.peers.insert(
            "builder".into(),
            RemotePeerConfig {
                remote: "build-host".into(),
                bridge: false,
            },
        );
        backend.state_mut().config.remote.peers.insert(
            "legacy".into(),
            RemotePeerConfig {
                remote: "old-box".into(),
                bridge: true,
            },
        );

        let workbox_target = RemoteTarget::Alias("workbox".into());
        let old_target = RemoteTarget::Alias("old-box".into());

        backend
            .dispatch(Msg::RunAction(Action::OpenAgentPeers))
            .unwrap();
        // Inject synthetic live bridges and an incoming bridge after `OpenAgentPeers` (whose update
        // cycle reconciles bridges against connected SSH hosts) so all statuses render
        // deterministically without spawning SSH subprocesses.
        backend
            .state_mut()
            .remote
            .peer_bridges
            .push(PeerBridge::dormant(
                workbox_target,
                "workstation".into(),
                "laptop".into(),
                PeerBridgeStatus::Connected,
            ));
        backend
            .state_mut()
            .remote
            .peer_bridges
            .push(PeerBridge::dormant(
                old_target,
                "legacy".into(),
                "laptop".into(),
                PeerBridgeStatus::Unsupported,
            ));
        backend
            .state_mut()
            .agent_peers_overlay
            .as_mut()
            .unwrap()
            .incoming_peers = vec!["studio-mac".into()];
        backend.render();

        let text = backend.capture_frame().plain_text();
        assert!(text.contains("Agent peers"), "{text}");
        assert!(text.contains("this host · laptop"), "{text}");
        assert!(text.contains("Trusted peers"), "{text}");
        assert!(text.contains("Incoming bridges"), "{text}");
        assert!(text.contains("workstation"), "{text}");
        assert!(text.contains("Bridged · workbox"), "{text}");
        assert!(text.contains("builder"), "{text}");
        assert!(
            text.contains("Direct SSH · build-host · bridge off"),
            "{text}"
        );
        assert!(text.contains("legacy"), "{text}");
        assert!(text.contains("Unsupported · old-box"), "{text}");
        assert!(text.contains("studio-mac"), "{text}");
        assert!(text.contains("Incoming · reverse bridge"), "{text}");

        #[cfg(feature = "ui-snapshot")]
        if let Ok(png_path) = std::env::var("ROZI_TEST_PEERS_OVERLAY_PNG") {
            let png = backend.capture_ui_snapshot().to_png_default().unwrap();
            std::fs::write(png_path, png).unwrap();
        }

        // Selecting a bridged peer advertises `disable bridge`; selecting a non-bridged peer
        // advertises `enable bridge`.
        backend
            .dispatch(Msg::Peers(PeerMsg::Select(PeerRowKey::Configured(
                "workstation".into(),
            ))))
            .unwrap();
        backend.render();
        let bridged_text = backend.capture_frame().plain_text();
        assert!(
            bridged_text.contains("disable bridge Enter"),
            "{bridged_text}"
        );

        backend
            .dispatch(Msg::Peers(PeerMsg::Select(PeerRowKey::Configured(
                "builder".into(),
            ))))
            .unwrap();
        backend.render();
        let direct_text = backend.capture_frame().plain_text();
        assert!(direct_text.contains("enable bridge Enter"), "{direct_text}");

        // Selecting an incoming peer disables configured-row actions (edit, remove, toggle).
        backend
            .dispatch(Msg::Peers(PeerMsg::Select(PeerRowKey::Incoming(
                "studio-mac".into(),
            ))))
            .unwrap();
        backend.render();
        let incoming_text = backend.capture_frame().plain_text();
        assert!(!incoming_text.contains("edit Ctrl+E"), "{incoming_text}");
        assert!(!incoming_text.contains("remove Ctrl+K"), "{incoming_text}");

        // Zero-match filter disables row actions and shows empty state.
        for ch in ['z', 'z', 'z'] {
            backend
                .send_key(KeyEvent::new(KeyCode::Char(ch), KeyMods::NONE))
                .unwrap();
        }
        backend.render();
        let empty_text = backend.capture_frame().plain_text();
        assert!(empty_text.contains("No peers match `zzz`"), "{empty_text}");
        assert!(!empty_text.contains("remove Ctrl+K"), "{empty_text}");

        for _ in 0..3 {
            backend
                .send_key(KeyEvent::new(KeyCode::Backspace, KeyMods::NONE))
                .unwrap();
        }
        backend.render();

        // Two-press Ctrl+K arms then removes the selected configured peer from state and config.
        backend
            .dispatch(Msg::Peers(PeerMsg::Select(PeerRowKey::Configured(
                "legacy".into(),
            ))))
            .unwrap();
        backend
            .dispatch(Msg::Peers(PeerMsg::RemoveSelected))
            .unwrap();
        backend.render();
        let armed_text = backend.capture_frame().plain_text();
        assert!(armed_text.contains("again to remove"), "{armed_text}");
        assert!(backend.state().config.remote.peers.contains_key("legacy"));

        backend
            .dispatch(Msg::Peers(PeerMsg::RemoveSelected))
            .unwrap();
        backend.render();
        assert!(
            !backend.state().config.remote.peers.contains_key("legacy"),
            "still present; overlay={:?}, screen:\n{}",
            backend.state().agent_peers_overlay,
            backend.capture_frame().plain_text()
        );
        let saved = load_config_candidate(
            &std::fs::read_to_string(&path).unwrap(),
            InputFrontend::Terminal,
        );
        assert!(saved.warnings.is_empty(), "{:?}", saved.warnings);
        assert!(!saved.config.remote.peers.contains_key("legacy"));

        // Toggling bridge on `builder` flips `bridge` to true and persists it.
        backend
            .dispatch(Msg::Peers(PeerMsg::Activate(PeerRowKey::Configured(
                "builder".into(),
            ))))
            .unwrap();
        assert!(backend.state().config.remote.peers["builder"].bridge);
        let saved = load_config_candidate(
            &std::fs::read_to_string(&path).unwrap(),
            InputFrontend::Terminal,
        );
        assert!(saved.config.remote.peers["builder"].bridge);

        // Add form pre-fills from the current attached remote target when not yet configured.
        backend.state_mut().current_mut().remote_target =
            Some(RemoteTarget::Alias("gpu-node".into()));
        backend.dispatch(Msg::Peers(PeerMsg::OpenAddForm)).unwrap();
        backend.render();
        let form_text = backend.capture_frame().plain_text();
        assert!(form_text.contains("Add peer"), "{form_text}");
        assert!(form_text.contains("Peer ID"), "{form_text}");
        assert!(form_text.contains("Remote"), "{form_text}");
        assert!(form_text.contains("Bridge"), "{form_text}");
        assert!(form_text.contains("gpu-node"), "{form_text}");
        assert!(form_text.contains("Enabled"), "{form_text}");

        #[cfg(feature = "ui-snapshot")]
        if let Ok(png_path) = std::env::var("ROZI_TEST_PEERS_FORM_PNG") {
            let png = backend.capture_ui_snapshot().to_png_default().unwrap();
            std::fs::write(png_path, png).unwrap();
        }

        // Submitting the pre-filled form creates the peer and persists it.
        backend.dispatch(Msg::Peers(PeerMsg::SubmitForm)).unwrap();
        backend.render();
        assert_eq!(
            backend.state().config.remote.peers.get("gpu-node"),
            Some(&RemotePeerConfig {
                remote: "gpu-node".into(),
                bridge: true,
            })
        );
        let saved = load_config_candidate(
            &std::fs::read_to_string(&path).unwrap(),
            InputFrontend::Terminal,
        );
        assert!(saved.warnings.is_empty(), "{:?}", saved.warnings);
        assert!(saved.config.remote.peers.contains_key("gpu-node"));

        // Peer identity prompt rejects colliding with a configured peer, then updates cleanly.
        backend
            .dispatch(Msg::Peers(PeerMsg::OpenIdentityPrompt))
            .unwrap();
        backend.render();
        let id_prompt = backend.capture_frame().plain_text();
        assert!(id_prompt.contains("Peer identity"), "{id_prompt}");
        backend
            .state_mut()
            .agent_peers_overlay
            .as_mut()
            .unwrap()
            .identity_prompt
            .as_mut()
            .unwrap()
            .input
            .set_text("workstation");
        backend
            .dispatch(Msg::Peers(PeerMsg::SubmitIdentity))
            .unwrap();
        backend.render();
        assert!(
            backend
                .capture_frame()
                .plain_text()
                .contains("already configured as a remote peer")
        );

        backend
            .state_mut()
            .agent_peers_overlay
            .as_mut()
            .unwrap()
            .identity_prompt
            .as_mut()
            .unwrap()
            .input
            .set_text("thinkpad");
        backend
            .dispatch(Msg::Peers(PeerMsg::SubmitIdentity))
            .unwrap();
        backend.render();
        assert_eq!(
            backend.state().config.remote.identity.as_deref(),
            Some("thinkpad")
        );
        assert!(
            backend
                .capture_frame()
                .plain_text()
                .contains("this host · thinkpad")
        );
    }

    #[test]
    fn agent_peers_edit_rename_and_keyboard_form_navigation() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());
        std::fs::write(
            &path,
            "[remote]\nidentity = \"laptop\"\n\n[remote.peers.workstation]\nremote = \"workbox\"\nbridge = true\n",
        )
        .unwrap();

        let mut backend = test_backend();
        backend.state_mut().config.remote.identity = Some("laptop".into());
        backend.state_mut().config.remote.peers.insert(
            "workstation".into(),
            RemotePeerConfig {
                remote: "workbox".into(),
                bridge: true,
            },
        );
        backend
            .dispatch(Msg::RunAction(Action::OpenAgentPeers))
            .unwrap();
        backend.render();

        // Open Edit peer with Ctrl+E.
        backend
            .send_key(KeyEvent::new(KeyCode::Char('e'), KeyMods::CTRL))
            .unwrap();
        backend.render();
        let edit_text = backend.capture_frame().plain_text();
        assert!(edit_text.contains("Edit peer"), "{edit_text}");
        assert!(edit_text.contains("workstation"), "{edit_text}");
        assert!(edit_text.contains("Enabled"), "{edit_text}");

        // Edit peer starts on Remote; one Tab reaches the Bridge toggle, then Space disables it.
        backend
            .send_key(KeyEvent::new(KeyCode::Tab, KeyMods::NONE))
            .unwrap();
        backend.render();
        let bridge_focused = backend.capture_frame().plain_text();
        assert!(bridge_focused.contains("toggle Space"), "{bridge_focused}");
        backend
            .send_key(KeyEvent::new(KeyCode::Char(' '), KeyMods::NONE))
            .unwrap();
        backend.render();
        assert!(
            backend.capture_frame().plain_text().contains("Disabled"),
            "{}",
            backend.capture_frame().plain_text()
        );

        // Rename Peer ID to `office` and submit with Enter from the Bridge toggle.
        backend
            .state_mut()
            .agent_peers_overlay
            .as_mut()
            .unwrap()
            .form
            .as_mut()
            .unwrap()
            .peer_id
            .set_text("office");
        backend
            .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
            .unwrap();
        backend.render();

        assert!(
            !backend
                .state()
                .config
                .remote
                .peers
                .contains_key("workstation")
        );
        assert_eq!(
            backend.state().config.remote.peers.get("office"),
            Some(&RemotePeerConfig {
                remote: "workbox".into(),
                bridge: false,
            })
        );
        let saved = load_config_candidate(
            &std::fs::read_to_string(&path).unwrap(),
            InputFrontend::Terminal,
        );
        assert!(saved.warnings.is_empty(), "{:?}", saved.warnings);
        assert!(!saved.config.remote.peers.contains_key("workstation"));
        assert_eq!(
            saved.config.remote.peers.get("office"),
            Some(&RemotePeerConfig {
                remote: "workbox".into(),
                bridge: false,
            })
        );
    }

    #[test]
    fn agent_peers_overlay_removes_inline_peer_and_refreshes_incoming_bridges() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());
        std::fs::write(
            &path,
            "remote.identity = \"laptop\"\n\n[remote.peers]\nworkstation = { remote = \"workbox\", bridge = true }\n",
        )
        .unwrap();

        struct RemoveDir(std::path::PathBuf);
        impl Drop for RemoveDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let runtime_dir = crate::test_support::private_temp_dir("peers-incoming-refresh");
        let _cleanup_runtime = RemoveDir(runtime_dir.clone());
        let listener = EndpointRegistry::peer_bridge_endpoint(&runtime_dir, "studio-mac", "11")
            .bind()
            .unwrap()
            .into_listener();
        assert_eq!(
            list_live_incoming_peers_in(&runtime_dir),
            vec!["studio-mac".to_string()]
        );

        let mut backend = test_backend();
        backend.state_mut().config.remote.identity = Some("laptop".into());
        backend.state_mut().config.remote.peers.insert(
            "workstation".into(),
            RemotePeerConfig {
                remote: "workbox".into(),
                bridge: true,
            },
        );
        let open_update = backend
            .update_level(Msg::RunAction(Action::OpenAgentPeers))
            .unwrap();
        assert_eq!(open_update, tui_lipan::UpdateLevel::Full);
        let epoch = backend.state().agent_peers_overlay_epoch;
        assert_ne!(epoch, 0);

        // Stale epoch refreshes are ignored.
        let stale_update = backend
            .update_level(Msg::Peers(PeerMsg::IncomingRefreshed {
                epoch: epoch.wrapping_sub(1),
                peers: vec!["stale-host".into()],
            }))
            .unwrap();
        assert_eq!(stale_update, tui_lipan::UpdateLevel::None);
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .incoming_peers
                .is_empty()
        );

        // Removing the inline-table peer removes it from disk too.
        backend
            .dispatch(Msg::Peers(PeerMsg::Select(PeerRowKey::Configured(
                "workstation".into(),
            ))))
            .unwrap();
        backend
            .dispatch(Msg::Peers(PeerMsg::RemoveSelected))
            .unwrap();
        backend
            .dispatch(Msg::Peers(PeerMsg::RemoveSelected))
            .unwrap();
        let saved = load_config_candidate(
            &std::fs::read_to_string(&path).unwrap(),
            InputFrontend::Terminal,
        );
        assert!(saved.warnings.is_empty(), "{:?}", saved.warnings);
        assert!(!saved.config.remote.peers.contains_key("workstation"));

        // Live incoming refresh surfaces newly connected incoming peers (under Incoming bridges
        // when unconfigured, and on the configured row when already configured).
        backend.state_mut().config.remote.peers.insert(
            "configured-live".into(),
            RemotePeerConfig {
                remote: "cfg-host".into(),
                bridge: false,
            },
        );
        let live_peers = list_live_incoming_peers_in(&runtime_dir);
        let refresh_update = backend
            .update_level(Msg::Peers(PeerMsg::IncomingRefreshed {
                epoch,
                peers: vec!["configured-live".into(), live_peers[0].clone()],
            }))
            .unwrap();
        assert_eq!(refresh_update, tui_lipan::UpdateLevel::Full);
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(text.contains("studio-mac"), "{text}");
        assert!(text.contains("Incoming · reverse bridge"), "{text}");
        assert!(
            text.contains("Incoming · cfg-host · bridge off"),
            "configured bridge=false peer with live incoming bridge should reflect incoming status:\n{text}"
        );
        assert!(
            !text.contains("Direct SSH · cfg-host · bridge off"),
            "{text}"
        );
        assert_eq!(
            text.matches("configured-live").count(),
            1,
            "configured peer must not be duplicated under Incoming bridges:\n{text}"
        );
        assert_eq!(
            row_status(
                backend.state(),
                backend.state().agent_peers_overlay.as_ref().unwrap(),
                &PeerRowKey::Configured("configured-live".into()),
            ),
            Some(PeerRowStatus::Incoming)
        );

        // Dropping the incoming bridge endpoint causes the next refresh to drop it from the UI.
        drop(listener);
        let after_drop = list_live_incoming_peers_in(&runtime_dir);
        assert!(after_drop.is_empty(), "{after_drop:?}");
        let drop_update = backend
            .update_level(Msg::Peers(PeerMsg::IncomingRefreshed {
                epoch,
                peers: after_drop,
            }))
            .unwrap();
        assert_eq!(drop_update, tui_lipan::UpdateLevel::Full);
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(!text.contains("studio-mac"), "{text}");

        // Unchanged refresh keeps watching without forcing a full redraw.
        let idle_update = backend
            .update_level(Msg::Peers(PeerMsg::IncomingRefreshed {
                epoch,
                peers: Vec::new(),
            }))
            .unwrap();
        assert_eq!(idle_update, tui_lipan::UpdateLevel::None);

        // Closing stops further refreshes for the prior epoch.
        backend.dispatch(Msg::Peers(PeerMsg::CloseOverlay)).unwrap();
        let closed_update = backend
            .update_level(Msg::Peers(PeerMsg::IncomingRefreshed {
                epoch,
                peers: vec!["studio-mac".into()],
            }))
            .unwrap();
        assert_eq!(closed_update, tui_lipan::UpdateLevel::None);
    }

    #[test]
    fn stale_peer_edit_is_invalidated_on_reload_and_rejected_if_disk_changed_first() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());

        let initial_toml = "\
[remote]
identity = \"laptop\"

[remote.peers.workstation]
remote = \"workbox\"
bridge = true

[remote.peers.builder]
remote = \"build-host\"
bridge = false
";
        std::fs::write(&path, initial_toml).unwrap();

        let mut backend = test_backend();
        backend.dispatch(Msg::ConfigFileChanged).unwrap();
        backend.state_mut().config.remote.identity = Some("laptop".into());
        backend.state_mut().config.remote.peers.insert(
            "workstation".into(),
            RemotePeerConfig {
                remote: "workbox".into(),
                bridge: true,
            },
        );
        backend.state_mut().config.remote.peers.insert(
            "builder".into(),
            RemotePeerConfig {
                remote: "build-host".into(),
                bridge: false,
            },
        );

        backend
            .dispatch(Msg::RunAction(Action::OpenAgentPeers))
            .unwrap();
        backend
            .dispatch(Msg::Peers(PeerMsg::Select(PeerRowKey::Configured(
                "workstation".into(),
            ))))
            .unwrap();
        backend.dispatch(Msg::Peers(PeerMsg::OpenEditForm)).unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .form
                .is_some()
        );

        // 1. An unrelated reload (editing `builder`) leaves the `workstation` edit form open.
        let unrelated_change = initial_toml.replace("build-host", "build-host-2");
        std::fs::write(&path, &unrelated_change).unwrap();
        backend.dispatch(Msg::ConfigFileChanged).unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .form
                .is_some()
        );

        // 2. If `workstation` is edited on disk before ConfigFileChanged arrives, SubmitForm
        //    rejects the stale save and never overwrites disk.
        let disk_disabled = unrelated_change.replace("bridge = true", "bridge = false");
        std::fs::write(&path, &disk_disabled).unwrap();
        backend
            .state_mut()
            .agent_peers_overlay
            .as_mut()
            .unwrap()
            .form
            .as_mut()
            .unwrap()
            .remote
            .set_text("workbox-stale");
        backend.dispatch(Msg::Peers(PeerMsg::SubmitForm)).unwrap();
        let form = backend
            .state()
            .agent_peers_overlay
            .as_ref()
            .unwrap()
            .form
            .as_ref()
            .expect("stale edit form stays open with error");
        assert!(form.error.is_some());
        let on_disk = load_config_candidate(
            &std::fs::read_to_string(&path).unwrap(),
            InputFrontend::Terminal,
        );
        assert_eq!(on_disk.config.remote.peers["workstation"].remote, "workbox");
        assert!(!on_disk.config.remote.peers["workstation"].bridge);

        // 3. Once ConfigFileChanged reloads the modified/removed peer, the stale form is closed.
        let disk_removed = "\
[remote]
identity = \"laptop\"

[remote.peers.builder]
remote = \"build-host-2\"
bridge = false
";
        std::fs::write(&path, disk_removed).unwrap();
        backend.dispatch(Msg::ConfigFileChanged).unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .form
                .is_none()
        );
        assert!(
            !backend
                .state()
                .config
                .remote
                .peers
                .contains_key("workstation")
        );
    }

    #[test]
    fn stale_identity_prompt_and_armed_removal_invalidate_when_config_changes() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());

        let initial_toml = "\
[remote]
identity = \"laptop\"

[remote.peers.workstation]
remote = \"workbox\"
bridge = true

[remote.peers.builder]
remote = \"build-host\"
bridge = false
";
        std::fs::write(&path, initial_toml).unwrap();

        let mut backend = test_backend();
        backend.dispatch(Msg::ConfigFileChanged).unwrap();
        backend
            .dispatch(Msg::RunAction(Action::OpenAgentPeers))
            .unwrap();

        // 1. Open identity prompt, then clear identity on disk before ConfigFileChanged arrives.
        backend
            .dispatch(Msg::Peers(PeerMsg::OpenIdentityPrompt))
            .unwrap();
        let cleared_toml = initial_toml.replace("identity = \"laptop\"\n", "");
        std::fs::write(&path, &cleared_toml).unwrap();
        backend
            .dispatch(Msg::Peers(PeerMsg::SubmitIdentity))
            .unwrap();
        let prompt = backend
            .state()
            .agent_peers_overlay
            .as_ref()
            .unwrap()
            .identity_prompt
            .as_ref()
            .expect("stale identity prompt remains open with inline error");
        assert!(prompt.error.is_some());
        let on_disk = load_config_candidate(
            &std::fs::read_to_string(&path).unwrap(),
            InputFrontend::Terminal,
        );
        assert_eq!(on_disk.config.remote.identity, None);

        // 2. Reloading the cleared identity closes the stale prompt.
        backend.dispatch(Msg::ConfigFileChanged).unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .identity_prompt
                .is_none()
        );
        assert_eq!(backend.state().config.remote.identity, None);

        // An unrelated peer edit does NOT close an open identity prompt.
        backend
            .dispatch(Msg::Peers(PeerMsg::OpenIdentityPrompt))
            .unwrap();
        let unrelated_toml = cleared_toml.replace("build-host", "build-host-2");
        std::fs::write(&path, &unrelated_toml).unwrap();
        backend.dispatch(Msg::ConfigFileChanged).unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .identity_prompt
                .is_some()
        );
        backend
            .dispatch(Msg::Peers(PeerMsg::CloseIdentityPrompt))
            .unwrap();

        // 3. Arm removal on `workstation`, then replace its destination on disk before reload.
        backend
            .dispatch(Msg::Peers(PeerMsg::Select(PeerRowKey::Configured(
                "workstation".into(),
            ))))
            .unwrap();
        backend
            .dispatch(Msg::Peers(PeerMsg::RemoveSelected))
            .unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .pending_remove
                .is_some()
        );
        let replaced_toml = unrelated_toml.replace("workbox", "workbox-2");
        std::fs::write(&path, &replaced_toml).unwrap();
        backend
            .dispatch(Msg::Peers(PeerMsg::RemoveSelected))
            .unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .pending_remove
                .is_none()
        );
        let on_disk = load_config_candidate(
            &std::fs::read_to_string(&path).unwrap(),
            InputFrontend::Terminal,
        );
        assert_eq!(
            on_disk.config.remote.peers["workstation"].remote,
            "workbox-2"
        );

        // 4. Reloading after arming removal also disarms when the peer's destination changed.
        backend.dispatch(Msg::ConfigFileChanged).unwrap();
        backend
            .dispatch(Msg::Peers(PeerMsg::Select(PeerRowKey::Configured(
                "workstation".into(),
            ))))
            .unwrap();
        backend
            .dispatch(Msg::Peers(PeerMsg::RemoveSelected))
            .unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .pending_remove
                .is_some()
        );
        let replaced_again = replaced_toml.replace("workbox-2", "workbox-3");
        std::fs::write(&path, &replaced_again).unwrap();
        backend.dispatch(Msg::ConfigFileChanged).unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .pending_remove
                .is_none()
        );
        // Pressing RemoveSelected now arms fresh instead of deleting `workbox-3`.
        backend
            .dispatch(Msg::Peers(PeerMsg::RemoveSelected))
            .unwrap();
        assert!(
            backend
                .state()
                .agent_peers_overlay
                .as_ref()
                .unwrap()
                .pending_remove
                .is_some()
        );
        assert_eq!(
            backend.state().config.remote.peers["workstation"].remote,
            "workbox-3"
        );
    }
}
