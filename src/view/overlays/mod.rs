pub(in crate::view::overlays) use std::str::FromStr;
pub(in crate::view::overlays) use std::sync::Arc;

pub(in crate::view::overlays) use tui_lipan::prelude::*;
pub(in crate::view::overlays) use tui_lipan::rank_search_palette_indices_with_mode;
pub(in crate::view::overlays) use tui_lipan::utils::color_contrast::readable_text_color;

pub(in crate::view::overlays) use crate::input::Action;
pub(in crate::view::overlays) use crate::state::{
    MAX_MATCHES, ProfilePickerState, ScrollbackSearchState, SessionPickerState, SettingsAction,
};
pub(in crate::view::overlays) use crate::{AppRoot, Msg};

pub(in crate::view::overlays) use super::widget_keys::{
    askpass_input_key, collaboration_key, extension_detail_key, extension_install_error_key,
    extension_install_input_key, extensions_key, help_filter_key, keybinding_capture_key,
    layout_picker_key, palette_key, pick_key, pick_prompt_input_key, profile_picker_key,
    recording_mark_input_key, release_notes_key, rename_input_key, rename_session_input_key,
    save_profile_key, search_input_key, session_picker_key, settings_choice_key,
    settings_number_field_key, settings_palette_key, sharing_key, theme_picker_key, welcome_key,
};
pub(in crate::view::overlays) use super::{
    ACTION_PALETTE_MAX_HEIGHT_PERCENT, action_palette_modal, action_palette_modal_with_width,
    fg_only, input_focus_style, modal_scrollbar_config, modal_title_style,
    nested_action_palette_modal, overlay_border_style, picker_selection, rozi_chrome, rozi_fg,
    search_entries_with_groups, shared_search_palette, styled_modal, with_desktop_modal_backdrop,
};

mod agent_conversations;
mod agents;
mod commands;
mod common;
mod confirm;
mod extensions;
mod form;
mod git_diff;
pub(crate) use git_diff::{GIT_DIFF_CONTENT, git_diff_overlay};
mod help;
mod layout;
pub(crate) mod linked;
mod palette;
mod pane_preview;
pub(crate) use pane_preview::{PANE_PREVIEW_KEYS, pane_preview_overlay};
mod peers;
mod phone_pairing;
mod pick;
mod ports;
mod profiles;
mod prompts;
mod relaunch;
mod release_notes;
mod remotes;
pub(crate) mod saved;
mod search;
mod self_update;
mod sessions;
mod settings;
mod sharing;
mod steps;
mod task_card;
mod transfer;
mod welcome;
mod worktrees;

pub(crate) use agent_conversations::agent_conversations_overlay;
pub(crate) use agents::agent_picker_overlay;
pub(crate) use commands::{launcher_picker, palette_overlay};
pub(crate) use confirm::{DIALOG_AFFIRM, DIALOG_REFUSE};
pub(crate) use extensions::{
    extension_detail_overlay, extension_install_progress_overlay, extensions_overlay,
};
pub(crate) use help::{help_overlay, keybinding_editor_dialog_overlay, neighbor_keybinding_id};
pub(crate) use layout::layout_picker_overlay;
pub(crate) use peers::agent_peers_overlay;
pub(crate) use phone_pairing::phone_pairing_overlay;
pub(crate) use pick::{pick_overlay, pick_prompt_overlay};
pub(crate) use ports::ports_overlay;
pub(crate) use profiles::profile_picker_overlay;
pub(crate) use prompts::{
    askpass_overlay, extension_install_prompt_overlay, launcher_overlay, recording_mark_overlay,
    rename_overlay, rename_session_overlay, save_profile_overlay,
};
pub(crate) use relaunch::relaunch_overlay;
pub(crate) use release_notes::release_notes_overlay;
pub(crate) use search::search_overlay;
pub(crate) use self_update::self_update_overlay;
pub(crate) use sessions::{
    collaboration_overlay, follow_prompt_overlay, reconnecting_overlay, session_picker_overlay,
};
pub(crate) use settings::{
    settings_choice_overlay, settings_number_overlay, settings_overlay, settings_query_selection,
    theme_picker_overlay,
};
pub(crate) use sharing::sharing_overlay;
pub(crate) use task_card::task_card_overlay;
pub(crate) use transfer::transfer_overlay;
pub(crate) use welcome::{
    preferred_shortcut, tutorial_coach_layer, tutorial_setup_sub_overlay, welcome_overlay,
};
pub(crate) use worktrees::worktree_overlay;

pub(in crate::view::overlays) use common::{ctrl_letter, hint_button, hint_pill, hint_row};
pub(in crate::view::overlays) use confirm::{
    DialogButton, DialogChrome, dialog_button_row, dialog_overlay,
};
pub(crate) use palette::PICKER_DESCRIPTION_GAP;
pub(in crate::view::overlays) use palette::{
    OverlayAction, OverlayItemRenderer, OverlayPalette, OverlayTabs, overlay_hints,
    overlay_interceptor, picker_description, picker_row, wrap_palette, wrap_palette_spotlit,
};
pub(in crate::view::overlays) use pick::fit_description;
pub(in crate::view::overlays) use profiles::render_ephemeral_session_item;
pub(in crate::view::overlays) use prompts::{
    PromptCaption, PromptChrome, action_palette, prompt_caption_accent, prompt_detail_row,
    prompt_highlight_row, prompt_overlay, receding_backdrop, receding_tint,
};
pub(in crate::view::overlays) use settings::action_search_palette;

mod sidebar_manager;
pub(crate) use sidebar_manager::sidebar_manager_overlay;
mod tab_settings;
pub(crate) use tab_settings::{
    tab_setting_choice_overlay, tab_setting_prompt_overlay, tab_settings_overlay,
};
