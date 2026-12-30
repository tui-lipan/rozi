//! Runtime command registry: registration, bindings, availability, and dynamic labels.

use std::str::FromStr;
use std::sync::Arc;

use tui_lipan::prelude::*;

use crate::config::{Config, UserCommandAction};
use crate::input::Action;
use crate::state::{BlockedShortcuts, Mode, Pane, State, cap_style_label};
use crate::{AppRoot, Msg};

use super::catalog::*;

#[derive(Clone, Debug)]
pub(crate) struct EditableCommand {
    /// Stable id written under `[keys]`.
    pub(crate) config_id: String,
    /// Runtime registry id. Named commands carry the `command.` namespace here.
    pub(crate) registry_id: String,
    pub(crate) label: String,
    pub(crate) current_hint: String,
    pub(crate) default_hint: String,
    pub(crate) overridden: bool,
}

/// Commands the in-app keybinding editor can persist without exposing config representation.
///
/// Inline `[keys]` commands have no stable action id, generated workspace ranges are intentionally
/// presented as one help row, and framework/internal commands do not belong to user config.
pub(crate) fn editable_commands(ctx: &Context<AppRoot>) -> Vec<EditableCommand> {
    let named_ids = ctx
        .state
        .config
        .commands
        .iter()
        .map(|command| command.id.as_str())
        .collect::<std::collections::HashSet<_>>();

    ctx.command_registry()
        .entries()
        .into_iter()
        .filter_map(|entry| {
            let registry_id = entry.id.as_str();
            let (config_id, default_hint) = if Action::from_id(registry_id).is_some() {
                (
                    registry_id,
                    builtin_default_keybinding_hint(&ctx.state.config, registry_id),
                )
            } else if let Some(id) = registry_id.strip_prefix("command.")
                && named_ids.contains(id)
            {
                (id, named_command_default_hint(&ctx.state.config, id))
            } else {
                return None;
            };
            Some(EditableCommand {
                config_id: config_id.to_string(),
                registry_id: registry_id.to_string(),
                label: entry.label.to_string(),
                current_hint: entry.keybinding_hint.as_deref().unwrap_or("").to_string(),
                default_hint,
                overridden: ctx.state.config.key_overrides.contains_key(config_id),
            })
        })
        .collect()
}

/// Whether app command chords should currently match at all: only in `Mode::Normal` with no
/// modal overlay focused. Scratch is a real pane workspace and keeps pane commands active.
/// Gating the whole registry (rather than special-casing each handler) means a leading
/// `Ctrl+A` never even becomes a pending chord while, say, a rename prompt's `Input` wants
/// that key for select-all, and `Resize`/`Copy` mode's own plain keys are never shadowed by
/// a chord.
pub(crate) fn commands_active(state: &State) -> bool {
    // One list, not two. This used to enumerate every overlay again beside
    // `State::has_modal_overlay`, and the two drifted: an overlay added to one and forgotten in the
    // other either kept chords live over itself or refused to open over nothing. A password field
    // is part of that list for the same reason as the rest - arbitrary text must reach the field,
    // not run whatever chord it happens to contain.
    state.mode == Mode::Normal
        && !state.has_modal_overlay()
        && state.current().connection != crate::state::ConnectionState::Reconnecting
}

/// Whether the command registry needs rebuilding before the next key is routed.
///
/// `commands_dirty` is an announcement, and announcements get forgotten - opening a picker set its
/// overlay flag without making one, so every chord stayed enabled over it. The gate itself is cheap
/// to evaluate, so it is compared against what the registry was last built with rather than trusted
/// to a flag. Anything that opens or closes an overlay is then covered whether it remembers or not.
pub(crate) fn needs_sync(state: &State) -> bool {
    state.commands_dirty
        || state.commands_gate != commands_active(state)
        || state.commands_float_movement != focused_pane_can_slide(state)
        || state.commands_spatial != command_available(Action::SpatialOverview, state)
        || state.commands_alternate_screen
            != crate::ops::scrollback::focused_pane_on_alternate_screen(state)
        || state.blocked_shortcuts.as_ref().map(|keys| keys.mode) != shortcut_feedback_mode(state)
}

fn shortcut_feedback_mode(state: &State) -> Option<Mode> {
    (state.mode.shows_shortcut_feedback() && !state.has_modal_overlay()).then_some(state.mode)
}

/// Register (or re-register, replacing by id) every command from the current `State`: builtin
/// actions, workspace digit switches, and user `[keys]` commands. Idempotent - call again after
/// anything that changes shortcuts (config reload), labels (toggle actions, layout cycling), or
/// the `commands_active` gate (mode/overlay transitions).
/// Rebuild the registry if anything it renders from moved, then record what it now believes.
///
/// The one entry point for keeping the registry current: it answers both "someone asked" and "the
/// gate flipped and nobody said so".
pub(crate) fn sync_if_needed(ctx: &mut Context<AppRoot>) {
    if !needs_sync(&ctx.state) {
        return;
    }
    ctx.state.commands_dirty = false;
    ctx.state.commands_gate = commands_active(&ctx.state);
    sync(ctx);
}

fn focused_pane_can_slide(state: &State) -> bool {
    state.focused_pane().is_some_and(|focused| {
        state
            .active_workspace_ref()
            .panes
            .iter()
            .any(|pane| pane.id == focused && pane.floating && !pane.fullscreen)
    })
}

pub(crate) fn sync(ctx: &mut Context<AppRoot>) {
    let mut entries = Vec::new();
    let state = &ctx.state;
    let config = &state.config;
    let active = commands_active(state);
    let float_movement = focused_pane_can_slide(state);
    let alternate_screen = crate::ops::scrollback::focused_pane_on_alternate_screen(state);
    for command in BUILTIN_COMMANDS {
        if matches!(
            command.action,
            Action::Zoom(_)
                | Action::NewWindow
                | Action::TearOffPane
                | Action::TearOffWorkspace
                | Action::ReturnWorkspace
        ) && config.input.frontend == crate::config::InputFrontend::Terminal
        {
            continue;
        }
        let id = command
            .action
            .id()
            .expect("BUILTIN_COMMANDS entries always have a stable id");
        let shortcuts = resolve_shortcuts(config, id, command.default_keys);
        let hint = builtin_keybinding_hint(config, id, command.default_keys);
        let label = resolved_label(command.action, command.label, state);
        let action = command.action;
        let enabled = command_available(action, state);
        let link = ctx.link().clone();
        entries.push(
            CommandEntry::builder(id)
                .label(label)
                .category(command.category)
                .keybinding_hint_opt(hint)
                .shortcuts(shortcuts)
                .enabled(enabled)
                .repeatable(
                    matches!(action, Action::AdjustRatio(_) | Action::Zoom(_))
                        || (float_movement && matches!(action, Action::Move(_) | Action::Swap(_))),
                )
                .handler(Callback::new(move |_| link.send(Msg::RunAction(action))))
                .build(),
        );
    }

    push_forward_prefix_command(ctx, &mut entries, config);
    push_workspace_commands(ctx, &mut entries);
    push_named_commands(ctx, &mut entries, config);
    push_user_commands(ctx, &mut entries, config);
    push_session_actions(ctx, &mut entries);

    let mode = shortcut_feedback_mode(state);
    if state.blocked_shortcuts.as_ref().map(|keys| keys.mode) != mode {
        crate::view::animation::clear_mode_pulse(ctx);
    }
    ctx.state.commands_float_movement = float_movement;
    ctx.state.commands_spatial = command_available(Action::SpatialOverview, &ctx.state);
    ctx.state.commands_alternate_screen = alternate_screen;
    ctx.state.blocked_shortcuts = mode.map(|mode| BlockedShortcuts {
        mode,
        matcher: tui_lipan::ChordMatcher::new(
            entries
                .iter()
                .filter(|entry| entry.enabled)
                .flat_map(|entry| entry.shortcuts.iter().cloned().map(|binding| (binding, ())))
                .collect(),
        ),
        pending_since: None,
    });
    // Registration needs the context mutably, so it follows the reads that build the entries.
    for mut entry in entries {
        entry.enabled &= active;
        ctx.register_command(entry);
    }
}

/// The session's deployed actions this client may run: none if it may only watch.
pub(crate) fn offered_session_actions(
    attachment: &crate::state::Attachment,
) -> Vec<crate::control::PaletteAction> {
    if attachment
        .shared
        .as_ref()
        .is_some_and(|shared| shared.read_only)
    {
        return Vec::new();
    }
    attachment.session_actions.clone()
}

fn push_session_actions(ctx: &Context<AppRoot>, entries: &mut Vec<CommandEntry>) {
    const PREFIX: &str = "session-action.";
    let actions = offered_session_actions(ctx.state.current());
    let registry = ctx.command_registry();
    let stale_ids: Vec<_> = registry
        .entries()
        .into_iter()
        .filter_map(|entry| {
            let id = entry.id.as_str().strip_prefix(PREFIX)?;
            (!actions.iter().any(|action| action.id == id)).then_some(entry.id)
        })
        .collect();
    for id in stale_ids {
        registry.unregister(id);
    }
    for action in actions {
        let link = ctx.link().clone();
        entries.push(
            CommandEntry::builder(format!("{PREFIX}{}", action.id))
                .label(action.title)
                .category("Session")
                .repeatable(false)
                .handler(Callback::new(move |_| {
                    link.send(Msg::RunPaletteAction(action.id.clone()))
                }))
                .build(),
        );
    }
}

fn push_forward_prefix_command(
    ctx: &Context<AppRoot>,
    entries: &mut Vec<CommandEntry>,
    config: &Config,
) {
    let (shortcuts, prefix_key) = prefix_forward_binding(config)
        .map(|(binding, key)| (KeyBindings::from_bindings([binding]), Some(key)))
        .unwrap_or_else(|| (KeyBindings::from_bindings([]), None));
    let link = ctx.link().clone();
    entries.push(
        CommandEntry::builder(FORWARD_PREFIX_COMMAND_ID)
            .shortcuts(shortcuts)
            .handler(Callback::new(move |_| {
                if let Some(key) = prefix_key {
                    link.send(Msg::ForwardPrefix(key));
                }
            }))
            .build(),
    );
}

fn prefix_forward_binding(config: &Config) -> Option<(KeyBinding, KeyEvent)> {
    let binding = prefix_forward_chord(&config.input)?;
    let mut events = config.input.prefix.key_events().ok()?;
    (events.len() == 1).then(|| (binding, events.remove(0)))
}

fn push_workspace_commands(ctx: &Context<AppRoot>, entries: &mut Vec<CommandEntry>) {
    // One kind after another, so a palette query matching several lists switches ahead of moves.
    for (index, digit) in WORKSPACE_DIGITS.into_iter().enumerate() {
        push_workspace_command(ctx, entries, "switch", "", &[digit.to_string()], index);
    }
    let shifted = || WORKSPACE_DIGITS.into_iter().zip(WORKSPACE_SHIFT_SYMBOLS);
    for (index, (digit, symbol)) in shifted().enumerate() {
        let keys = [format!("shift-{digit}"), symbol.to_string()];
        push_workspace_command(ctx, entries, "move", "Shift+", &keys, index);
    }
    for (index, (digit, symbol)) in shifted().enumerate() {
        let keys = [format!("ctrl-shift-{digit}"), format!("ctrl-{symbol}")];
        push_workspace_command(ctx, entries, "relocate", "Ctrl+Shift+", &keys, index);
    }
}

