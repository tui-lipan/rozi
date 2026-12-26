use tui_lipan::ChordResult;
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::input::Action;
use crate::layout::model::Direction;
use crate::ops::focus::{focus_pane, request_current_pane_focus};
use crate::ops::resize_move::resize_focused_in_direction;
use crate::pane::id::PaneId;
use crate::state::{Mode, State};

/// Route a key that reached rozi's own handling: app command chords (leader/modifier) are
/// resolved natively by tui-lipan before this runs (see `App::key_dispatch_policy` /
/// `terminal_key_policy` in `main.rs`), so by the time a key gets here it is either a
/// `Resize`/`Copy` mode key or plain PTY input.
pub(crate) fn handle_key_routing(
    ctx: &mut Context<AppRoot>,
    key: KeyEvent,
    source_pane: Option<PaneId>,
) -> (bool, Update) {
    if ctx
        .state
        .popup
        .as_ref()
        .is_some_and(|pane| matches!(pane.terminal.status, ManagedTerminalStatus::Exited(_)))
        && crate::ops::popup::dismisses_completed(key)
    {
        return (true, crate::ops::popup::close(ctx));
    }

    // An unreachable remote session keeps its panes on screen but has no live transport. Enter
    // retries the in-place reconnect; Esc opens Sessions so the user can switch away. During
    // automatic reconnect, Esc abandons the in-flight attempt. Other overlays take precedence
    // when they are already open.
    if let Some(update) = crate::ops::session::handle_offline_session_key(ctx, key) {
        return (true, update);
    }

    // The host editor moves its own cursor between Host / Username / Port. Claimed here because
    // `Tab` is the framework's focus traversal and never reaches a widget's key handler, and
    // because that traversal visits the three inputs in an order of its own rather than the order
    // they are drawn in.
    if crate::ops::session::remotes::host_form_is_open(&ctx.state)
        && matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
    {
        let forward = key.code == KeyCode::Tab && !key.mods.shift;
        return (
            true,
            crate::ops::session::remotes::host_form_cycle_focus(ctx, forward),
        );
    }

    if ctx
        .state
        .worktree_picker
        .as_ref()
        .is_some_and(|picker| picker.form.is_some())
        && matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
    {
        let forward = key.code == KeyCode::Tab && !key.mods.shift;
        return (true, crate::ops::worktrees::form_cycle(ctx, forward));
    }

    if crate::ops::ports::port_form_is_open(&ctx.state)
        && matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
    {
        let forward = key.code == KeyCode::Tab && !key.mods.shift;
        return (true, crate::ops::ports::port_form_cycle_focus(ctx, forward));
    }

    if crate::ops::peers::peer_form_is_open(&ctx.state) {
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            let forward = key.code == KeyCode::Tab && !key.mods.shift;
            return (true, crate::ops::peers::peer_form_cycle_focus(ctx, forward));
        }
        if let Some(update) = crate::ops::peers::peer_form_handle_bridge_key(ctx, &key) {
            return (true, update);
        }
    }

    #[cfg(feature = "native-pane")]
    if crate::view::native_pane::can_interact(&ctx.state)
        && ctx.state.native_pane_width(ctx.viewport()) != 0
    {
        let focused = ctx.has_focus_within_key(crate::view::native_pane::BODY);
        if key.is(KeyCode::F(6)) || (focused && key.is(KeyCode::Esc)) {
            if focused {
                request_current_pane_focus(ctx);
            } else {
                ctx.request_focus(crate::view::native_pane::BODY);
            }
            return (true, Update::full());
        }
    }

    // The sidebar's row list and file tree are ordinary focusable widgets, so they consume their
    // own movement keys and only what they ignore reaches here. `FileTree` has no key-handler prop,
    // so claiming these at the root is also the one place that covers both widgets identically.
    if ctx.state.sidebar.focused
        && let Some(update) = handle_sidebar_key(ctx, key)
    {
        return (true, update);
    }

    if let Some(update) = crate::ops::spatial::preview_key(ctx, key) {
        return (true, update);
    }
    match ctx.state.mode {
        Mode::Normal => {
            if ctx.state.shift_move_repeat {
                if let Some(direction) = shift_move_repeat_direction(key) {
                    crate::ops::resize_move::swap_focused_in_direction(ctx, direction);
                    crate::ops::welcome::note_rearrange(
                        ctx,
                        crate::state::TutorialInputKind::Keyboard,
                    );
                    request_current_pane_focus(ctx);
                    return (true, Update::full());
                }
                ctx.state.shift_move_repeat = false;
                crate::update::sync_modifier_key_reporting(ctx);
                if key.is(KeyCode::Esc) {
                    return (true, Update::full());
                }
            }
            if let Some(id) = source_pane {
                return (
                    true,
                    crate::pane::pty_events::forward_key_to_pane(ctx, id, key),
                );
            }
            if launcher_start_key(&ctx.state, key) {
                return (true, crate::actions::execute_action(ctx, Action::Spawn));
            }
            (false, Update::none())
        }
        Mode::Resize | Mode::Copy => handle_mode_key(ctx, key),
        Mode::Hint => crate::ops::hints::handle_hint_key(ctx, key),
    }
}

