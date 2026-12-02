use tui_lipan::prelude::*;
use tui_lipan::{
    CopyModeAction, CopyModeGrid, CopyModeViewport, SelectionEnd, SemanticMarkKind,
    TerminalCopyMode, TerminalSelection, to_viewport,
};

use crate::AppRoot;
use crate::ops::focus::request_current_pane_focus;
use crate::pane::lifecycle::find_pane_mut;
use crate::state::{CopyModeState, Mode};

/// Enter copy mode on the focused pane: seed tui-lipan's navigator at the live cursor position
/// with no selection, and park scrollback at its current offset. Closes any open overlay first.
///
/// A pane scrolled back far enough has its live cursor below the view; the copy cursor then
/// starts at the start of the bottom row, so it shows at once and the view stays where it was.
pub(crate) fn enter(ctx: &mut Context<AppRoot>) -> Update {
    let Some(target) = ctx.state.focused_pane() else {
        return Update::full();
    };
    let Some(pane) = find_pane_mut(&mut ctx.state, target) else {
        return Update::full();
    };
    pane.mouse_selection = None;
    let (cursor_row, cursor_col) = pane.terminal.cursor_position();
    let bottom_row = usize::from(pane.terminal.rows).saturating_sub(1);
    let (cursor_row, cursor_col) = if cursor_row > bottom_row {
        (bottom_row, 0)
    } else {
        (cursor_row, cursor_col)
    };
    let offset = pane.terminal.scrollback_offset();
    let history = pane.terminal.total_scrollback_rows();
    let line = history.saturating_sub(offset) + cursor_row + 1;
    let lines = history + usize::from(pane.terminal.rows);
    ctx.state.copy_announcement = Some(format!("Copy mode, line {line} of {lines}"));
    clear_copy_feedback(ctx);
    ctx.state.copy_mode = Some(CopyModeState {
        target,
        navigation: TerminalCopyMode::new(cursor_row, cursor_col, offset),
        search_matches: Vec::new(),
        search_current: 0,
        search_truncated: false,
    });
    ctx.state.mode = Mode::Copy;
    ctx.state.keybindings = None;
    ctx.state.show_palette = false;
    ctx.state.search = None;
    Update::full()
}

/// Leave copy mode. When `copy` is set the current selection (if any) is sent to the system
/// clipboard and flashed by the framework after the controlled selection is cleared.
pub(crate) fn exit(ctx: &mut Context<AppRoot>, copy: bool) -> Update {
    ctx.state.copy_announcement = Some("Exited copy mode".into());
    let Some(state) = ctx.state.copy_mode.take() else {
        ctx.state.mode = Mode::Normal;
        ctx.state.commands_dirty = true;
        return Update::full();
    };

    let mut copied_selection = None;
    if copy {
        let prepared = find_pane_mut(&mut ctx.state, state.target).and_then(|pane| {
            let total = pane.terminal.total_scrollback_rows();
            let selection = state.navigation.selection(total)?;
            let text = copy_text(&pane.terminal, &selection)?;
            let offset = pane.terminal.scrollback_offset();
            let viewport_rows = usize::from(pane.terminal.rows);
            // The flash paints an exclusive end, so widen it to include the cursor cell.
            let flash = crate::view::selection_for_render(&selection);
            Some((text, to_viewport(&flash, offset, total, viewport_rows)))
        });
        if let Some((text, projected)) = prepared {
            match ctx.clipboard().copy(&text) {
                Ok(()) => {
                    let lines = text.lines().count();
                    let unit = if lines == 1 { "line" } else { "lines" };
                    ctx.state.copy_announcement = Some(format!("Copied {lines} {unit}"));
                    copied_selection = projected;
                }
                Err(err) => {
                    crate::pane::pty_events::notify_error(ctx, "Copy failed", err.to_string());
                }
            }
        }
    }

    if copied_selection.is_none()
        && let Some(pane) = find_pane_mut(&mut ctx.state, state.target)
    {
        pane.terminal.set_scrollback(0);
    }
    let feedback =
        copied_selection.map(|selection| flash_copy_feedback(ctx, state.target, selection));
    ctx.state.mode = Mode::Normal;
    ctx.state.commands_dirty = true;
    request_current_pane_focus(ctx);
    Update::full_with_command(feedback)
}