/// Register `workspace.<kind>.<index + 1>`. `keys` are the spellings terminals report for one key.
/// The hint names it by its digit, since the shifted symbol differs between keyboard layouts.
fn push_workspace_command(
    ctx: &Context<AppRoot>,
    entries: &mut Vec<CommandEntry>,
    kind: &str,
    modifiers: &str,
    keys: &[String],
    index: usize,
) {
    let id = format!("workspace.{kind}.{}", index + 1);
    let action = workspace_command_action(&id).expect("generated workspace ids resolve");
    let link = ctx.link().clone();
    entries.push(
        CommandEntry::builder(id)
            .category("Workspaces")
            .keybinding_hint(format!("{modifiers}{}", index + 1))
            .shortcuts(KeyBindings::from_bindings(default_shortcuts_for(
                &ctx.state.config,
                keys,
            )))
            .repeatable(false)
            .handler(Callback::new(move |_| link.send(Msg::RunAction(action))))
            .build(),
    );
}

fn push_user_commands(ctx: &Context<AppRoot>, entries: &mut Vec<CommandEntry>, config: &Config) {
    for (index, command) in config.user_commands.iter().enumerate() {
        let id = format!("user.{index}");
        let link = ctx.link().clone();
        entries.push(
            CommandEntry::builder(id)
                .label(command.label())
                .category("Custom")
                .keybinding_hint(command.hint.clone())
                .shortcuts(KeyBindings::from_bindings(command.bindings.iter().cloned()))
                // A `send` binding stands in for the keys it types, so it repeats like them.
                .repeatable(matches!(command.action, UserCommandAction::Send(_)))
                .handler(Callback::new(move |_| {
                    link.send(Msg::RunAction(Action::RunUserCommand(index)))
                }))
                .build(),
        );
    }

    // A config reload can shrink `user_commands`; drop any `user.N` entries left registered
    // from a longer previous list; `register_command` only ever replaces an id, it never
    // removes ids that stop being passed to it.
    let registry = ctx.command_registry();
    let current_len = config.user_commands.len();
    let stale_ids: Vec<_> = registry
        .entries()
        .into_iter()
        .filter_map(|entry| {
            let index: usize = entry.id.as_str().strip_prefix("user.")?.parse().ok()?;
            (index >= current_len).then_some(entry.id)
        })
        .collect();
    for id in stale_ids {
        registry.unregister(id);
    }
}

fn push_named_commands(ctx: &Context<AppRoot>, entries: &mut Vec<CommandEntry>, config: &Config) {
    for (index, command) in config.commands.iter().enumerate() {
        let registry_id = format!("command.{}", command.id);
        // An extension's suggested chord is a default, so it behaves like one: `[keys]` still wins,
        // and `resolve_shortcuts` consults that first.
        let suggested: Vec<_> = config
            .extension_key_defaults
            .get(&command.id)
            .cloned()
            .unwrap_or_default();
        let shortcuts = if config.key_overrides.contains_key(&command.id) {
            resolve_shortcuts(config, &command.id, &[])
        } else {
            KeyBindings::from_bindings(suggested.iter().cloned())
        };
        let hint = if config.key_overrides.contains_key(&command.id) {
            builtin_keybinding_hint(config, &command.id, &[])
        } else {
            let hint = KeyBindings::from_bindings(suggested.iter().cloned()).label();
            (!hint.is_empty()).then(|| Arc::<str>::from(hint))
        };
        let link = ctx.link().clone();
        entries.push(
            CommandEntry::builder(registry_id)
                .label(command.label())
                .category(command.category.clone())
                .keybinding_hint_opt(hint)
                .shortcuts(shortcuts)
                .repeatable(false)
                .handler(Callback::new(move |_| {
                    link.send(Msg::RunAction(Action::RunNamedCommand(index)))
                }))
                .build(),
        );
    }

    let current: std::collections::HashSet<_> = config
        .commands
        .iter()
        .map(|command| command.id.as_str())
        .collect();
    let registry = ctx.command_registry();
    let stale_ids: Vec<_> = registry
        .entries()
        .into_iter()
        .filter_map(|entry| {
            let id = entry.id.as_str().strip_prefix("command.")?;
            (!current.contains(id)).then_some(entry.id)
        })
        .collect();
    for id in stale_ids {
        registry.unregister(id);
    }
}

pub(crate) fn command_available(action: Action, state: &State) -> bool {
    if crate::actions::is_blocked_by_scratchpad(state, action) {
        return false;
    }
    let shared = state.current().shared.as_ref();
    match action {
        Action::SpatialBookmarks
        | Action::SpatialMinimap
        | Action::SpatialZoom(_)
        | Action::SpatialTidy
        | Action::SpatialOverview => {
            (!matches!(action, Action::SpatialZoom(_))
                || state.config.input.frontend != crate::config::InputFrontend::Terminal)
                && !state.current().workspaces.is_empty()
                && state.active_workspace_ref().layout_kind
                    == crate::layout::model::LayoutKind::Spatial
        }
        Action::Zoom(_) | Action::NewWindow => {
            state.config.input.frontend != crate::config::InputFrontend::Terminal
        }
        Action::TearOffPane => {
            state.config.input.frontend != crate::config::InputFrontend::Terminal
                && !state.scratch_visible
                && state
                    .focused_pane()
                    .is_some_and(|id| crate::ops::window::can_tear_off_pane(state, id))
        }
        Action::TearOffWorkspace => {
            state.config.input.frontend != crate::config::InputFrontend::Terminal
                && crate::ops::window::can_tear_off_workspace(
                    state,
                    state.current().active_workspace,
                )
        }
        Action::ReturnWorkspace => {
            crate::ops::window::can_return_workspace(state, state.current().active_workspace)
        }
        Action::RespawnPane => state.focused_pane().is_some_and(|focused| {
            state
                .active_workspace_ref()
                .panes
                .iter()
                .find(|pane| pane.id == focused)
                .is_some_and(|pane| {
                    matches!(pane.terminal.status, ManagedTerminalStatus::Exited(_))
                })
        }),
        // The roster lists other clients and acts on them, so it is worth opening only when there is
        // somebody in it. Parked clients count: they are still attached and still removable.
        Action::OpenCollaborators => shared.is_some_and(|shared| {
            shared
                .clients
                .iter()
                .any(|client| client.id != shared.client_id)
        }),
        Action::OpenAgentPane => {
            shared.is_none_or(|shared| !shared.read_only)
                && state
                    .current()
                    .session_client
                    .as_ref()
                    .is_some_and(|client| {
                        client.supports(crate::session::protocol::Capability::AgentLaunch)
                    })
        }
        Action::MovePaneToSession => {
            state.current().session_attached
                && state.focused_pane_target().is_some_and(|(_, local)| !local)
        }
        Action::OpenSharing => state.current().session_attached,
        // A disabled shortcut does not match, so the key reaches a full-screen program instead.
        Action::ScrollPageUp
        | Action::ScrollPageDown
        | Action::ScrollToTop
        | Action::ScrollToBottom => {
            state.focused_pane().is_some()
                && !crate::ops::scrollback::focused_pane_on_alternate_screen(state)
        }
        Action::RestorePaneSize => state
            .focused_pane()
            .is_some_and(|id| crate::ops::session::can_restore_pane_size(state, id)),
        Action::ToggleInputLock => shared.is_some_and(|shared| {
            shared.clients.len() > 1 && !shared.read_only && shared.is_controller()
        }),
        Action::ToggleControlTakeover => shared.is_some_and(|shared| {
            !shared.read_only && shared.is_controller() && state.current().session_client.is_some()
        }),
        // A free lease can be taken even alone: the client that left it free may have gone.
        Action::RequestControl => shared.is_some_and(|shared| {
            (shared.clients.len() > 1 || shared.controller.is_none())
                && !shared.read_only
                && !shared.is_controller()
        }),
        Action::GrantControl => shared
            .is_some_and(|shared| shared.is_controller() && shared.has_pending_control_requests()),
        Action::ApplyProfile => crate::ops::profile::can_replace_session(state),
        Action::RenameSession | Action::KillSession | Action::RestartSession => {
            !state.current().is_guest_session()
        }
        Action::UpgradeSession => can_upgrade_attached_session(state),
        Action::UpdateRozi => crate::ops::update_check::update_offered_here(state),
        Action::RestartRozi => !crate::ops::self_update::in_progress(state),
        Action::ShowReleaseNotes => state.release_notes.is_some(),
        Action::OpenTutorial | Action::OpenPowerTutorial => state.current().session_attached,
        Action::ScreenshotPane => state.focused_pane().is_some(),
        Action::TogglePaneRecording => {
            crate::ops::recording::recording_command_target(state).is_some()
                && !crate::ops::recording::target_toggle_pending(state)
        }
        Action::MarkPaneRecording => crate::ops::recording::target_is_recording(state),
        Action::MarkUiRecording => crate::ops::ui_recording::is_recording(state),
        _ => true,
    }
}

pub(crate) fn can_upgrade_attached_session(state: &State) -> bool {
    state.current().session_attached
        && !state.is_ephemeral_session()
        && !state.current().is_guest_session()
        && state
            .current()
            .session_client
            .as_ref()
            .and_then(|client| client.server_version())
            .and_then(crate::session::discovery::release_order)
            == Some(crate::session::discovery::ReleaseOrder::Older)
}

/// Why `action` is disabled on the currently attached session, or `None` when the session supports
/// it (or no session is attached).
pub(crate) fn action_disabled_reason(action: Action, state: &State) -> Option<String> {
    if action == Action::MovePaneToSession {
        if state.focused_link().is_some() {
            return Some("go to the linked pane source to move it".into());
        }
        if state.current().is_guest_session() || state.current().is_read_only() {
            return Some("only the session owner can move a pane".into());
        }
        if state.current().remote_target.is_some() {
            return Some("choose the destination with pane move on the session host".into());
        }
    }
    if action == Action::OpenSharing {
        if let Some(reason) = crate::platform::user::session_sharing_unavailable() {
            return Some(reason.to_string());
        }
        if state.current().is_guest_session() {
            return Some("only the session owner can share it".to_string());
        }
        if state
            .current()
            .shared
            .as_ref()
            .is_some_and(|shared| shared.read_only)
            || state.current().reconnect_read_only
        {
            return Some("attached read-only".to_string());
        }
    }
    if action == Action::RequestControl
        && state
            .current()
            .shared
            .as_ref()
            .is_some_and(crate::state::SharedSessionState::is_editor)
    {
        return Some("needs the controller role".to_string());
    }
    action.disabled_reason_for_capabilities(
        state
            .current()
            .session_client
            .as_ref()
            .map(|client| client.capabilities()),
    )
}

/// Whether the command palette lists `action` right now. Stricter than [`command_available`]: a
/// row the focused pane cannot use is noise in the palette, but a bound key still runs and
/// explains why it cannot act.
pub(crate) fn palette_visible(action: Action, state: &State) -> bool {
    command_available(action, state)
        && match action {
            Action::OpenWorktrees => crate::ops::worktrees::repository_scope_ref(state).is_ok(),
            Action::PreviousSession => state.previous_session().is_some(),
            Action::SpatialBookmarks | Action::SpatialMinimap => {
                state.active_workspace_ref().spatial_canvas_visible()
            }
            Action::Jump(forward) => state.jump_target(forward).is_some(),
            Action::GoToLinkedSource => state.focused_link().is_some(),
            Action::OpenPorts => state.current().remote_target.is_some() || !state.ports.is_empty(),
            Action::PromoteToMaster => crate::ops::focus::can_promote_focused_to_master(state),
            Action::MinimizePane => focused_pane(state).is_some_and(|pane| pane.floating),
            Action::RestoreMinimized => state
                .active_workspace_ref()
                .panes
                .iter()
                .any(|pane| pane.minimized && !pane.closing),
            Action::ToggleMinimizeAll => state
                .active_workspace_ref()
                .panes
                .iter()
                .any(|pane| pane.floating && !pane.closing),
            Action::FocusNextBlockedPane => crate::ops::focus::next_blocked_pane(state).is_some(),
            Action::FocusNextAgentNeedingAttention => {
                crate::ops::agents::next_agent_needing_attention(state).is_some()
            }
            Action::ToggleFloat | Action::TogglePin | Action::ToggleFullscreen => {
                focused_pane(state).is_some()
            }
            Action::Focus(_) | Action::Move(_) | Action::Swap(_) => {
                directional_row_applies(action, state)
            }
            Action::FlipSplit => can_flip_focused_split(state),
            Action::SwitchWorkspace(index) => workspace_row_applies(state, index),
            Action::MoveToWorkspace(index) => {
                workspace_row_applies(state, index)
                    && focused_pane(state).is_some()
                    && state.can_take_workspace(index)
            }
            // A tool for working on rozi itself; F12 still opens it in any build.
            Action::ToggleDevtools => cfg!(debug_assertions),
            _ => true,
        }
}