fn handle_mode_key(ctx: &mut Context<AppRoot>, key: KeyEvent) -> (bool, Update) {
    // The copy-mode search field owns its own input.
    if ctx.state.mode == Mode::Copy && ctx.state.search.is_some() {
        return (false, Update::none());
    }

    let now = ctx.elapsed();
    let continuing = ctx.state.blocked_shortcuts.as_mut().is_some_and(|keys| {
        if keys
            .pending_since
            .is_some_and(|start| now - start < std::time::Duration::from_secs(1))
            && !key.is(KeyCode::Esc)
        {
            return true;
        }
        keys.matcher.reset();
        keys.pending_since = None;
        false
    });
    if continuing && let Some(update) = check_blocked_shortcut(ctx, key) {
        return (true, update);
    }

    let update = match ctx.state.mode {
        Mode::Resize => handle_resize_mode_key(ctx, key),
        _ => crate::input::copy_mode::handle_copy_key(ctx, key),
    };
    let update = update.or_else(|| {
        if continuing {
            None
        } else {
            check_blocked_shortcut(ctx, key)
        }
    });
    (true, update.unwrap_or_else(Update::none))
}

/// Observe the same configured shortcuts as Normal mode, but never dispatch their actions.
fn check_blocked_shortcut(ctx: &mut Context<AppRoot>, key: KeyEvent) -> Option<Update> {
    let now = ctx.elapsed();
    let keys = ctx.state.blocked_shortcuts.as_mut()?;
    let result = keys.matcher.feed(&key);
    keys.pending_since = matches!(result, ChordResult::Pending).then_some(now);
    match result {
        ChordResult::Matched(_) => Some(crate::view::animation::pulse_mode_chrome(ctx)),
        ChordResult::Pending => Some(Update::none()),
        ChordResult::None => None,
    }
}

/// Whether a bare `Enter` should start a shell: only in the launcher, where no pane owns the
/// keyboard and the panel advertises exactly one thing to do. The configured `spawn` chord stays
/// bound everywhere and is unaffected; this only gives the launcher's single offer the obvious key.
///
/// `commands_active` is the same gate app chords use, so an overlay raised over the launcher (the
/// session picker, a rename prompt) keeps `Enter` for itself.
fn launcher_start_key(state: &State, key: KeyEvent) -> bool {
    key.is(KeyCode::Enter) && state.is_launcher() && crate::commands::commands_active(state)
}

