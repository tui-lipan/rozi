use tui_lipan::prelude::*;

use crate::pane::id::PaneId;

/// Key a dialog or field and give it the same name as an automation ID, so `lipan` scenarios can
/// act on it and check it as `#rozi-…`. Use it only for keys that are on screen once.
///
/// Only debug builds carry the ID. tui-lipan ends the client on a frame with two equal IDs, and a
/// name that exists for scripts is not worth that risk to someone's session.
#[track_caller]
pub(crate) fn scripted(element: impl Into<Element>, key: impl Into<String>) -> Element {
    let key = key.into();
    let element = element.into();
    if cfg!(debug_assertions) {
        element.automation_id(key.clone()).key(key)
    } else {
        element.key(key)
    }
}

pub fn pane_window_key(id: PaneId, generation: u64) -> String {
    format!("rozi-pane-{id}-{generation}")
}

pub fn pane_id_from_window_key(key: &str) -> Option<PaneId> {
    let (id, generation) = key.strip_prefix("rozi-pane-")?.rsplit_once('-')?;
    generation.parse::<u64>().ok()?;
    id.parse().ok()
}

pub fn pane_body_key(id: PaneId) -> String {
    format!("rozi-pane-body-{id}")
}

pub fn pane_terminal_key(id: PaneId) -> String {
    format!("rozi-terminal-{id}")
}

pub fn search_input_key() -> &'static str {
    "rozi-search-input"
}

pub fn rename_input_key() -> &'static str {
    "rozi-rename-input"
}

pub fn recording_mark_input_key() -> &'static str {
    "rozi-recording-mark-input"
}

pub fn rename_session_input_key() -> &'static str {
    "rozi-rename-session-input"
}

pub fn save_profile_key() -> &'static str {
    "rozi-save-profile-input"
}

pub fn profile_picker_key() -> &'static str {
    "rozi-profile-picker"
}

pub fn worktree_picker_key() -> &'static str {
    "rozi-worktree-picker"
}

pub fn worktree_form_input_key(field: crate::state::WorktreeFormField) -> &'static str {
    use crate::state::WorktreeFormField;
    match field {
        WorktreeFormField::Branch => "rozi-worktree-form-input",
        WorktreeFormField::Base => "rozi-worktree-form-base",
        WorktreeFormField::Path => "rozi-worktree-form-path",
    }
}

pub fn session_picker_key() -> &'static str {
    "rozi-session-picker"
}

pub fn ports_overlay_key() -> &'static str {
    "rozi-ports-overlay"
}

pub fn port_form_input_key(field: crate::state::PortFormField) -> &'static str {
    use crate::state::PortFormField;
    match field {
        PortFormField::RemoteHost => "rozi-port-form-host",
        PortFormField::RemotePort => "rozi-port-form-input",
        PortFormField::LocalPort => "rozi-port-form-local",
    }
}

pub fn agent_peers_key() -> &'static str {
    "rozi-agent-peers"
}

pub fn peer_form_input_key(field: crate::state::PeerFormField) -> &'static str {
    use crate::state::PeerFormField;
    match field {
        PeerFormField::PeerId => "rozi-peer-form-input",
        PeerFormField::Remote => "rozi-peer-form-remote",
        PeerFormField::Bridge => "rozi-peer-form-bridge",
    }
}

pub fn peer_identity_input_key() -> &'static str {
    "rozi-peer-identity-input"
}

pub fn agent_conversations_key() -> &'static str {
    "rozi-agent-conversations"
}

pub fn agent_conversations_transcript_key() -> &'static str {
    "rozi-agent-conversations-transcript"
}

pub fn agent_picker_key() -> &'static str {
    "rozi-agent-picker"
}

pub fn host_form_input_key(field: crate::state::HostFormField) -> &'static str {
    use crate::state::HostFormField;
    match field {
        HostFormField::Host => "rozi-host-form-input",
        HostFormField::User => "rozi-host-form-user",
        HostFormField::Port => "rozi-host-form-port",
    }
}

/// The field that answers an OpenSSH password or host-key prompt.
pub fn askpass_input_key() -> &'static str {
    "rozi-askpass-input"
}

/// One chip in the answer row of a prompt that is chosen rather than typed. Focus is the
/// selection here, so the key is what moves it — and what a capture asserts against.
pub fn dialog_answer_key(index: usize) -> String {
    format!("rozi-dialog-answer-{index}")
}

pub fn collaboration_key() -> &'static str {
    "rozi-collaboration"
}

pub fn sharing_key() -> &'static str {
    "rozi-sharing"
}

pub fn phone_pairing_key() -> &'static str {
    "rozi-phone-pairing"
}

/// What takes the dialog's keys: nothing in it can be selected.
pub fn phone_pairing_keys_key() -> &'static str {
    "rozi-phone-pairing-keys"
}

pub fn follow_prompt_key() -> &'static str {
    "rozi-follow-prompt"
}

pub fn theme_picker_key() -> &'static str {
    "rozi-theme-picker"
}

pub fn layout_picker_key() -> &'static str {
    "rozi-layout-picker"
}

pub fn palette_key() -> &'static str {
    "rozi-command-palette"
}

pub fn pick_key() -> &'static str {
    "rozi-pick"
}

/// The text prompt an action raises over the picker.
pub fn pick_prompt_input_key() -> &'static str {
    "rozi-pick-prompt-input"
}

/// The sidebar's row list — the `request_focus` target for every tab except the file tree, which
/// mounts under its own root-derived key.
pub fn sidebar_body_key() -> &'static str {
    "rozi-sidebar-body"
}

/// Stable key for the complete sidebar focus region.
pub fn sidebar_region_key() -> &'static str {
    "rozi-sidebar"
}

pub fn settings_palette_key() -> &'static str {
    "rozi-settings-palette"
}

pub fn settings_choice_key() -> &'static str {
    "rozi-settings-choice"
}

pub fn welcome_key() -> &'static str {
    "rozi-welcome"
}

pub fn release_notes_key() -> &'static str {
    "rozi-release-notes"
}

pub fn extensions_key() -> &'static str {
    "rozi-extensions"
}

pub fn extension_detail_key() -> &'static str {
    "rozi-extension-detail"
}

pub fn extension_install_input_key() -> &'static str {
    "rozi-extension-install-source"
}

pub fn extension_install_error_key() -> &'static str {
    "rozi-extension-install-error"
}

pub fn settings_number_slider_key() -> &'static str {
    "rozi-settings-number-slider"
}

/// Key of the Settings number editor's field at `index`.
pub fn settings_number_field_key(index: usize) -> &'static str {
    const KEYS: [&str; 4] = [
        "rozi-settings-number-0",
        "rozi-settings-number-1",
        "rozi-settings-number-2",
        "rozi-settings-number-3",
    ];
    KEYS[index.min(KEYS.len() - 1)]
}

pub fn help_filter_key() -> &'static str {
    "rozi-help-filter"
}

pub fn keybinding_capture_key() -> &'static str {
    "rozi-keybinding-capture"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_window_key_parser_requires_id_and_generation() {
        assert_eq!(pane_id_from_window_key("rozi-pane-42-7"), Some(42));
        assert_eq!(pane_id_from_window_key("rozi-pane-42"), None);
        assert_eq!(pane_id_from_window_key("rozi-pane-x-7"), None);
        assert_eq!(pane_id_from_window_key("rozi-pane-42-x"), None);
        assert_eq!(pane_id_from_window_key("rozi-pane-body-42"), None);
    }
}