/// Whether a directional action could do anything from the focused pane. It does not ask whether
/// this very direction leads anywhere, which would take the layout's geometry for every row: such a
/// row does nothing, like its key.
fn directional_row_applies(action: Action, state: &State) -> bool {
    let Some(focused) = focused_pane(state).filter(|pane| !pane.fullscreen) else {
        return false;
    };
    let workspace = state.active_workspace_ref();
    let has_neighbour = workspace
        .panes
        .iter()
        .any(|pane| pane.id != focused.id && !pane.closing && !pane.minimized);
    match action {
        Action::Focus(_) => has_neighbour,
        // A floating pane slides instead of trading places.
        Action::Swap(_) => has_neighbour || focused.floating,
        // A lone tile still has a canvas to move across in Spatial.
        Action::Move(_) => {
            has_neighbour
                || focused.floating
                || workspace.layout_kind == crate::layout::model::LayoutKind::Spatial
        }
        _ => true,
    }
}

/// Only Dwindle draws the stored split axes, and only a tile beside another has one to flip.
fn can_flip_focused_split(state: &State) -> bool {
    let workspace = state.active_workspace_ref();
    let tiled = workspace.active_tiled_ids_by_pane_order();
    workspace.layout_kind == crate::layout::model::LayoutKind::Dwindle
        && tiled.len() > 1
        && focused_pane(state).is_some_and(|pane| tiled.contains(&pane.id))
}

/// Whether the palette offers workspace `index` as somewhere to go: one in use, or the next empty
/// one. Two rows for each of the nine would bury every other match for "workspace" or "move".
fn workspace_row_applies(state: &State, index: usize) -> bool {
    let current = state.current();
    let in_use = |workspace: &crate::state::Workspace| {
        workspace.visible_count() > 0
            || workspace.window.is_some()
            || workspace
                .name
                .as_deref()
                .is_some_and(|name| !name.is_empty())
    };
    let next_empty = || {
        (0..current.workspaces.len())
            .find(|&slot| slot != current.active_workspace && !in_use(&current.workspaces[slot]))
    };
    index != current.active_workspace
        && current
            .workspaces
            .get(index)
            .is_some_and(|workspace| in_use(workspace) || next_empty() == Some(index))
}

/// The display chord for a built-in command's first current binding (e.g. `ctrl+a e`), read live
/// from the registry so `[keys]` overrides are honored. `None` when the command is unbound. Prefer
/// this over hardcoding keys in toasts/hints, since every binding is user-configurable.
pub(crate) fn command_prefix_chord(ctx: &Context<AppRoot>, id: &str) -> Option<String> {
    ctx.command_registry()
        .entries()
        .into_iter()
        .find(|entry| entry.id.as_str() == id)?
        .shortcuts
        .primary()
        .map(KeyBinding::label)
}

/// Every live shortcut of a command, as labels in binding order.
pub(crate) fn command_shortcut_labels(ctx: &Context<AppRoot>, id: &str) -> Vec<String> {
    ctx.command_registry()
        .entries()
        .into_iter()
        .find(|entry| entry.id.as_str() == id)
        .map(|entry| entry.shortcuts.iter().map(KeyBinding::label).collect())
        .unwrap_or_default()
}

/// Resolve a command's shortcuts, with a `[keys]` override replacing its defaults.
fn resolve_shortcuts(config: &Config, id: &str, defaults: &[&str]) -> KeyBindings {
    if let Some(bindings) = config.key_overrides.get(id) {
        KeyBindings::from_bindings(bindings.iter().cloned())
    } else {
        let expressions = binding_exprs(&config.input, id, defaults);
        let mut bindings = crate::config::resolve_all(&expressions, &config.input);
        bindings.extend(legacy_paste_binding(&config.input, id));
        if let Some(suggested) = config.extension_action_key_defaults.get(id) {
            for binding in suggested {
                if !bindings.contains(binding) {
                    bindings.push(binding.clone());
                }
            }
        }
        KeyBindings::from_bindings(bindings)
    }
}

fn builtin_keybinding_hint(config: &Config, id: &str, defaults: &[&str]) -> Option<Arc<str>> {
    let hints = builtin_keybinding_hint_parts(config, id, defaults);
    let mut unique = Vec::with_capacity(hints.len());
    for hint in hints {
        if !unique.contains(&hint) {
            unique.push(hint);
        }
    }
    (!unique.is_empty()).then(|| Arc::<str>::from(unique.join(" / ")))
}

fn builtin_default_keybinding_hint(config: &Config, id: &str) -> String {
    let Some(command) = BUILTIN_COMMANDS
        .iter()
        .find(|command| command.action.id() == Some(id))
    else {
        return String::new();
    };
    let mut hints = builtin_default_keybinding_hint_parts(config, id, command.default_keys);
    hints.dedup();
    hints.join(" / ")
}

fn named_command_default_hint(config: &Config, id: &str) -> String {
    let Some(steps) = config
        .commands
        .iter()
        .find(|command| command.id == id)
        .and_then(|command| command.default_key.as_deref())
    else {
        return String::new();
    };
    let prefix = config.input.prefix.canonical_lowercase();
    KeyBinding::from_str(&format!("{prefix} {EXTENSION_KEY_LEADER} {steps}"))
        .map(|binding| binding.label())
        .unwrap_or_default()
}

/// Return the live display alternatives for one built-in action. Defaults intentionally stay as
/// command key steps (`w`, `x`, …), granted extension suggestions use their literal binding, and
/// explicit overrides read the way they were written: a scheme entry as its command key, anything
/// else as the chord it resolves to.
fn builtin_keybinding_hint_parts(config: &Config, id: &str, defaults: &[&str]) -> Vec<String> {
    if let Some(spec) = config.key_sources.get(id) {
        let defaults = default_binding_exprs(&config.input, id).unwrap_or_default();
        let mut parts = Vec::new();
        for part in spec
            .expressions(&defaults)
            .iter()
            .flat_map(|expr| expr.display_parts(&config.input))
        {
            if !parts.contains(&part) {
                parts.push(part);
            }
        }
        parts
    } else if config.key_overrides.contains_key(id) {
        resolve_shortcuts(config, id, defaults)
            .iter()
            .map(KeyBinding::label)
            .collect()
    } else {
        builtin_default_keybinding_hint_parts(config, id, defaults)
    }
}

fn builtin_default_keybinding_hint_parts(
    config: &Config,
    id: &str,
    defaults: &[&str],
) -> Vec<String> {
    let mut hints: Vec<_> = defaults
        .iter()
        .filter_map(|key| KeyBinding::from_str(key).ok())
        .map(|binding| binding.label())
        .collect();
    if id == "paste" && config.input.frontend == crate::config::InputFrontend::MacosDesktop {
        hints.push(macos_paste_binding().label());
    }
    if let Some(key) = zoom_hint_binding(&config.input, id).flatten() {
        hints.push(key.label());
    }
    if let Some(key) = scroll_binding(id) {
        hints.push(key.label());
    }
    if let Some(suggested) = config.extension_action_key_defaults.get(id) {
        hints.extend(suggested.iter().map(KeyBinding::label));
    }
    hints
}

/// For each key step, build the leader-prefix chord (`<prefix> <key>`) and, when
/// `[input] modifier_shortcuts` is enabled (the default), the WM-modifier held chord
/// (`<modifier>-<key>`), skipping either that fails to parse (e.g. a key step that already carries
/// `ctrl-`/`shift-` composes fine with a modifier prefix, but a malformed default would simply be
/// dropped rather than panic).
///
/// The modifier mirror is an all-or-nothing layer controlled by `modifier_shortcuts`: with it off,
/// only leader chords are emitted so held `Alt`/`Super` chords reach the focused pane instead. A
/// user who wants to drop the mirror for one specific command uses a `[keys]` override instead.
fn default_shortcuts_for<S: AsRef<str>>(config: &Config, keys: &[S]) -> Vec<KeyBinding> {
    keys.iter()
        .flat_map(|key| crate::config::scheme_shortcuts(&config.input, key.as_ref()))
        .collect()
}

/// Every core-owned default as a source expression: built-in actions, direct paste, and the
/// generated workspace commands. Extension suggestions resolve against all of them (through
/// [`crate::config::hard_claims`]), so a generated command cannot be shadowed merely because it is
/// not a static [`BuiltinCommand`]. Prefix forwarding is not an expression, since both of its steps
/// are the prefix itself; see [`prefix_forward_chord`].
pub(crate) fn core_default_exprs(
    input: &crate::config::InputConfig,
) -> Vec<(String, crate::config::BindingExpr)> {
    use crate::config::BindingExpr;
    let scheme = |key: &str| KeyBinding::from_str(key).ok().map(BindingExpr::Scheme);
    let mut exprs = BUILTIN_COMMANDS
        .iter()
        .filter_map(|command| Some((command.action.id()?, command.default_keys)))
        .flat_map(|(id, keys)| {
            binding_exprs(input, id, keys)
                .into_iter()
                .map(move |expr| (id.to_string(), expr))
        })
        .collect::<Vec<_>>();
    exprs.extend(
        legacy_paste_binding(input, "paste")
            .map(|binding| ("paste".to_string(), BindingExpr::Literal(binding))),
    );
    for index in 0..9 {
        let digit = WORKSPACE_DIGITS[index];
        let symbol = WORKSPACE_SHIFT_SYMBOLS[index];
        for (kind, keys) in [
            ("switch", vec![digit.to_string()]),
            ("move", vec![symbol.to_string(), format!("shift-{digit}")]),
            (
                "relocate",
                vec![format!("ctrl-{symbol}"), format!("ctrl-shift-{digit}")],
            ),
        ] {
            let id = format!("workspace.{kind}.{}", index + 1);
            exprs.extend(
                keys.iter()
                    .filter_map(|key| scheme(key).map(|expr| (id.clone(), expr))),
            );
        }
    }
    exprs
}

/// `Prefix Prefix`, which sends the prefix itself to the pane.
pub(crate) fn prefix_forward_chord(input: &crate::config::InputConfig) -> Option<KeyBinding> {
    let prefix = input.prefix.canonical_lowercase();
    KeyBinding::from_str(&format!("{prefix} {prefix}")).ok()
}

pub(crate) fn default_shortcuts_for_action(
    input: &crate::config::InputConfig,
    id: &str,
) -> Option<Vec<KeyBinding>> {
    default_binding_exprs(input, id).map(|exprs| crate::config::resolve_all(&exprs, input))
}

/// A built-in action's source defaults. `None` for ids that are not built-in actions.
pub(crate) fn default_binding_exprs(
    input: &crate::config::InputConfig,
    id: &str,
) -> Option<Vec<crate::config::BindingExpr>> {
    BUILTIN_COMMANDS
        .iter()
        .find(|command| command.action.id() == Some(id))
        .map(|command| binding_exprs(input, id, command.default_keys))
}