/// Keys rozi claims while the sidebar body has focus.
///
/// The file tree is a widget that navigates itself, so only the tab-level keys are taken there; the
/// flat row lists have no selection widget behind them, so rozi owns their cursor too. Page movement
/// uses the active row list's measured viewport size, with a small fallback before its first layout.
fn handle_sidebar_key(ctx: &mut Context<AppRoot>, key: KeyEvent) -> Option<Update> {
    use crate::update::sidebar;
    // App commands run before focused widgets. Let the explorer consume its own Escape so `/`
    // returns to the tree; pointer-entered explorer focus never sets `sidebar.focused`, so its
    // escape callback takes the separate path that restores the pane.
    if key.is(KeyCode::Esc) && ctx.state.sidebar.explorer_entered_from_tree {
        return None;
    }
    // Ctrl focuses, Alt moves tabs, Shift resizes. Directional keys have hjkl equivalents.
    // Normalize shifted letters because keyboard protocols differ in their case reporting.
    let direction = match key.code {
        KeyCode::Left => Some(Direction::Left),
        KeyCode::Down => Some(Direction::Down),
        KeyCode::Up => Some(Direction::Up),
        KeyCode::Right => Some(Direction::Right),
        KeyCode::Char(c) => match c.to_ascii_lowercase() {
            'h' => Some(Direction::Left),
            'j' => Some(Direction::Down),
            'k' => Some(Direction::Up),
            'l' => Some(Direction::Right),
            _ => None,
        },
        _ => None,
    };
    if key.mods.alt && !key.mods.ctrl && !key.mods.shift {
        return match direction? {
            Direction::Left => Some(sidebar::move_tab_horizontal(ctx, false)),
            Direction::Right => Some(sidebar::move_tab_horizontal(ctx, true)),
            Direction::Up => Some(sidebar::move_active_tab_to_panel(ctx, false)),
            Direction::Down => Some(sidebar::move_active_tab_to_panel(ctx, true)),
        };
    }
    if key.mods.ctrl && !key.mods.shift && !key.mods.alt {
        return match direction? {
            Direction::Left => Some(sidebar::focus_dock(ctx, false)),
            Direction::Right => Some(sidebar::focus_dock(ctx, true)),
            Direction::Up => Some(sidebar::focus_panel(ctx, false)),
            Direction::Down => Some(sidebar::focus_panel(ctx, true)),
        };
    }
    // `G` is Shift+g, so it falls through to the unmodified keys below rather than being taken here.
    if key.mods.shift
        && !key.mods.ctrl
        && !key.mods.alt
        && (direction.is_some() || matches!(key.code, KeyCode::Tab | KeyCode::BackTab))
    {
        if matches!(key.code, KeyCode::BackTab | KeyCode::Tab) {
            return Some(sidebar::cycle_tab(ctx, false));
        }
        return match direction? {
            Direction::Left => Some(sidebar::resize_width(ctx, false)),
            Direction::Right => Some(sidebar::resize_width(ctx, true)),
            Direction::Up => Some(sidebar::resize_panel_split(ctx, false)),
            Direction::Down => Some(sidebar::resize_panel_split(ctx, true)),
        };
    }
    match key.code {
        KeyCode::Esc => return Some(sidebar::blur_body(ctx)),
        KeyCode::Char('?') => {
            let update = crate::actions::execute_action(ctx, Action::ToggleHelp);
            if let Some(help) = &mut ctx.state.keybindings {
                help.tab = crate::state::HelpTab::Modes;
                help.query = TextInput::new("sidebar");
            }
            return Some(update);
        }
        // Tab cycles sidebar tabs rather than the focus ring. FileTree owns bare Left/Right for
        // directory navigation; h/l and Space retain the equivalent tree operations.
        KeyCode::Tab => return Some(sidebar::cycle_tab(ctx, true)),
        KeyCode::BackTab => return Some(sidebar::cycle_tab(ctx, false)),
        _ => {}
    }
    if ctx.state.sidebar.active_shown_panel().is_none() || tree_tab_active(ctx) {
        return None;
    }
    // A stream tab's producer may have bound a key to an action on the row under the cursor; `x`
    // stays the ✕, which a `close` action is reached through.
    if !key.is(KeyCode::Char('x'))
        && let Some(update) = crate::ops::sidebar_streams::key(ctx, key)
    {
        return Some(update);
    }
    // The Tree owns navigation and activation for every row tab; `x` closes the row under its
    // cursor.
    key.is(KeyCode::Char('x'))
        .then(|| sidebar::close_cursor(ctx))
}