/// The text copy mode puts on the clipboard for `selection`, as any terminal copy does: without
/// the blank lines at its start and end. `None` when nothing is left to copy.
fn copy_text(
    terminal: &crate::pane::TerminalPane,
    selection: &TerminalSelection,
) -> Option<String> {
    let text = terminal.selection_display_text(selection, SelectionEnd::Inclusive, true);
    let text = tui_lipan::utils::trim_blank_edge_lines(&text);
    (!text.is_empty()).then(|| text.to_owned())
}

pub(crate) fn clear_copy_feedback(ctx: &mut Context<AppRoot>) {
    ctx.state.copy_feedback_epoch = ctx.state.copy_feedback_epoch.wrapping_add(1);
    if let Some((attachment, target)) = ctx.state.copy_feedback_target.take()
        && let Some(pane) = ctx
            .state
            .attachment_for_epoch_mut(attachment)
            .and_then(|attachment| attachment.find_pane_mut(target))
    {
        pane.terminal.set_scrollback(0);
    }
}

pub(crate) fn flash_copy_feedback(
    ctx: &mut Context<AppRoot>,
    target: crate::pane::id::PaneId,
    selection: tui_lipan::utils::GridSelection,
) -> Command {
    clear_copy_feedback(ctx);
    if crate::pane::lifecycle::find_displayed_pane(&ctx.state, target)
        .is_some_and(|pane| ctx.has_focus_within_key(pane.keys.terminal.clone()))
        && let Some(node_id) = ctx.focused_node_id()
    {
        ctx.flash_copy_feedback_range(node_id, selection);
    }
    let epoch = ctx.state.copy_feedback_epoch;
    let attachment = ctx.state.runtime_epoch;
    ctx.state.copy_feedback_target = Some((attachment, target));
    let duration = crate::app::clipboard_copy_feedback_duration(&ctx.state.config);
    ctx.link()
        .command_after(duration, move |link: CommandLink<crate::Msg>| {
            link.send(crate::Msg::CopyFeedbackExpired(attachment, target, epoch));
        })
}

pub(crate) fn expire_copy_feedback(
    ctx: &mut Context<AppRoot>,
    attachment: u64,
    target: crate::pane::id::PaneId,
    epoch: u64,
) -> Update {
    if ctx.state.copy_feedback_epoch != epoch
        || ctx.state.copy_feedback_target != Some((attachment, target))
    {
        return Update::none();
    }
    ctx.state.copy_feedback_target = None;
    if let Some(pane) = ctx
        .state
        .attachment_for_epoch_mut(attachment)
        .and_then(|attachment| attachment.find_pane_mut(target))
    {
        pane.terminal.set_scrollback(0);
    }
    Update::full()
}

/// Handle copy controls. The mode router consumes even the keys ignored here.
pub(crate) fn handle_copy_key(ctx: &mut Context<AppRoot>, key: KeyEvent) -> Option<Update> {
    if key.is(KeyCode::Char('/')) {
        return Some(crate::ops::search::open_search_from_copy_mode(ctx));
    }
    if key.is(KeyCode::Char('n')) {
        return Some(cycle_copy_search(ctx, false));
    }
    // Kitty reports Shift alongside the uppercase character.
    if key.is(KeyCode::Char('N')) || key.is_with(KeyCode::Char('N'), KeyMods::SHIFT) {
        return Some(cycle_copy_search(ctx, true));
    }
    if key.is(KeyCode::Char('o')) {
        return Some(crate::ops::last_output::copy_last_output(ctx));
    }

    let target = ctx.state.copy_mode.as_ref()?.target;
    let cursor_row = ctx
        .state
        .copy_mode
        .as_ref()
        .map(|copy| copy.navigation.cursor().0)
        .unwrap_or(0);
    let (rows, cols, total_scrollback_rows, row_text, prompt_lines) = {
        let pane = find_pane_mut(&mut ctx.state, target)?;
        let snapshot = pane.terminal.snapshot();
        let row_text = snapshot
            .text
            .lines()
            .nth(cursor_row)
            .unwrap_or("")
            .trim_end()
            .to_string();
        let mut prompt_lines: Vec<usize> = pane
            .terminal
            .semantic_marks()
            .into_iter()
            .filter(|mark| mark.kind == SemanticMarkKind::Prompt)
            .map(|mark| mark.absolute_line)
            .collect();
        prompt_lines.sort_unstable();
        (
            snapshot.color_lines.len().max(1),
            usize::from(pane.terminal.cols),
            snapshot.total_scrollback_rows,
            row_text,
            prompt_lines,
        )
    };
    let grid = CopyModeGrid {
        rows,
        cols,
        total_scrollback_rows,
        cursor_row_text: &row_text,
        prompt_lines: &prompt_lines,
    };

    let copy = ctx.state.copy_mode.as_mut()?;
    let selecting_before = copy.navigation.anchor().is_some();
    let action = copy.navigation.handle_key(key, grid);
    let selecting = copy.navigation.anchor().is_some();
    announce_selection(&mut ctx.state, selecting_before, selecting);
    match action {
        CopyModeAction::RequestCopy => Some(exit(ctx, true)),
        CopyModeAction::Cancel => Some(exit(ctx, false)),
        CopyModeAction::Moved | CopyModeAction::SelectionChanged => {
            crate::ops::focus::acknowledge_pane_input(&mut ctx.state, target);
            let offset = ctx
                .state
                .copy_mode
                .as_ref()
                .map(|copy| copy.navigation.scrollback_offset())
                .unwrap_or(0);
            if let Some(pane) = find_pane_mut(&mut ctx.state, target) {
                pane.terminal.set_scrollback(offset);
            }
            Some(Update::full())
        }
        CopyModeAction::Ignored => None,
    }
}