fn binding_exprs(
    input: &crate::config::InputConfig,
    id: &str,
    steps: &[&str],
) -> Vec<crate::config::BindingExpr> {
    use crate::config::{BindingExpr, InputFrontend};

    if let Some(keys) = zoom_bindings(input, id) {
        return keys.into_iter().map(BindingExpr::Literal).collect();
    }
    if let Some(key) = scroll_binding(id) {
        return vec![BindingExpr::Literal(key)];
    }
    let steps = steps
        .iter()
        .filter_map(|step| KeyBinding::from_str(step).ok())
        .filter(|step| step.step_count() == 1);
    if id == "paste" && input.frontend == InputFrontend::MacosDesktop {
        steps
            .map(BindingExpr::Prefix)
            .chain(std::iter::once(BindingExpr::Literal(macos_paste_binding())))
            .collect()
    } else {
        steps.map(BindingExpr::Scheme).collect()
    }
}

/// Scrollback paging uses the direct chords most terminals reserve for it, with no prefix.
fn scroll_binding(id: &str) -> Option<KeyBinding> {
    let key = match id {
        "scroll-page-up" => "shift-pageup",
        "scroll-page-down" => "shift-pagedown",
        _ => return None,
    };
    Some(KeyBinding::from_str(key).expect("scroll shortcut parses"))
}

fn zoom_hint_binding(input: &crate::config::InputConfig, id: &str) -> Option<Option<KeyBinding>> {
    use crate::config::{InputFrontend, WmModifier};

    let mac_using_super = input.frontend == InputFrontend::MacosDesktop
        && input.modifier_shortcuts
        && input.modifier == WmModifier::Super;
    let key = match (input.frontend, id) {
        (InputFrontend::Terminal, "zoom-in" | "zoom-out" | "zoom-reset") => return Some(None),
        (InputFrontend::Desktop, "zoom-in") => "ctrl-plus",
        (InputFrontend::Desktop, "zoom-out") => "ctrl-minus",
        (InputFrontend::Desktop, "zoom-reset") => "ctrl-0",
        (InputFrontend::MacosDesktop, "zoom-in") => "super-plus",
        (InputFrontend::MacosDesktop, "zoom-out") if mac_using_super => return Some(None),
        (InputFrontend::MacosDesktop, "zoom-out") => "super-minus",
        (InputFrontend::MacosDesktop, "zoom-reset") => "super-0",
        _ => return None,
    };
    Some(Some(
        KeyBinding::from_str(key).expect("native zoom shortcut parses"),
    ))
}

fn zoom_bindings(input: &crate::config::InputConfig, id: &str) -> Option<Vec<KeyBinding>> {
    use crate::config::{InputFrontend, WmModifier};

    let mac_using_super = input.frontend == InputFrontend::MacosDesktop
        && input.modifier_shortcuts
        && input.modifier == WmModifier::Super;
    let keys: &[&str] = match (input.frontend, id) {
        (InputFrontend::Terminal, "zoom-in" | "zoom-out" | "zoom-reset") => &[],
        (InputFrontend::Desktop, "zoom-in") => {
            &["ctrl-=", "ctrl-plus", "ctrl-shift-=", "ctrl-shift-plus"]
        }
        (InputFrontend::Desktop, "zoom-out") => &["ctrl-minus"],
        (InputFrontend::Desktop, "zoom-reset") => &["ctrl-0"],
        (InputFrontend::MacosDesktop, "zoom-in") if mac_using_super => {
            &["super-plus", "super-shift-=", "super-shift-plus"]
        }
        (InputFrontend::MacosDesktop, "zoom-out") if mac_using_super => &[],
        (InputFrontend::MacosDesktop, "zoom-in") => {
            &["super-=", "super-plus", "super-shift-=", "super-shift-plus"]
        }
        (InputFrontend::MacosDesktop, "zoom-out") => &["super-minus"],
        (InputFrontend::MacosDesktop, "zoom-reset") => &["super-0"],
        _ => return None,
    };
    Some(
        keys.iter()
            .map(|key| KeyBinding::from_str(key).expect("native zoom shortcut parses"))
            .collect(),
    )
}

fn macos_paste_binding() -> KeyBinding {
    KeyBinding::from_str("super-v").expect("paste shortcut parses")
}

/// The extra terminal-style direct binding is present only without a `[keys]` paste entry.
pub(crate) fn legacy_paste_binding(
    input: &crate::config::InputConfig,
    id: &str,
) -> Option<KeyBinding> {
    (id == "paste" && input.frontend != crate::config::InputFrontend::MacosDesktop)
        .then(|| KeyBinding::from_str("ctrl-v").expect("paste shortcut parses"))
}

/// Resolve a command's live display label, reflecting current state for toggle actions (e.g.
/// "Disable floating" vs "Enable floating") and the active layout for `ToggleLayout`.
pub(crate) fn resolved_label(action: Action, base_label: &str, state: &State) -> String {
    let workspace = |index: usize| {
        let name = state
            .current()
            .workspaces
            .get(index)
            .and_then(|workspace| workspace.name.as_deref());
        crate::view::vocabulary::workspace_slot(index, name)
    };
    match action {
        Action::SwitchWorkspace(index) => {
            return format!("Switch to workspace {}", workspace(index));
        }
        Action::MoveToWorkspace(index) => {
            return format!("Move pane to workspace {}", workspace(index));
        }
        _ => {}
    }
    if let Some(text) = toggle_command_label(action, state) {
        return text;
    }
    if action == Action::ToggleLayout {
        let layout = state.active_workspace_ref().layout_kind.label();
        return format!("Switch layout (current: {layout})");
    }
    if action == Action::UpdateRozi {
        // A running update is what the command brings back, so it names that run's release.
        let release = state
            .self_update
            .run
            .as_ref()
            .map(crate::state::SelfUpdateRun::release)
            .or(state.available_update.as_ref().map(|update| &update.latest));
        if let Some(release) = release {
            return format!("Update rozi to v{release}");
        }
    }
    if action == Action::ShowReleaseNotes
        && let Some(notes) = state.release_notes.as_ref()
    {
        return format!("What's new in rozi v{}", notes.release(0).version);
    }
    if action == Action::RenameSession {
        // An ephemeral (or not-yet-attached) session carries no user-facing name, so this command
        // *names* it for the first time (turning it durable) rather than renaming an existing name.
        let named = state.current().session_attached && !state.is_ephemeral_session();
        return if named {
            "Rename session"
        } else {
            "Name session"
        }
        .to_string();
    }
    base_label.to_string()
}

fn show_hide_label(noun: &str, shown: bool) -> String {
    format!("{} {noun}", if shown { "Hide" } else { "Show" })
}

fn toggle_command_label(action: Action, state: &State) -> Option<String> {
    Some(match action {
        Action::TogglePaneRecording => if crate::ops::recording::target_is_recording(state) {
            "Stop pane recording"
        } else {
            "Start pane recording"
        }
        .to_string(),
        Action::ToggleUiRecording => if crate::ops::ui_recording::is_recording(state) {
            "Stop UI recording"
        } else {
            "Start UI recording"
        }
        .to_string(),
        Action::ToggleFloat => {
            let enabled = focused_pane(state).is_some_and(|pane| pane.floating);
            enable_disable_label("floating", enabled)
        }
        Action::TogglePin => if focused_pane(state).is_some_and(|pane| pane.pinned) {
            "Unpin pane"
        } else {
            "Pin pane"
        }
        .to_string(),
        Action::ToggleFullscreen => {
            let enabled = focused_pane(state).is_some_and(|pane| pane.fullscreen);
            enable_disable_label("fullscreen", enabled)
        }
        Action::TogglePaneSynchronization => {
            let enabled = state.active_workspace_ref().synchronized;
            enable_disable_label("pane synchronization", enabled)
        }
        Action::ToggleTitles => enable_disable_label("titlebar", state.config.pane.show_titles),
        Action::ToggleWorkbar => enable_disable_label("workbar", state.config.pane.show_workbar),
        Action::ToggleWorkbarGap => {
            enable_disable_label("workbar gap", state.config.pane.workbar_gap)
        }
        Action::ToggleWorkbarBackground => {
            enable_disable_label("workbar background", state.config.pane.workbar_background)
        }
        Action::ToggleWorkbarPosition => {
            let edge = if state.config.pane.workbar_at_bottom {
                "top"
            } else {
                "bottom"
            };
            format!("Move workbar to {edge}")
        }
        Action::ToggleWorkbarPowerline => {
            enable_disable_label("workbar powerline", state.config.pane.workbar_powerline)
        }
        // Ranking for the query "sidebar" comes from the exact `sidebar` palette alias, not from the
        // label, so this stays parallel with every other toggle instead of leading with the noun.
        Action::ToggleSidebar => show_hide_label("sidebar", state.sidebar_shown()),
        Action::ToggleLeftSidebar => show_hide_label("left sidebar", state.sidebar.shown[0]),
        Action::ToggleRightSidebar => show_hide_label("right sidebar", state.sidebar.shown[1]),
        Action::ToggleSidebarGap => enable_disable_label("sidebar gap", state.config.sidebar.gap),
        Action::ToggleSidebarBackground => {
            enable_disable_label("sidebar background", state.config.sidebar.background)
        }
        Action::ToggleSidebarBackgroundFollowsCanvas => enable_disable_label(
            "sidebar background follows canvas",
            state.config.sidebar.background_follows_canvas,
        ),
        Action::CycleSidebarTabStyle => {
            format!(
                "Sidebar tab style: {}",
                cap_style_label(state.config.sidebar.tab_style)
            )
        }
        Action::ToggleAnimations => {
            enable_disable_label("animations", state.config.animations.enabled)
        }
        Action::ToggleNerdIcons => enable_disable_label("nerd icons", state.config.nerd_icons),
        Action::ToggleDoNotDisturb => enable_disable_label("do not disturb", state.do_not_disturb),
        Action::ToggleInputLock => enable_disable_label(
            "input lock",
            state
                .current()
                .shared
                .as_ref()
                .is_some_and(|shared| shared.input_locked),
        ),
        Action::RequestControl => {
            let takeover = state
                .current()
                .shared
                .as_ref()
                .is_some_and(crate::state::SharedSessionState::takes_control_outright);
            if takeover {
                "Take layout control".to_string()
            } else {
                "Request layout control".to_string()
            }
        }
        Action::ToggleControlTakeover => enable_disable_label(
            "immediate control takeover",
            state
                .current()
                .shared
                .as_ref()
                .is_some_and(|shared| shared.allow_takeover),
        ),
        Action::ToggleFocusOnHover => {
            enable_disable_label("focus on hover", state.config.pane.focus_on_hover)
        }
        Action::ToggleHighlightFocusedBackground => enable_disable_label(
            "focused pane background",
            state.config.pane.highlight_focused_background,
        ),
        Action::ToggleHighlightFocusedBorder => enable_disable_label(
            "focused pane border",
            state.config.pane.highlight_focused_border,
        ),
        Action::ToggleHighlightFocusedTitlebar => enable_disable_label(
            "focused pane titlebar",
            state.config.pane.highlight_focused_titlebar,
        ),
        Action::ToggleAgentNames => {
            enable_disable_label("agent names in titles", state.config.pane.show_agent_names)
        }
        Action::CycleBorderMode => {
            format!("Border mode: {}", state.config.pane.border_mode.label())
        }
        Action::CycleAlertBorder => {
            format!(
                "Alert border: {}",
                state.config.pane.alert_border.status_label(
                    state.config.animations.enabled,
                    state.config.animations.focus_chrome,
                )
            )
        }
        Action::CycleWorkbarAlert => {
            format!(
                "Workspace tab alert: {}",
                state.config.workbar.alert.mode.status_label(
                    state.config.animations.enabled,
                    state.config.animations.focus_chrome,
                )
            )
        }
        Action::CycleWorkbarAlertPaint => {
            format!(
                "Workspace tab alert paint: {}",
                state.config.workbar.alert.paint.label()
            )
        }
        Action::ToggleBackgroundFollowsTerminal => enable_disable_label(
            "background follows terminal",
            state.config.pane.background_follows_terminal,
        ),
        Action::CycleBorderStyle => {
            format!("Border style: {}", state.config.pane.border_style.label())
        }
        Action::CycleFloatBorderStyle => {
            format!(
                "Floating border style: {}",
                state.config.pane.float_border_style.label()
            )
        }
        Action::CycleScratchBorderStyle => {
            format!(
                "Scratchpad border style: {}",
                state.config.pane.scratch_border_style.label()
            )
        }
        Action::CycleFullscreenBorderStyle => {
            format!(
                "Fullscreen border style: {}",
                state.config.pane.fullscreen_border_style.label()
            )
        }
        Action::CyclePickerBorderStyle => {
            format!(
                "Picker border style: {}",
                state.config.pane.picker_border_style.label()
            )
        }
        Action::TogglePickerTabBackground => {
            enable_disable_label("picker tab strip", state.config.pane.picker_tab_background)
        }
        Action::CyclePickerTabStyle => {
            format!(
                "Picker tab style: {}",
                cap_style_label(state.config.pane.picker_tab_style)
            )
        }
        Action::CyclePickerSelectionStyle => {
            format!(
                "Picker selection style: {}",
                cap_style_label(state.config.pane.picker_selection_style)
            )
        }
        Action::CycleTitlebar => {
            format!("Titlebar layout: {}", state.config.pane.titlebar.label())
        }
        Action::CycleTitleStyle => {
            format!(
                "Titlebar style: {}",
                cap_style_label(state.config.pane.title_style)
            )
        }
        Action::CycleWorkbarBadgeStyle => {
            format!(
                "Workbar badge style: {}",
                cap_style_label(state.config.pane.workbar_badge_style)
            )
        }
        Action::CycleWorkbarTabStyle => {
            format!(
                "Workbar tab style: {}",
                cap_style_label(state.config.pane.workbar_tab_style)
            )
        }
        Action::CycleWorkbarStyle => {
            format!(
                "Workbar style: {}",
                cap_style_label(state.config.pane.workbar_style)
            )
        }
        Action::ToggleScratchpad => enable_disable_label("scratchpad", state.scratch_visible),
        Action::ToggleHelp => return None,
        Action::TogglePalette => enable_disable_label("command palette", state.show_palette),
        _ => return None,
    })
}