/// The file tree handles every key itself, `x` included.
fn tree_tab_active(ctx: &Context<AppRoot>) -> bool {
    matches!(
        crate::view::sidebar::active_tab(ctx),
        Some(crate::config::SidebarTab::Tree { .. })
    )
}

/// Directional keys accepted while holding Shift after `prefix + Shift+h/j/k/l` (or Shift+arrows).
/// Accepts shifted arrows and shifted/uppercase `H/J/K/L` (with no Ctrl/Alt) so repeat works on
/// both Kitty-protocol hosts and legacy terminals.
pub(crate) fn shift_move_repeat_direction(key: KeyEvent) -> Option<Direction> {
    if key.mods.ctrl || key.mods.alt || key.mods.super_key {
        return None;
    }
    match key.code {
        KeyCode::Left if key.mods.shift => Some(Direction::Left),
        KeyCode::Down if key.mods.shift => Some(Direction::Down),
        KeyCode::Up if key.mods.shift => Some(Direction::Up),
        KeyCode::Right if key.mods.shift => Some(Direction::Right),
        KeyCode::Char('H') => Some(Direction::Left),
        KeyCode::Char('J') => Some(Direction::Down),
        KeyCode::Char('K') => Some(Direction::Up),
        KeyCode::Char('L') => Some(Direction::Right),
        KeyCode::Char('h') if key.mods.shift => Some(Direction::Left),
        KeyCode::Char('j') if key.mods.shift => Some(Direction::Down),
        KeyCode::Char('k') if key.mods.shift => Some(Direction::Up),
        KeyCode::Char('l') if key.mods.shift => Some(Direction::Right),
        _ => None,
    }
}

fn handle_resize_mode_key(ctx: &mut Context<AppRoot>, key: KeyEvent) -> Option<Update> {
    if key.is(KeyCode::Esc) || key.is(KeyCode::Enter) {
        ctx.state.mode = Mode::Normal;
        ctx.state.commands_dirty = true;
        request_current_pane_focus(ctx);
        return Some(Update::full());
    }

    if !key.mods.is_empty() && key.mods != KeyMods::SHIFT {
        return None;
    }
    let direction = match key.code {
        KeyCode::Char('h') | KeyCode::Char('H') | KeyCode::Left => Some(Direction::Left),
        KeyCode::Char('j') | KeyCode::Char('J') | KeyCode::Down => Some(Direction::Down),
        KeyCode::Char('k') | KeyCode::Char('K') | KeyCode::Up => Some(Direction::Up),
        KeyCode::Char('l') | KeyCode::Char('L') | KeyCode::Right => Some(Direction::Right),
        _ => None,
    }?;
    resize_focused_in_direction(ctx, direction);
    crate::ops::welcome::note_power_resize(ctx);
    Some(Update::full())
}