/// Adopt a mouse press or drag over the copy-mode pane: a press moves the cursor, a drag selects.
pub(crate) fn handle_pointer(
    ctx: &mut Context<AppRoot>,
    id: crate::pane::id::PaneId,
    event: &TerminalSelectionEvent,
) -> Update {
    if ctx.state.copy_mode.as_ref().map(|copy| copy.target) != Some(id) {
        return Update::none();
    }
    let Some(pane) = find_pane_mut(&mut ctx.state, id) else {
        return Update::none();
    };
    let viewport = CopyModeViewport {
        rows: usize::from(pane.terminal.rows),
        cols: usize::from(pane.terminal.cols),
        total_scrollback_rows: pane.terminal.total_scrollback_rows(),
        scrollback_offset: pane.terminal.scrollback_offset(),
    };
    let Some(copy) = ctx.state.copy_mode.as_mut() else {
        return Update::none();
    };
    let selecting_before = copy.navigation.anchor().is_some();
    if copy.navigation.handle_pointer(event, viewport) == CopyModeAction::Ignored {
        return Update::none();
    }
    let offset = copy.navigation.scrollback_offset();
    let selecting = copy.navigation.anchor().is_some();
    announce_selection(&mut ctx.state, selecting_before, selecting);
    crate::ops::focus::acknowledge_pane_input(&mut ctx.state, id);
    if let Some(pane) = find_pane_mut(&mut ctx.state, id) {
        pane.terminal.set_scrollback(offset);
    }
    Update::full()
}

fn announce_selection(state: &mut crate::state::State, before: bool, selecting: bool) {
    if before != selecting {
        state.copy_announcement = Some(if selecting {
            "Selection started".into()
        } else {
            "Selection cleared".into()
        });
    }
}

/// Keep the copy cursor on the same screen row when the wheel or a drag past an edge scrolls the
/// copy-mode pane, so the view stays where it was put and an anchored selection follows it.
pub(crate) fn follow_scroll(
    ctx: &mut Context<AppRoot>,
    id: crate::pane::id::PaneId,
    offset: usize,
) {
    if let Some(copy) = ctx
        .state
        .copy_mode
        .as_mut()
        .filter(|copy| copy.target == id)
    {
        let (row, col) = copy.navigation.cursor();
        copy.navigation.goto(row, col, offset);
    }
}

fn cycle_copy_search(ctx: &mut Context<AppRoot>, backward: bool) -> Update {
    let Some(copy) = ctx.state.copy_mode.as_mut() else {
        return Update::none();
    };
    if copy.search_matches.is_empty() {
        return Update::full();
    }
    let len = copy.search_matches.len();
    copy.search_current = if backward {
        copy.search_current.checked_sub(1).unwrap_or(len - 1)
    } else {
        (copy.search_current + 1) % len
    };
    let matched = copy.search_matches[copy.search_current].clone();
    apply_copy_search_match(ctx, &matched);
    Update::full()
}