fn enable_disable_label(feature: &str, enabled: bool) -> String {
    if enabled {
        format!("Disable {feature}")
    } else {
        format!("Enable {feature}")
    }
}

fn focused_pane(state: &State) -> Option<&Pane> {
    let id = state.focused_pane()?;
    let workspace = state.active_workspace_ref();
    workspace
        .panes
        .iter()
        .find(|pane| pane.id == id && !pane.closing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::FloatRect;

    /// Whether the palette lists `id` before the user types anything.
    fn is_palette_eligible(id: &str) -> bool {
        palette_listing(id) == PaletteListing::Listed
    }
    use tui_lipan::core::event::{KeyCode, KeyEvent, KeyMods};

    fn plain(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyMods::NONE)
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(
            KeyCode::Char(ch),
            KeyMods {
                ctrl: true,
                ..KeyMods::NONE
            },
        )
    }

    fn shift(ch: char) -> KeyEvent {
        KeyEvent::new(
            KeyCode::Char(ch),
            KeyMods {
                shift: true,
                ..KeyMods::NONE
            },
        )
    }

    fn alt_shift(ch: char) -> KeyEvent {
        KeyEvent::new(
            KeyCode::Char(ch),
            KeyMods {
                alt: true,
                shift: true,
                ..KeyMods::NONE
            },
        )
    }

    /// The extension chord space is a promise, not a coincidence: if a built-in ever claims this
    /// key, every extension's suggested chord loses to it at once.
    #[test]
    fn the_extension_leader_key_is_never_claimed_by_a_builtin() {
        let input = crate::config::InputConfig::default();
        let reserved = format!(
            "{} {EXTENSION_KEY_LEADER}",
            input.prefix.canonical_lowercase()
        );
        for (id, binding) in core_default_exprs(&input)
            .into_iter()
            .flat_map(|(id, expr)| {
                expr.resolve(&input)
                    .into_iter()
                    .map(move |b| (id.clone(), b))
            })
        {
            let canonical = binding.canonical_lowercase();
            assert!(
                canonical != reserved && !canonical.starts_with(&format!("{reserved} ")),
                "`{id}` claims the extension chord space with `{canonical}`"
            );
        }
    }

    #[test]
    fn alert_border_dynamic_label_matches_the_appearance_static_fallback() {
        let mut state = State::new(Config::default(), Theme::default());
        state.config.animations.enabled = false;
        assert_eq!(
            toggle_command_label(Action::CycleAlertBorder, &state).as_deref(),
            Some("Alert border: Pulse (animations off)")
        );
        state.config.animations.enabled = true;
        state.config.animations.focus_chrome = false;
        assert_eq!(
            toggle_command_label(Action::CycleAlertBorder, &state).as_deref(),
            Some("Alert border: Pulse (static)")
        );
    }

    #[test]
    fn modifier_shortcuts_toggle_controls_the_alt_mirror() {
        let has_alt = |shortcuts: &[KeyBinding], code: KeyCode| {
            shortcuts
                .iter()
                .any(|binding| binding.matches_sequence(&[KeyEvent::new(code, KeyMods::ALT)]))
        };
        let code_for = |key: &str| match key {
            "tab" => KeyCode::Tab,
            "enter" => KeyCode::Enter,
            other => KeyCode::Char(other.chars().next().unwrap()),
        };

        // Enabled by default: every default key mirrors onto its Alt chord, with no per-key
        // carve-outs - keys that once had exceptions (Tab, detach `d`, paste `v`, spawn `enter`)
        // all mirror now.
        let config = Config::default();
        assert!(config.input.modifier_shortcuts);
        for key in ["c", "d", "v", "tab", "enter", "w"] {
            let shortcuts = default_shortcuts_for(&config, &[key]);
            assert!(
                has_alt(&shortcuts, code_for(key)),
                "expected an Alt mirror for `{key}` when modifier_shortcuts is on: {shortcuts:?}"
            );
        }
        // The mirror sits beside the leader chord, never in place of it.
        let shortcuts = default_shortcuts_for(&config, &["c"]);
        assert!(
            shortcuts
                .iter()
                .any(|binding| binding.matches_sequence(&[ctrl('a'), plain('c')])),
            "expected a ctrl-a c leader chord in {shortcuts:?}"
        );

        // Disabled: only leader chords remain, no Alt mirror anywhere.
        let mut prefix_only = Config::default();
        prefix_only.input.modifier_shortcuts = false;
        let shortcuts = default_shortcuts_for(&prefix_only, &["c"]);
        assert!(
            shortcuts
                .iter()
                .any(|binding| binding.matches_sequence(&[ctrl('a'), plain('c')])),
            "leader chord must remain when modifier_shortcuts is off: {shortcuts:?}"
        );
        assert!(
            !has_alt(&shortcuts, KeyCode::Char('c')),
            "no Alt mirror when modifier_shortcuts is off: {shortcuts:?}"
        );
    }

    #[test]
    fn no_two_builtin_commands_share_a_default_key() {
        use std::collections::HashMap;
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for command in BUILTIN_COMMANDS {
            let id = command
                .action
                .id()
                .expect("every builtin command has a stable id");
            for key in command.default_keys {
                if let Some(previous) = seen.insert(key, id) {
                    panic!("default key `{key}` is bound to both `{previous}` and `{id}`");
                }
            }
        }
    }

    #[test]
    fn builtin_defaults_do_not_pair_single_keys_with_shifted_variants() {
        fn single_char_key(key: &str) -> Option<char> {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => Some(ch),
                _ => None,
            }
        }

        for command in BUILTIN_COMMANDS {
            let id = command
                .action
                .id()
                .expect("every builtin command has a stable id");
            for &key in command.default_keys {
                let Some(base_key) = key.strip_prefix("shift-").and_then(single_char_key) else {
                    continue;
                };
                assert!(
                    !command
                        .default_keys
                        .iter()
                        .copied()
                        .filter_map(single_char_key)
                        .any(|candidate| candidate == base_key),
                    "builtin `{id}` defaults both `{base_key}` and `shift-{base_key}`"
                );
            }
        }
    }

    /// `m` cycles layouts and its shifted sibling opens the picker, so the two layout commands
    /// share one key rather than the cycle owning both spellings.
    #[test]
    fn layout_cycle_and_picker_split_the_m_key() {
        let config = Config::default();
        let keys_for = |id: &str| {
            BUILTIN_COMMANDS
                .iter()
                .find(|command| command.action.id() == Some(id))
                .expect("layout command is registered")
                .default_keys
        };

        assert_eq!(keys_for("toggle-layout"), &["m"]);
        assert_eq!(keys_for("choose-layout"), &["shift-m"]);
        assert!(!is_palette_eligible("toggle-layout"));
        assert!(is_palette_eligible("choose-layout"));

        // The picker key follows the `[input]` scheme like any other: leader chord plus mirror.
        let picker = default_shortcuts_for(&config, keys_for("choose-layout"));
        assert!(
            picker
                .iter()
                .any(|binding| binding.matches_sequence(&[ctrl('a'), shift('m')])),
            "expected a ctrl-a shift-m leader chord in {picker:?}"
        );
        assert!(
            picker
                .iter()
                .any(|binding| binding.matches_sequence(&[alt_shift('m')])),
            "expected an alt-shift-m modifier mirror in {picker:?}"
        );
    }

    #[test]
    fn key_override_replaces_defaults_verbatim() {
        let mut config = Config::default();
        config.key_overrides.insert(
            "spawn".to_string(),
            vec![KeyBinding::from_str("ctrl-b c").unwrap()],
        );

        let shortcuts = resolve_shortcuts(&config, "spawn", &["enter"]);
        assert_eq!(shortcuts.len(), 1);
        assert!(
            shortcuts
                .primary()
                .unwrap()
                .matches_sequence(&[ctrl('b'), plain('c')])
        );
    }

    #[test]
    fn paste_accepts_ctrl_v_unless_explicitly_overridden() {
        let mut config = Config::default();
        let shortcuts = resolve_shortcuts(&config, "paste", &["v"]);
        assert!(
            shortcuts
                .iter()
                .any(|binding| binding.matches_sequence(&[ctrl('v')]))
        );

        config.key_overrides.insert(
            "paste".to_string(),
            vec![KeyBinding::from_str("ctrl-shift-v").unwrap()],
        );
        let shortcuts = resolve_shortcuts(&config, "paste", &["v"]);
        assert!(
            !shortcuts
                .iter()
                .any(|binding| binding.matches_sequence(&[ctrl('v')]))
        );
    }

    #[test]
    fn native_zoom_defaults_preserve_split_and_pane_shortcuts() {
        use crate::config::InputFrontend;
        use tui_lipan::{KeyCode, KeyEvent, KeyMods};

        let mut config = Config::default();
        for (frontend, main_mods) in [
            (InputFrontend::Desktop, KeyMods::CTRL),
            (
                InputFrontend::MacosDesktop,
                KeyMods {
                    super_key: true,
                    ..KeyMods::NONE
                },
            ),
        ] {
            config.input.frontend = frontend;
            let zoom_in = resolve_shortcuts(&config, "zoom-in", &[]);
            for (ch, shift) in [('=', false), ('+', false), ('+', true), ('=', true)] {
                let key = KeyEvent::new(KeyCode::Char(ch), KeyMods { shift, ..main_mods });
                assert!(
                    zoom_in
                        .iter()
                        .any(|binding| binding.matches_sequence(&[key])),
                    "{key:?}"
                );
            }
            let zoom_out = resolve_shortcuts(&config, "zoom-out", &[]);
            let minus = KeyEvent::new(KeyCode::Char('-'), main_mods);
            assert!(
                zoom_out
                    .iter()
                    .any(|binding| binding.matches_sequence(&[minus]))
            );
            let undo = KeyEvent::new(KeyCode::Char('_'), KeyMods::CTRL);
            assert!(
                !zoom_out
                    .iter()
                    .any(|binding| binding.matches_sequence(&[undo]))
            );
            let shrink_split = resolve_shortcuts(&config, "shrink-split", &["-"]);
            assert!(
                !shrink_split
                    .iter()
                    .any(|binding| binding.matches_sequence(&[minus]))
            );
        }
        config
            .key_overrides
            .insert("zoom-in".to_string(), Vec::new());
        assert!(resolve_shortcuts(&config, "zoom-in", &[]).is_empty());
        config.input.frontend = InputFrontend::Terminal;
        assert!(resolve_shortcuts(&config, "zoom-reset", &[]).is_empty());
    }

    #[test]
    fn empty_override_unbinds_a_default() {
        let mut config = Config::default();
        config
            .key_overrides
            .insert("scratchpad".to_string(), Vec::new());

        let shortcuts = resolve_shortcuts(&config, "scratchpad", &["`"]);
        assert!(shortcuts.is_empty());
    }

    #[test]
    fn granted_extension_binding_uses_normal_builtin_dispatch() {
        let mut config = Config::default();
        config.extension_action_key_defaults.insert(
            "smart-focus-left".to_string(),
            vec![KeyBinding::from_str("ctrl-h").unwrap()],
        );
        let shortcuts = resolve_shortcuts(&config, "smart-focus-left", &[]);
        assert!(
            shortcuts
                .iter()
                .any(|binding| binding.matches_sequence(&[ctrl('h')]))
        );

        config.key_overrides.insert(
            "smart-focus-left".to_string(),
            vec![KeyBinding::from_str("ctrl-b h").unwrap()],
        );
        let overridden = resolve_shortcuts(&config, "smart-focus-left", &[]);
        assert_eq!(overridden.len(), 1);
        assert!(
            !overridden
                .iter()
                .any(|binding| binding.matches_sequence(&[ctrl('h')]))
        );
    }

    #[test]
    fn workspace_relocate_covers_both_terminal_encodings_of_ctrl_shift_digit() {
        let config = Config::default();
        let shortcuts = default_shortcuts_for(&config, &["ctrl-#", "ctrl-shift-3"]);

        // Some terminals report Ctrl+Shift+3 as the shifted symbol with only ctrl set…
        assert!(shortcuts.iter().any(|binding| binding.matches_sequence(&[
            ctrl('a'),
            KeyEvent::new(
                KeyCode::Char('#'),
                KeyMods {
                    ctrl: true,
                    ..KeyMods::NONE
                }
            )
        ])));
        // …and others as the base digit with both ctrl and shift set.
        assert!(shortcuts.iter().any(|binding| binding.matches_sequence(&[
            ctrl('a'),
            KeyEvent::new(
                KeyCode::Char('3'),
                KeyMods {
                    ctrl: true,
                    shift: true,
                    ..KeyMods::NONE
                }
            )
        ])));
    }

    #[test]
    fn commands_active_is_false_during_resize_mode_and_overlays() {
        let config = Config::default();
        let mut state = State::new(config, tui_lipan::Theme::default());
        assert!(commands_active(&state));

        state.mode = Mode::Resize;
        assert!(!commands_active(&state));
        state.mode = Mode::Normal;

        state.show_palette = true;
        assert!(!commands_active(&state));
        state.show_palette = false;

        state.show_settings = true;
        assert!(!commands_active(&state));
    }

    #[test]
    fn is_palette_eligible_excludes_workspace_and_frequent_single_key_actions() {
        assert!(is_palette_eligible("spawn"));
        assert!(is_palette_eligible("close"));
        assert!(is_palette_eligible("toggle-float"));
        assert!(!is_palette_eligible("toggle-layout"));
        assert!(is_palette_eligible("rename-pane"));
        assert!(is_palette_eligible("save-profile"));

        assert!(!is_palette_eligible("cycle-focus-next"));
        assert!(!is_palette_eligible("cycle-focus-prev"));
        assert!(!is_palette_eligible("command-palette"));

        assert!(!is_palette_eligible("app.quit"));
        assert!(!is_palette_eligible("app.focus-next"));
        assert!(!is_palette_eligible("app.focus-prev"));
        assert!(!is_palette_eligible("app.dismiss-overlay"));
        assert!(!is_palette_eligible("app.toggle-devtools"));
    }

    #[test]
    fn large_families_answer_a_query_without_filling_the_list() {
        for id in [
            "focus-left",
            "move-up",
            "swap-right",
            "flip-split",
            "workspace.switch.1",
            "workspace.move.9",
        ] {
            assert_eq!(palette_listing(id), PaletteListing::SearchOnly, "{id}");
        }
        for id in [
            "focus-left-no-wrap",
            "smart-focus-left",
            "toggle-layout",
            "grow-split",
            "scroll-to-top",
            "power-tutorial",
            "choose-theme",
            "workspace.relocate.1",
            "rozi.forward-prefix",
            "app.quit",
        ] {
            assert_eq!(palette_listing(id), PaletteListing::Hidden, "{id}");
        }
    }

    #[test]
    fn directional_rows_appear_only_where_the_focused_pane_has_somewhere_to_go() {
        use crate::layout::model::{Direction::Left, LayoutKind};

        let offered = |state: &State| {
            [Action::Focus(Left), Action::Swap(Left), Action::Move(Left)]
                .map(|action| palette_visible(action, state))
        };
        let mut state = State::new(Config::default(), Theme::default());
        state.active_workspace_mut().panes.clear();
        state
            .active_workspace_mut()
            .panes
            .push(Pane::new(1, 100, FloatRect::default()));
        state.set_focused_pane(Some(1));
        assert_eq!(offered(&state), [false, false, false]);
        assert!(!palette_visible(Action::FlipSplit, &state));

        state.active_workspace_mut().layout_kind = LayoutKind::Spatial;
        assert_eq!(offered(&state), [false, false, true]);
        state.active_workspace_mut().layout_kind = LayoutKind::Dwindle;

        state.active_workspace_mut().panes[0].floating = true;
        assert_eq!(offered(&state), [false, true, true]);
        state.active_workspace_mut().panes[0].floating = false;

        state
            .active_workspace_mut()
            .panes
            .push(Pane::new(2, 100, FloatRect::default()));
        assert_eq!(offered(&state), [true, true, true]);
        assert!(palette_visible(Action::FlipSplit, &state));

        state.active_workspace_mut().panes[0].fullscreen = true;
        assert_eq!(offered(&state), [false, false, false]);
    }

    #[test]
    fn workspace_rows_leave_out_the_current_one_and_places_a_pane_cannot_go() {
        let mut state = State::new(Config::default(), Theme::default());
        state.active_workspace_mut().panes.clear();
        assert!(!palette_visible(Action::SwitchWorkspace(0), &state));
        assert!(palette_visible(Action::SwitchWorkspace(1), &state));
        assert!(
            !palette_visible(Action::MoveToWorkspace(1), &state),
            "no pane"
        );

        for index in [0, 1] {
            state.current_mut().workspaces[index].panes.push(Pane::new(
                index as u32 + 1,
                100,
                FloatRect::default(),
            ));
        }
        state.set_focused_pane(Some(1));
        assert!(!palette_visible(Action::MoveToWorkspace(0), &state));
        assert!(palette_visible(Action::MoveToWorkspace(1), &state));

        // Another desktop window shows it: switching brings that window forward, but this one
        // cannot put a pane there.
        state.current_mut().workspaces[1].window = Some(7);
        assert!(palette_visible(Action::SwitchWorkspace(1), &state));
        assert!(!palette_visible(Action::MoveToWorkspace(1), &state));

        state.scratch_visible = true;
        assert!(!palette_visible(Action::SwitchWorkspace(2), &state));
    }

    #[test]
    fn workspace_rows_stop_at_the_next_empty_one() {
        let offered = |state: &State| -> Vec<usize> {
            (0..state.current().workspaces.len())
                .filter(|&index| palette_visible(Action::SwitchWorkspace(index), state))
                .collect()
        };
        let mut state = State::new(Config::default(), Theme::default());
        assert_eq!(
            offered(&state),
            [1],
            "a fresh session still has somewhere to go"
        );

        // A name or a pane puts a workspace in use, and the gap before them is the next empty one.
        state.current_mut().workspaces[4].name = Some("api".to_string());
        state.current_mut().workspaces[6]
            .panes
            .push(Pane::new(9, 100, FloatRect::default()));
        assert_eq!(offered(&state), [1, 4, 6]);

        // A pane on its way out no longer counts.
        state.current_mut().workspaces[6].panes[0].closing = true;
        assert_eq!(offered(&state), [1, 4]);
    }

    /// Leaving the client is one action reached by both `q` and the tmux `d`.
    #[test]
    fn leaving_the_client_is_one_action_with_both_keys_bound() {
        assert!(is_palette_eligible("quit"));
        let quit = BUILTIN_COMMANDS
            .iter()
            .find(|command| command.action == Action::Quit)
            .expect("quit is registered");
        assert_eq!(quit.default_keys, &["q", "d"]);
        assert_eq!(Action::from_id("detach"), None);
    }

    #[test]
    fn preferences_are_grouped_behind_settings() {
        assert!(is_palette_eligible("settings"));
        assert!(!is_palette_eligible("change-appearance"));
        assert!(!is_palette_eligible("alerts"));
        assert!(!is_palette_eligible("toggle-focus-on-hover"));
        assert!(!is_palette_eligible("choose-theme"));
        assert!(!is_palette_eligible("toggle-titles"));
        assert!(!is_palette_eligible("toggle-workbar"));
        assert!(is_palette_eligible("toggle-left-sidebar"));
        assert!(is_palette_eligible("toggle-right-sidebar"));
        assert!(!is_palette_eligible("sidebar-tabs"));
        assert!(!is_palette_eligible("toggle-animations"));
        assert!(!is_palette_eligible("toggle-highlight-focused-background"));
        assert!(!is_palette_eligible("toggle-highlight-focused-border"));
        assert!(!is_palette_eligible("cycle-border-mode"));
        assert!(!is_palette_eligible("cycle-border-style"));
        assert!(!is_palette_eligible("cycle-float-border-style"));
        assert!(!is_palette_eligible("cycle-scratch-border-style"));
        assert!(!is_palette_eligible("cycle-fullscreen-border-style"));
        assert!(!is_palette_eligible("cycle-picker-border-style"));
    }

    #[test]
    fn command_palette_categories_follow_the_compact_grouping() {
        use std::collections::HashSet;

        let mut seen = HashSet::new();
        let categories: Vec<_> = BUILTIN_COMMANDS
            .iter()
            .filter(|command| command.palette == PaletteListing::Listed)
            .filter_map(|command| seen.insert(command.category).then_some(command.category))
            .collect();
        assert_eq!(
            categories,
            [
                "Panes",
                "Workspace",
                "App",
                "Capture",
                "Profile",
                "Git",
                "Session",
                "Collaboration",
                "Sidebar",
            ]
        );

        let category = |action| {
            BUILTIN_COMMANDS
                .iter()
                .find(|command| command.action == action)
                .map(|command| command.category)
        };
        assert_eq!(category(Action::FocusNextBlockedPane), Some("Panes"));
        assert_eq!(category(Action::RenameWorkspace), Some("Workspace"));
        assert_eq!(category(Action::KillWorkspace), Some("Workspace"));
        assert_eq!(category(Action::OpenSettings), Some("App"));
        assert_eq!(category(Action::OpenWorktrees), Some("Git"));
    }

    #[test]
    fn capture_commands_are_capture_palette_rows_with_no_default_key() {
        for (id, label) in [
            ("screenshot-pane", "Screenshot pane"),
            ("screenshot-ui", "Screenshot UI"),
            ("toggle-pane-recording", "Start pane recording"),
            ("mark-pane-recording", "Mark pane recording…"),
            ("toggle-ui-recording", "Start UI recording"),
            ("mark-ui-recording", "Mark UI recording…"),
        ] {
            let action = Action::from_id(id).unwrap_or_else(|| panic!("`{id}` parses"));
            let command = BUILTIN_COMMANDS
                .iter()
                .find(|command| command.action == action)
                .unwrap();
            assert_eq!((command.label, command.category), (label, "Capture"));
            assert!(command.default_keys.is_empty(), "`{id}` has no default key");
            assert!(is_palette_eligible(id));
        }
    }

    #[test]
    fn command_palette_group_relative_order_is_intentional() {
        let actions = |category| {
            BUILTIN_COMMANDS
                .iter()
                .filter(|command| {
                    command.palette == PaletteListing::Listed && command.category == category
                })
                .map(|command| command.action)
                .collect::<Vec<_>>()
        };

        let panes = actions("Panes");
        assert_eq!(
            &panes[..10],
            &[
                Action::Spawn,
                Action::SpawnFloat,
                Action::OpenAgentPane,
                Action::Split(crate::layout::model::SplitAxis::Horizontal),
                Action::Split(crate::layout::model::SplitAxis::Vertical),
                Action::Close,
                Action::ToggleFloat,
                Action::TogglePin,
                Action::ToggleFullscreen,
                Action::RenamePane,
            ]
        );
        assert_eq!(actions("Workspace")[0], Action::RenameWorkspace);

        let app = actions("App");
        assert_eq!(
            &app[..3],
            &[
                Action::OpenSettings,
                Action::OpenExtensions,
                Action::OpenConfigFile,
            ]
        );
        assert_eq!(app.last(), Some(&Action::ToggleDevtools));

        assert_eq!(actions("Profile")[0], Action::OpenProfilePicker);
        assert_eq!(
            BUILTIN_COMMANDS
                .iter()
                .find(|command| command.action == Action::TogglePaneLogging)
                .map(|command| command.label),
            Some("Pane logging")
        );
        assert_eq!(
            BUILTIN_COMMANDS
                .iter()
                .find(|command| command.action == Action::ToggleHelp)
                .map(|command| command.label),
            Some("Keybindings…")
        );
    }

    #[test]
    fn default_command_hints_show_command_keys_only() {
        let config = Config::default();

        assert_eq!(
            builtin_keybinding_hint(&config, "close", &["w"]),
            Some(Arc::<str>::from("w"))
        );
        assert_eq!(
            builtin_keybinding_hint(&config, "cycle-focus-next", &["tab"]),
            Some(Arc::<str>::from("Tab"))
        );

        let config = Config::default();
        assert_eq!(
            builtin_keybinding_hint(&config, "paste", &["v"]),
            Some(Arc::<str>::from("v"))
        );

        let mut overridden = Config::default();
        overridden.key_overrides.insert(
            "paste".to_string(),
            vec![KeyBinding::from_str("alt-p").unwrap()],
        );
        assert_eq!(
            builtin_keybinding_hint(&overridden, "paste", &["v"]),
            Some(Arc::<str>::from("Alt+P"))
        );

        let mut config = Config::default();
        config.key_overrides.insert(
            "close".to_string(),
            vec![
                KeyBinding::from_str("ctrl-b k").unwrap(),
                KeyBinding::from_str("alt-x").unwrap(),
            ],
        );

        assert_eq!(
            builtin_keybinding_hint(&config, "close", &["w"]),
            Some(Arc::<str>::from("Ctrl+B k / Alt+X"))
        );

        let config = Config::default();
        assert_eq!(
            builtin_keybinding_hint(&config, "quit", &["q", "d"]),
            Some(Arc::<str>::from("q / d"))
        );

        let mut overridden = Config::default();
        overridden.key_overrides.insert(
            "quit".to_string(),
            vec![KeyBinding::from_str("ctrl-q").unwrap()],
        );
        assert_eq!(
            builtin_keybinding_hint(&overridden, "quit", &["q", "d"]),
            Some(Arc::<str>::from("Ctrl+Q"))
        );
    }

    #[test]
    fn command_hints_compact_shifted_aliases_without_changing_shortcuts() {
        let config = Config::default();

        assert_eq!(
            builtin_keybinding_hint(&config, "help", &["?", "shift-/"]),
            Some(Arc::<str>::from("?"))
        );
        assert_eq!(
            builtin_keybinding_hint(&config, "choose-layout", &["shift-m"]),
            Some(Arc::<str>::from("M"))
        );

        let mut desktop = Config::default();
        desktop.input.frontend = crate::config::InputFrontend::Desktop;
        assert_eq!(
            builtin_keybinding_hint(&desktop, "zoom-in", &[]),
            Some(Arc::<str>::from("Ctrl++"))
        );
        assert_eq!(
            builtin_keybinding_hint(&desktop, "zoom-out", &[]),
            Some(Arc::<str>::from("Ctrl+-"))
        );
        assert_eq!(
            builtin_keybinding_hint(&desktop, "zoom-reset", &[]),
            Some(Arc::<str>::from("Ctrl+0"))
        );

        let mut macos = Config::default();
        macos.input.frontend = crate::config::InputFrontend::MacosDesktop;
        assert_eq!(
            builtin_keybinding_hint(&macos, "zoom-in", &[]),
            Some(Arc::<str>::from("Super++"))
        );

        let binding = KeyBinding::from_str("ctrl-shift-x").expect("binding parses");
        assert_eq!(binding.label(), "Ctrl+Shift+X");
        assert!(binding.matches_sequence(&[KeyEvent::new(
            KeyCode::Char('x'),
            KeyMods {
                ctrl: true,
                shift: true,
                ..KeyMods::NONE
            }
        )]));
    }

    fn shared_state(client_id: u64, controller: u64, read_only: bool, count: u64) -> State {
        let mut state = State::new(Config::default(), Theme::default());
        let mut shared = crate::state::SharedSessionState::new(client_id);
        shared.controller = Some(controller);
        shared.read_only = read_only;
        shared.clients = (1..=count)
            .map(|id| crate::session::protocol::ClientInfo {
                id,
                label: format!("client-{id}"),
                read_only: read_only && id == client_id,
                requesting_control: false,
                parked: false,
                role: None,
                user: None,
            })
            .collect();
        state.current_mut().shared = Some(shared);
        state
    }

    /// Every collaboration command is an ordinary palette row under one category. Only the roster
    /// is a dialog, and it is a dialog because it acts on a live list of people — not a menu of the
    /// commands beside it.
    #[test]
    fn collaboration_commands_are_flat_palette_rows() {
        for id in [
            "collaborators",
            "request-control",
            "grant-control",
            "toggle-input-lock",
            "toggle-control-takeover",
        ] {
            assert!(is_palette_eligible(id), "{id} belongs in the palette");
            assert!(
                Action::from_id(id).is_some(),
                "{id} must stay valid for `[keys]` and run-action"
            );
        }
    }

    #[test]
    fn collaboration_commands_follow_roster_and_permissions() {
        let solo = shared_state(1, 1, false, 1);
        assert!(!command_available(Action::OpenCollaborators, &solo));
        assert!(!command_available(Action::RequestControl, &solo));
        assert!(!command_available(Action::ToggleInputLock, &solo));

        let controller = shared_state(1, 1, false, 2);
        assert!(command_available(Action::OpenCollaborators, &controller));
        assert!(!command_available(Action::RequestControl, &controller));
        assert!(command_available(Action::ToggleInputLock, &controller));
        // Grant is offered only once a follower is actually requesting.
        assert!(!command_available(Action::GrantControl, &controller));

        let follower = shared_state(2, 1, false, 2);
        assert!(command_available(Action::OpenCollaborators, &follower));
        assert!(command_available(Action::RequestControl, &follower));
        assert!(!command_available(Action::ToggleInputLock, &follower));
        assert!(!command_available(Action::GrantControl, &follower));

        // Controller with a pending request from client 2 can grant; the follower still cannot.
        let mut controller_with_request = shared_state(1, 1, false, 2);
        controller_with_request
            .current_mut()
            .shared
            .as_mut()
            .unwrap()
            .clients[1]
            .requesting_control = true;
        assert!(command_available(
            Action::GrantControl,
            &controller_with_request
        ));

        let viewer = shared_state(2, 1, true, 2);
        assert!(command_available(Action::OpenCollaborators, &viewer));
        assert!(!command_available(Action::RequestControl, &viewer));
        assert!(!command_available(Action::ToggleInputLock, &viewer));
    }

    #[test]
    fn apply_profile_is_unavailable_until_a_session_is_attached() {
        let mut state = State::new(Config::default(), Theme::default());
        assert!(!command_available(Action::ApplyProfile, &state));
        state.current_mut().session_attached = true;
        assert!(command_available(Action::ApplyProfile, &state));
    }

    #[test]
    fn restart_rozi_is_listed_in_the_terminal_and_desktop_clients() {
        use crate::config::InputFrontend;
        let mut state = State::new(Config::default(), Theme::default());
        for frontend in [
            InputFrontend::Terminal,
            InputFrontend::Desktop,
            InputFrontend::MacosDesktop,
        ] {
            state.config.input.frontend = frontend;
            assert!(palette_visible(Action::RestartRozi, &state), "{frontend:?}");
        }
    }

    #[test]
    fn devtools_is_listed_only_in_debug_builds() {
        let state = State::new(Config::default(), Theme::default());
        assert!(command_available(Action::ToggleDevtools, &state));
        assert_eq!(
            palette_visible(Action::ToggleDevtools, &state),
            cfg!(debug_assertions)
        );
    }

    #[test]
    fn worktrees_is_listed_only_for_a_pane_in_a_git_repository() {
        let mut state = State::new(Config::default(), Theme::default());
        let (client, _outbound) = crate::session::client::SessionClient::test_channel();
        state.current_mut().session_client = Some(client);
        assert!(command_available(Action::OpenWorktrees, &state));
        assert!(!palette_visible(Action::OpenWorktrees, &state));

        let focused = state.focused_pane().unwrap();
        crate::pane::lifecycle::find_pane_mut(&mut state, focused)
            .unwrap()
            .terminal
            .project_root = Some("/repo".to_string());
        assert!(palette_visible(Action::OpenWorktrees, &state));
    }

    #[test]
    fn ports_is_listed_only_when_remote_or_forwards_exist() {
        let mut state = State::new(Config::default(), Theme::default());
        assert!(command_available(Action::OpenPorts, &state));
        assert!(!palette_visible(Action::OpenPorts, &state));

        let workbox = crate::session::remote::RemoteTarget::Alias("workbox".into());
        state.current_mut().remote_target = Some(workbox.clone());
        assert!(palette_visible(Action::OpenPorts, &state));

        state.current_mut().remote_target = None;
        assert!(!palette_visible(Action::OpenPorts, &state));

        state.ports.insert(crate::state::PortForwardEntry {
            key: crate::session::remote::forward::ForwardKey {
                target: workbox,
                remote_host: crate::session::remote::forward::ForwardHost::Localhost,
                remote_port: 5173,
            },
            local_port: 5173,
            port_pinned: true,
            local_port_mode: crate::session::remote::forward::LocalPortMode::Auto,
            browser_scheme: None,
            state: crate::state::ForwardState::Ready,
            generation: 1,
            handle: None,
            error: None,
            pending_opens: Vec::new(),
        });
        assert!(palette_visible(Action::OpenPorts, &state));
    }

    #[test]
    fn promote_to_master_is_listed_only_when_it_would_move_the_focus() {
        let mut state = State::new(Config::default(), Theme::default());
        // The lone pane is already the master.
        assert!(command_available(Action::PromoteToMaster, &state));
        assert!(!palette_visible(Action::PromoteToMaster, &state));

        let rect = tui_lipan::FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        };
        let workspace = &mut state.current_mut().workspaces[0];
        workspace.panes.push(crate::state::Pane::new(2, 100, rect));
        crate::layout::tiling::append_tiled_window(workspace, 2);
        crate::ops::focus::focus_pane(&mut state, 2);
        assert!(palette_visible(Action::PromoteToMaster, &state));

        state.current_mut().workspaces[0].layout_kind = crate::layout::model::LayoutKind::Monocle;
        assert!(!palette_visible(Action::PromoteToMaster, &state));
        state.current_mut().workspaces[0].layout_kind = crate::layout::model::LayoutKind::Dwindle;

        crate::pane::lifecycle::find_pane_mut(&mut state, 2)
            .unwrap()
            .floating = true;
        assert!(!palette_visible(Action::PromoteToMaster, &state));
    }

    #[test]
    fn focus_next_blocked_pane_is_listed_only_when_another_pane_is_blocked() {
        let mut state = State::new(Config::default(), Theme::default());
        assert!(!palette_visible(Action::FocusNextBlockedPane, &state));

        let blocked = || {
            Some(crate::session::protocol::PaneStatus {
                value: "BLOCKED".to_string(),
                reason: None,
                set_at: 1,
            })
        };
        // A blocked focused pane is nowhere to go.
        let focused = state.focused_pane().unwrap();
        crate::pane::lifecycle::find_pane_mut(&mut state, focused)
            .unwrap()
            .terminal
            .reported_status = blocked();
        assert!(!palette_visible(Action::FocusNextBlockedPane, &state));

        let rect = tui_lipan::FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 24.0,
        };
        let mut other = crate::state::Pane::new(2, 100, rect);
        other.terminal.reported_status = blocked();
        state.current_mut().workspaces[1].panes.push(other);
        assert!(palette_visible(Action::FocusNextBlockedPane, &state));
    }

    #[test]
    fn respawn_is_available_only_for_the_focused_exited_pane() {
        let mut state = State::new(Config::default(), Theme::default());
        assert!(!command_available(Action::RespawnPane, &state));

        let focused = state.current().focused_pane.unwrap();
        state.current_mut().workspaces[0]
            .panes
            .iter_mut()
            .find(|pane| pane.id == focused)
            .unwrap()
            .terminal
            .status = ManagedTerminalStatus::Exited(1);
        assert!(command_available(Action::RespawnPane, &state));

        state.current_mut().focused_pane = None;
        assert!(!command_available(Action::RespawnPane, &state));
    }

    #[test]
    fn opening_an_agent_pane_requires_a_writable_session_with_launch_support() {
        use crate::session::protocol::{Capabilities, Capability};

        let mut state = shared_state(1, 1, false, 1);
        let visible = |state: &State| palette_visible(Action::OpenAgentPane, state);
        assert!(!visible(&state));

        let (client, _outbound) = crate::session::client::SessionClient::test_channel();
        let older = Capabilities::current().without(Capability::AgentLaunch);
        state.current_mut().session_client = Some(client.clone().with_capabilities(older));
        assert!(!visible(&state));

        state.current_mut().session_client = Some(client);
        assert!(visible(&state));
        state.scratch_visible = true;
        assert!(!visible(&state));
        state.scratch_visible = false;
        state.current_mut().shared.as_mut().unwrap().read_only = true;
        assert!(!visible(&state));
    }

    #[test]
    fn recording_commands_need_a_writable_session_and_follow_the_focused_pane() {
        let mut state = State::new(Config::default(), Theme::default());
        let available = |state: &State| {
            (
                command_available(Action::TogglePaneRecording, state),
                command_available(Action::MarkPaneRecording, state),
            )
        };
        let label = |state: &State| {
            resolved_label(Action::TogglePaneRecording, "Start pane recording", state)
        };
        assert_eq!(available(&state), (false, false), "no session to record in");

        let (client, _outbound) = crate::session::client::SessionClient::test_channel();
        state.current_mut().session_client = Some(client);
        assert_eq!(available(&state), (true, false), "nothing to mark yet");
        assert_eq!(label(&state), "Start pane recording");

        let focused = state.focused_pane().unwrap();
        crate::pane::lifecycle::find_pane_mut(&mut state, focused)
            .unwrap()
            .terminal
            .recording = true;
        assert_eq!(available(&state), (true, true));
        assert_eq!(label(&state), "Stop pane recording");

        let mut shared = crate::state::SharedSessionState::new(1);
        shared.read_only = true;
        state.current_mut().shared = Some(shared);
        assert_eq!(
            available(&state),
            (false, false),
            "a read-only client watches"
        );
    }

    #[test]
    fn input_lock_label_reflects_server_state() {
        let mut state = shared_state(1, 1, false, 2);
        assert_eq!(
            resolved_label(Action::ToggleInputLock, "Toggle input lock", &state),
            "Enable input lock"
        );
        state.current_mut().shared.as_mut().unwrap().input_locked = true;
        assert_eq!(
            resolved_label(Action::ToggleInputLock, "Toggle input lock", &state),
            "Disable input lock"
        );
    }

    #[test]
    fn reconnecting_suspends_app_commands() {
        let mut state = State::new(Config::default(), Theme::default());
        assert!(commands_active(&state));
        state.current_mut().connection = crate::state::ConnectionState::Reconnecting;
        assert!(!commands_active(&state));
    }

    fn attach_scripted_session(
        capabilities: Option<crate::session::protocol::Capabilities>,
        rozi_version: Option<&str>,
    ) -> (
        crate::session::client::SessionClient,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::pipe;
        use std::sync::mpsc;

        use crate::platform::ipc::{IpcConnection, PipedConnection};
        use crate::session::client::SessionClient;
        use crate::session::protocol::{
            self, ClientMessage, PROTOCOL_VERSION, ServerMessage, SessionInstanceId,
        };

        let (server_reader, client_writer) = pipe().expect("client->server pipe");
        let (client_reader, server_writer) = pipe().expect("server->client pipe");
        let rozi_version = rozi_version.map(str::to_string);
        let server = std::thread::spawn(move || {
            let mut conn = PipedConnection::from_reader_writer(server_writer, server_reader);
            let _attach: ClientMessage =
                protocol::read_frame(&mut conn).expect("read client attach");
            protocol::write_frame(
                &mut conn,
                &ServerMessage::Attached {
                    capabilities,
                    session_instance: SessionInstanceId::generate(),
                    protocol_version: PROTOCOL_VERSION,
                    effective_protocol: PROTOCOL_VERSION,
                    session: "dev".into(),
                    client_id: 1,
                    panes: Vec::new(),
                    layout_rev: 0,
                    layout: None,
                    controller: Some(1),
                    clients: Vec::new(),
                    input_locked: false,
                    allow_takeover: true,
                    origin: Default::default(),
                    rozi_version,
                    handoff_claimed: None,
                    protocol_min: None,
                },
            )
            .expect("send Attached");
            while protocol::read_frame::<_, ClientMessage>(&mut conn).is_ok() {}
        });
        let client_conn = IpcConnection::from_piped(PipedConnection::from_reader_writer(
            client_writer,
            client_reader,
        ));
        let (tx, _rx) = mpsc::channel();
        let (client, _) =
            SessionClient::from_stream_attached(client_conn, "dev", tx, false).expect("attach");
        (client, server)
    }

    #[test]
    fn upgrade_session_is_visible_only_when_attached_session_differs_in_version() {
        use crate::session::protocol::Capabilities;

        let mut state = State::new(Config::default(), Theme::default());
        assert!(!can_upgrade_attached_session(&state));
        assert!(!palette_visible(Action::UpgradeSession, &state));

        let (same_client, same_server) = attach_scripted_session(
            Some(Capabilities::current()),
            Some(env!("CARGO_PKG_VERSION")),
        );
        state.current_mut().session_name = Some("dev".into());
        state.current_mut().session_attached = true;
        state.current_mut().session_client = Some(same_client);
        assert!(!can_upgrade_attached_session(&state));
        assert!(!palette_visible(Action::UpgradeSession, &state));
        state.current_mut().session_client = None;
        same_server.join().expect("server thread");

        let (older_client, older_server) =
            attach_scripted_session(Some(Capabilities::default()), Some("0.0.41"));
        state.current_mut().session_client = Some(older_client);
        assert!(can_upgrade_attached_session(&state));
        assert!(palette_visible(Action::UpgradeSession, &state));

        state.current_mut().session_name = Some("eph-1".into());
        assert!(!can_upgrade_attached_session(&state));
        assert!(!palette_visible(Action::UpgradeSession, &state));

        state.current_mut().session_client = None;
        older_server.join().expect("server thread");

        // An older client attached to a newer server must not offer to move the session onto
        // itself: that is a downgrade, and the newer release's snapshot may be unreadable here.
        let newer = semver::Version::parse(env!("CARGO_PKG_VERSION"))
            .map(|v| semver::Version::new(v.major, v.minor, v.patch + 1).to_string())
            .unwrap();
        let (newer_client, newer_server) =
            attach_scripted_session(Some(Capabilities::current()), Some(&newer));
        state.current_mut().session_name = Some("dev".into());
        state.current_mut().session_client = Some(newer_client);
        assert!(!can_upgrade_attached_session(&state));
        assert!(!palette_visible(Action::UpgradeSession, &state));
        state.current_mut().session_client = None;
        newer_server.join().expect("server thread");
    }

    #[test]
    fn a_capability_the_session_lacks_disables_with_the_release_it_needs() {
        use crate::input::capability_disabled_reason;
        use crate::session::protocol::{Capabilities, Capability};

        let required = Some(Capability::RuntimeMetrics);
        let without = Capabilities::current().without(Capability::RuntimeMetrics);
        assert_eq!(
            capability_disabled_reason(required, Some(&without)).as_deref(),
            Some("needs this session on rozi ≥ 0.0.44")
        );
        assert_eq!(
            capability_disabled_reason(required, Some(&Capabilities::current())),
            None
        );
        // No session attached, or nothing required: nothing to disable.
        assert_eq!(capability_disabled_reason(required, None), None);
        assert_eq!(capability_disabled_reason(None, Some(&without)), None);
        // Every built-in action is baseline of this wire generation, except those that need a
        // newer session: finding launchers, listing requests, sharing, and minimizing.
        for command in crate::commands::BUILTIN_COMMANDS {
            let expected = match command.action {
                crate::input::Action::OpenAgentPane => Some(Capability::AgentLaunch),
                crate::input::Action::OpenAgentConversations => {
                    Some(Capability::AgentRequestUpdates)
                }
                crate::input::Action::OpenSharing => Some(Capability::SessionSharing),
                crate::input::Action::MovePaneToSession => Some(Capability::PaneTransfer),
                crate::input::Action::MinimizePane
                | crate::input::Action::RestoreMinimized
                | crate::input::Action::ToggleMinimizeAll => Some(Capability::MinimizedPanes),
                _ => None,
            };
            assert_eq!(command.action.required_capability(), expected);
        }
        let older = Capabilities::current().without(Capability::AgentRequestUpdates);
        assert_eq!(
            crate::input::Action::OpenAgentConversations
                .disabled_reason_for_capabilities(Some(&older))
                .as_deref(),
            Some("needs this session on rozi ≥ 0.0.48")
        );
        let without_sharing = Capabilities::current().without(Capability::SessionSharing);
        assert_eq!(
            crate::input::Action::OpenSharing
                .disabled_reason_for_capabilities(Some(&without_sharing))
                .as_deref(),
            Some("needs this session on rozi ≥ 0.0.50")
        );
    }
}