pub(crate) fn framework_focus_entered_pane(
    ctx: &mut Context<AppRoot>,
    pane: Option<PaneId>,
) -> Update {
    let sidebar_was_focused = std::mem::replace(&mut ctx.state.sidebar.focused, false);
    if sidebar_was_focused {
        ctx.state.commands_dirty = true;
    }

    // Hint mode is pinned to the pane it scanned: every label names a position on that pane's
    // screen. A pane running mouse tracking takes the framework's focus with the click itself, so
    // changing the app selection here would make the labels refer to the wrong screen. Copy mode
    // is pinned to its pane for the same reason: its cursor and selection are that pane's cells.
    if matches!(ctx.state.mode, Mode::Hint | Mode::Copy) {
        return sidebar_was_focused
            .then(Update::full)
            .unwrap_or_else(Update::none);
    }
    let workspace = ctx.state.active_workspace_ref();
    if let Some(id) = ctx.state.focused_pane()
        && workspace
            .panes
            .iter()
            .any(|pane| pane.id == id && !pane.terminal_active && !pane.closing)
    {
        return sidebar_was_focused
            .then(Update::full)
            .unwrap_or_else(Update::none);
    }

    if let Some(id) = pane {
        // The framework catching up to a pane the app already selected is not new intent.
        // Workspace switches and hover focus land here too: preserve attention marks and leave
        // clipped Scrollable columns in place until a key or click reaches them.
        if ctx.state.focused_pane() != Some(id) {
            focus_pane(&mut ctx.state, id);
        }
        Update::full()
    } else if sidebar_was_focused {
        Update::full()
    } else {
        Update::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::state::Attachment;
    use tui_lipan::{KeyMods, Theme};

    fn key(code: KeyCode, mods: KeyMods) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    /// A state in the launcher: what dismissing the startup picker leaves behind.
    fn launcher_state() -> State {
        let mut state = State::new(Config::default(), Theme::default());
        *state.current_mut() = Attachment::new();
        assert!(state.is_launcher());
        state
    }

    #[test]
    fn workspace_arrival_and_framework_focus_preserve_marks_until_pane_input() {
        crate::test_support::on_large_stack(|| {
            use crate::Msg;
            use crate::layout::tiling::append_tiled_window;
            use crate::state::Pane;
            use tui_lipan::TestBackend;

            for acknowledgement in [
                Msg::FocusPane(2),
                Msg::PaneKey(2, key(KeyCode::Char('x'), KeyMods::NONE)),
            ] {
                let mut backend = TestBackend::new(AppRoot::default());
                let state = backend.state_mut();
                state.window_focused = true;
                state.config.animations.enabled = false;
                let rect = state.current().workspaces[0].panes[0].floating_rect;
                let mut pane = Pane::new(2, 100, rect);
                pane.opening = false;
                pane.terminal_active = true;
                pane.activity.has_unseen_output = true;
                pane.activity.bell = true;
                pane.terminal.finished_unseen = true;
                let workspace = &mut state.current_mut().workspaces[1];
                workspace.panes.push(pane);
                append_tiled_window(workspace, 2);
                workspace.focused_pane = Some(2);

                backend
                    .dispatch(Msg::RunAction(Action::SwitchWorkspace(1)))
                    .expect("switch to marked workspace");
                assert_eq!(backend.state().focused_pane(), Some(2));
                // Include the focus-transition hook after the app restores workspace focus.
                // Repeated synchronization must not count as acknowledgement either.
                for _ in 0..2 {
                    backend
                        .dispatch(Msg::FrameworkFocusEnteredPane(Some(2)))
                        .expect("framework catches up to selected pane");
                    let pane = &backend.state().current().workspaces[1].panes[0];
                    assert!(pane.activity.has_unseen_output);
                    assert!(pane.activity.bell);
                    assert!(pane.terminal.finished_unseen);
                }

                backend.dispatch(acknowledgement).expect("act on pane");
                let pane = &backend.state().current().workspaces[1].panes[0];
                assert!(!pane.activity.has_unseen_output);
                assert!(!pane.activity.bell);
                assert!(!pane.terminal.finished_unseen);
            }
        });
    }

    #[test]
    fn bare_enter_starts_a_shell_only_in_an_unobstructed_launcher() {
        let mut state = launcher_state();
        assert!(launcher_start_key(
            &state,
            key(KeyCode::Enter, KeyMods::NONE)
        ));

        // The picker over the launcher owns Enter — that is how a session row is activated.
        state.show_session_picker = true;
        assert!(!launcher_start_key(
            &state,
            key(KeyCode::Enter, KeyMods::NONE)
        ));
        state.show_session_picker = false;

        // Modified Enter is the configured `spawn` chord, resolved before key routing sees it.
        assert!(!launcher_start_key(
            &state,
            key(KeyCode::Enter, KeyMods::ALT)
        ));
        assert!(!launcher_start_key(
            &state,
            key(KeyCode::Esc, KeyMods::NONE)
        ));

        // With a session attached, Enter is the shell's, not the app's.
        let attached = State::new(Config::default(), Theme::default());
        assert!(!attached.is_launcher());
        assert!(!launcher_start_key(
            &attached,
            key(KeyCode::Enter, KeyMods::NONE)
        ));
    }
}