pub(crate) fn apply_copy_search_match(
    ctx: &mut Context<AppRoot>,
    matched: &crate::state::CopySearchMatch,
) {
    let Some(copy) = ctx.state.copy_mode.as_mut() else {
        return;
    };
    copy.navigation
        .goto(matched.line, matched.start_col, matched.offset);
    let target = copy.target;
    let index = copy.search_current + 1;
    let matches = copy.search_matches.len();
    if matches > 0 {
        ctx.state.copy_announcement = Some(format!("Match {index} of {matches}"));
    }
    crate::ops::focus::acknowledge_pane_input(&mut ctx.state, target);
    if let Some(pane) = find_pane_mut(&mut ctx.state, target) {
        pane.terminal.set_scrollback(matched.offset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::TestBackend;
    use tui_lipan::{FloatRect, TerminalPos, absolute_line};

    #[test]
    fn copy_text_drops_blank_lines_at_the_selection_edges() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let target = backend.state().focused_pane().expect("focused pane");
            let pane = find_pane_mut(backend.state_mut(), target).expect("pane");
            pane.terminal
                .process_server_output(b"\r\n\r\none\r\n\r\ntwo\r\n\r\n\r\n");
            let line = |line: usize, col: usize| TerminalPos { line, col };
            // Rows: 0 and 1 blank, 2 "one", 3 blank, 4 "two", 5 and 6 blank.
            for (anchor, cursor, copied) in [
                (line(0, 0), line(6, 0), Some("one\n\ntwo")),
                (line(2, 0), line(5, 0), Some("one\n\ntwo")),
                (line(4, 0), line(4, 2), Some("two")),
                (line(5, 0), line(6, 3), None),
                (line(3, 0), line(3, 0), None),
            ] {
                let selection = TerminalSelection { anchor, cursor };
                assert_eq!(
                    copy_text(&pane.terminal, &selection).as_deref(),
                    copied,
                    "selection {selection:?}"
                );
            }
        });
    }

    #[test]
    fn framework_navigation_selection_keeps_the_cursor_cell_as_endpoint() {
        let mut navigation = TerminalCopyMode::new(2, 4, 0);
        let grid = CopyModeGrid {
            rows: 5,
            cols: 20,
            total_scrollback_rows: 0,
            cursor_row_text: "",
            prompt_lines: &[],
        };
        let _ = navigation.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyMods::NONE), grid);
        navigation.goto(1, 2, 0);
        let selection = navigation
            .selection(0)
            .expect("anchor should create a selection");
        assert_eq!((selection.anchor.line, selection.anchor.col), (2, 4));
        assert_eq!((selection.cursor.line, selection.cursor.col), (1, 2));
    }

    #[test]
    fn framework_navigation_uses_display_columns_for_wide_text() {
        let mut navigation = TerminalCopyMode::new(0, 0, 0);
        let action = navigation.handle_key(
            KeyEvent::new(KeyCode::Char('w'), KeyMods::NONE),
            CopyModeGrid {
                rows: 1,
                cols: 20,
                total_scrollback_rows: 0,
                cursor_row_text: "界 foo",
                prompt_lines: &[],
            },
        );
        assert_eq!(action, CopyModeAction::Moved);
        assert_eq!(navigation.cursor(), (0, 3));
    }

    #[test]
    fn copy_search_navigation_acknowledges_marks_in_both_directions() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let target = backend.state().focused_pane().expect("focused pane");
            find_pane_mut(backend.state_mut(), target)
                .expect("pane")
                .terminal
                .process_server_output("history\r\n".repeat(80).as_bytes());
            backend.state_mut().mode = Mode::Copy;
            backend.state_mut().copy_mode = Some(CopyModeState {
                target,
                navigation: TerminalCopyMode::new(0, 0, 0),
                search_matches: vec![
                    crate::state::CopySearchMatch {
                        offset: 2,
                        line: 3,
                        start_col: 1,
                        end_col: 4,
                    },
                    crate::state::CopySearchMatch {
                        offset: 8,
                        line: 5,
                        start_col: 2,
                        end_col: 5,
                    },
                ],
                search_current: 0,
                search_truncated: false,
            });

            for (key, expected_index, expected_offset) in [('n', 1, 8), ('N', 0, 2)] {
                let pane = find_pane_mut(backend.state_mut(), target).expect("pane");
                pane.activity.has_unseen_output = true;
                pane.activity.bell = true;
                pane.terminal.finished_unseen = true;
                backend
                    .send_key(KeyEvent::new(KeyCode::Char(key), KeyMods::NONE))
                    .expect("navigate retained search matches");
                let copy = backend.state().copy_mode.as_ref().expect("copy mode");
                assert_eq!(copy.search_current, expected_index);
                let pane = find_pane_mut(backend.state_mut(), target).expect("pane");
                assert_eq!(pane.terminal.scrollback_offset(), expected_offset);
                assert!(!pane.activity.has_unseen_output);
                assert!(!pane.activity.bell);
                assert!(!pane.terminal.finished_unseen);
            }
        });
    }

    #[test]
    fn copy_feedback_expiry_returns_scrollback_live_and_rejects_stale_timers() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let target = backend
                .state()
                .current()
                .focused_pane
                .expect("focused pane");
            let pane = find_pane_mut(backend.state_mut(), target).expect("pane");
            let output = (0..48)
                .map(|row| format!("line {row}\r\n"))
                .collect::<String>();
            pane.terminal.process_server_output(output.as_bytes());
            assert!(pane.terminal.set_scrollback(2));
            backend.state_mut().copy_feedback_target = Some((0, target));
            backend.state_mut().copy_feedback_epoch = 7;

            backend
                .dispatch(crate::Msg::CopyFeedbackExpired(0, target, 6))
                .expect("stale expiry");
            assert_eq!(
                find_pane_mut(backend.state_mut(), target)
                    .expect("pane")
                    .terminal
                    .scrollback_offset(),
                2
            );

            backend
                .dispatch(crate::Msg::CopyFeedbackExpired(0, target, 7))
                .expect("current expiry");
            assert_eq!(
                find_pane_mut(backend.state_mut(), target)
                    .expect("pane")
                    .terminal
                    .scrollback_offset(),
                0
            );
        });
    }

    /// A copy-mode backend over a pane holding `line 0` .. `line 47`, scrolled to the live view.
    fn copy_mode_backend() -> (TestBackend<AppRoot>, crate::pane::id::PaneId) {
        let mut backend = TestBackend::new(AppRoot::default());
        let target = backend.state().focused_pane().expect("focused pane");
        let output = (0..48)
            .map(|row| format!("line {row}\r\n"))
            .collect::<String>();
        find_pane_mut(backend.state_mut(), target)
            .expect("pane")
            .terminal
            .process_server_output(output.as_bytes());
        backend.state_mut().mode = Mode::Copy;
        backend.state_mut().copy_mode = Some(CopyModeState {
            target,
            navigation: TerminalCopyMode::new(0, 0, 0),
            search_matches: Vec::new(),
            search_current: 0,
            search_truncated: false,
        });
        (backend, target)
    }

    fn pointer_event(
        selection: Option<TerminalSelection>,
        pointer: TerminalPos,
    ) -> TerminalSelectionEvent {
        let mut event = TerminalSelectionEvent::default();
        event.selection = selection;
        event.pointer = Some(pointer);
        event
    }

    #[test]
    fn a_pointer_drag_selects_the_dragged_text_in_copy_mode() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, target) = copy_mode_backend();
            let total = find_pane_mut(backend.state_mut(), target)
                .expect("pane")
                .terminal
                .total_scrollback_rows();
            // `line 40` sits at absolute line 40; drag from its `4` back to its first cell.
            let drag = TerminalSelection {
                anchor: TerminalPos { line: 40, col: 7 },
                cursor: TerminalPos { line: 40, col: 0 },
            };
            backend
                .dispatch(crate::Msg::PaneSelection(
                    target,
                    pointer_event(Some(drag), drag.cursor),
                ))
                .expect("pointer drag");

            let copy = backend.state().copy_mode.clone().expect("copy mode");
            let selection = copy
                .navigation
                .selection(total)
                .expect("anchored selection");
            let pane = find_pane_mut(backend.state_mut(), target).expect("pane");
            let text =
                pane.terminal
                    .selection_display_text(&selection, SelectionEnd::Inclusive, true);
            assert_eq!(text, "line 40", "selection {selection:?}");
            assert_eq!(
                pane.terminal.scrollback_offset(),
                copy.navigation.scrollback_offset()
            );
        });
    }

    /// [`copy_mode_backend`] with its pane focused and running, as copy mode is entered from, or
    /// with the pane's command already exited.
    fn focused_copy_mode_backend(exited: bool) -> (TestBackend<AppRoot>, crate::pane::id::PaneId) {
        let (mut backend, target) = copy_mode_backend();
        let pane = find_pane_mut(backend.state_mut(), target).expect("pane");
        pane.opening = false;
        pane.terminal_active = true;
        if exited {
            pane.terminal.status = ManagedTerminalStatus::Exited(0);
        }
        let terminal = pane.keys.terminal.clone();
        backend.render();
        backend.focus_key(&terminal);
        (backend, target)
    }

    /// Move the copy cursor to viewport `(row, col)` and return where the drawn caret lands.
    fn caret_at(backend: &mut TestBackend<AppRoot>, row: usize, col: usize) -> (u16, u16) {
        backend
            .state_mut()
            .copy_mode
            .as_mut()
            .expect("copy mode")
            .navigation
            .goto(row, col, 0);
        backend.render();
        let cursor = backend.capture_frame().cursor.expect("a caret is drawn");
        assert!(cursor.visible, "the caret shows in copy mode");
        (cursor.x, cursor.y)
    }

    /// The copy cursor is the host caret while copy mode lasts, which is what a cursor trail and
    /// the user's cursor shape follow: moving it moves the drawn caret by the same cells. It is
    /// Rozi's caret rather than the child's, so it shows on a pane whose command has exited too.
    #[test]
    fn the_caret_follows_the_copy_cursor() {
        for exited in [false, true] {
            crate::test_support::on_large_stack(move || {
                let (mut backend, _) = focused_copy_mode_backend(exited);
                let first = caret_at(&mut backend, 2, 3);
                let second = caret_at(&mut backend, 5, 7);
                assert_eq!(
                    (second.0 - first.0, second.1 - first.1),
                    (4, 3),
                    "the caret moves with the copy cursor (exited: {exited}): \
                     {first:?} -> {second:?}"
                );
            });
        }
    }

    /// Before an anchor is set the caret alone marks the copy cursor: its cell is painted like its
    /// neighbours, not as a one-cell selection under the caret. An anchored range is painted.
    #[test]
    fn only_an_anchored_copy_selection_is_painted() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, target) = focused_copy_mode_backend(false);
            let (x, y) = caret_at(&mut backend, 2, 3);
            let frame = backend.capture_frame();
            let unselected = frame.cell(x - 1, y).bg;
            assert_eq!(
                frame.cell(x, y).bg,
                unselected,
                "the unanchored copy cursor's cell keeps its background"
            );

            // Drag over `line` on row 2, ending on the cursor cell, to anchor a range.
            let total = find_pane_mut(backend.state_mut(), target)
                .expect("pane")
                .terminal
                .total_scrollback_rows();
            let line = absolute_line(total, 0, 2);
            let drag = TerminalSelection {
                anchor: TerminalPos { line, col: 0 },
                cursor: TerminalPos { line, col: 3 },
            };
            backend
                .dispatch(crate::Msg::PaneSelection(
                    target,
                    pointer_event(Some(drag), drag.cursor),
                ))
                .expect("pointer drag");
            backend.render();
            let frame = backend.capture_frame();
            assert_ne!(
                frame.cell(x - 1, y).bg,
                unselected,
                "an anchored copy selection is painted"
            );
        });
    }

    #[test]
    fn wheel_scrolling_keeps_the_copy_cursor_on_its_screen_row() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, target) = copy_mode_backend();
            backend
                .state_mut()
                .copy_mode
                .as_mut()
                .expect("copy mode")
                .navigation
                .goto(2, 3, 0);
            backend
                .dispatch(crate::Msg::PaneScroll(target, 5))
                .expect("wheel scroll");

            let copy = backend.state().copy_mode.clone().expect("copy mode");
            assert_eq!(copy.navigation.scrollback_offset(), 5);
            assert_eq!(copy.navigation.cursor(), (2, 3));

            // A press in the scrolled view lands where it was made, not where the view was.
            let pane = find_pane_mut(backend.state_mut(), target).expect("pane");
            let total = pane.terminal.total_scrollback_rows();
            let line = absolute_line(total, 5, 1);
            backend
                .dispatch(crate::Msg::PaneSelection(
                    target,
                    pointer_event(None, TerminalPos { line, col: 4 }),
                ))
                .expect("pointer press");
            let copy = backend.state().copy_mode.clone().expect("copy mode");
            assert_eq!(copy.navigation.scrollback_offset(), 5);
            assert_eq!(copy.navigation.cursor(), (1, 4));
            assert_eq!(copy.navigation.anchor(), None);
        });
    }

    #[test]
    fn pointer_events_for_another_pane_leave_copy_mode_alone() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, target) = copy_mode_backend();
            let before = backend.state().copy_mode.clone();
            backend
                .dispatch(crate::Msg::PaneSelection(
                    target + 1,
                    pointer_event(None, TerminalPos { line: 40, col: 2 }),
                ))
                .expect("pointer press elsewhere");
            assert_eq!(backend.state().copy_mode, before);
        });
    }

    /// Entered over a pane scrolled back past its live cursor, the copy cursor starts on the
    /// bottom row in view, where it shows at once, and the view stays where it was put.
    #[test]
    fn entering_a_scrolled_back_pane_starts_the_cursor_in_view() {
        crate::test_support::on_large_stack(|| {
            let (mut backend, target) = copy_mode_backend();
            backend.state_mut().copy_mode = None;
            backend.state_mut().mode = Mode::Normal;
            let pane = find_pane_mut(backend.state_mut(), target).expect("pane");
            assert!(pane.terminal.set_scrollback(5));
            let rows = usize::from(pane.terminal.rows);
            assert!(
                pane.terminal.cursor_position().0 >= rows,
                "the live cursor is below the scrolled-back view"
            );

            backend
                .dispatch(crate::Msg::RunAction(crate::input::Action::EnterCopyMode))
                .expect("enter copy mode");
            let copy = backend.state().copy_mode.clone().expect("copy mode");
            assert_eq!(copy.navigation.cursor(), (rows - 1, 0));
            assert_eq!(copy.navigation.scrollback_offset(), 5);
            assert_eq!(
                find_pane_mut(backend.state_mut(), target)
                    .expect("pane")
                    .terminal
                    .scrollback_offset(),
                5
            );
        });
    }

    /// Copy mode holds the keyboard on its pane: clicking another pane, on its terminal or on its
    /// frame, neither moves the app's focus nor the framework's. Once the mode is left the same
    /// click focuses that pane as usual.
    #[test]
    fn clicking_another_pane_keeps_focus_on_the_copy_mode_pane() {
        crate::test_support::on_large_stack(|| {
            use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};

            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let rect = FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 24.0,
                };
                let workspace = &mut state.current_mut().workspaces[0];
                workspace.panes.clear();
                workspace.tile_tree = None;
                for id in [1, 2] {
                    let mut pane = crate::state::Pane::new(id, 100, rect);
                    pane.opening = false;
                    pane.terminal_active = true;
                    workspace.panes.push(pane);
                    crate::layout::tiling::append_tiled_window(workspace, id);
                }
                crate::ops::focus::focus_pane(state, 1);
            }
            let terminal_key = |backend: &mut TestBackend<AppRoot>, id| {
                find_pane_mut(backend.state_mut(), id)
                    .expect("pane")
                    .keys
                    .terminal
                    .clone()
            };
            let first = terminal_key(&mut backend, 1);
            let second = terminal_key(&mut backend, 2);
            backend.render();
            backend.focus_key(&first);
            backend
                .dispatch(crate::Msg::RunAction(crate::input::Action::EnterCopyMode))
                .expect("enter copy mode");
            backend.render();

            let click = |backend: &mut TestBackend<AppRoot>| {
                let rect = backend
                    .rect_of_key(&second)
                    .expect("second terminal on screen");
                let (x, y) = ((rect.x + rect.w as i16 / 2) as u16, (rect.y + 1) as u16);
                for kind in [
                    MouseKind::Down(MouseButton::Left),
                    MouseKind::Up(MouseButton::Left),
                ] {
                    backend
                        .send_mouse(MouseEvent {
                            x,
                            y,
                            kind,
                            mods: KeyMods::NONE,
                        })
                        .expect("click the second pane");
                }
                backend.render();
            };
            click(&mut backend);
            backend
                .dispatch(crate::Msg::FocusPane(2))
                .expect("click the second pane's frame");
            backend.render();
            assert_eq!(backend.state().focused_pane(), Some(1));
            assert!(backend.has_focus_within_key(first.clone()));
            assert_eq!(backend.state().mode, Mode::Copy);
            assert_eq!(
                backend.state().copy_mode.as_ref().map(|copy| copy.target),
                Some(1)
            );

            backend
                .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
                .expect("leave copy mode");
            backend.render();
            assert_eq!(backend.state().mode, Mode::Normal);
            click(&mut backend);
            assert_eq!(backend.state().focused_pane(), Some(2));
            assert!(backend.has_focus_within_key(second));
        });
    }
}
