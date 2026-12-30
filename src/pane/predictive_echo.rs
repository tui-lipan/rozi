//! The client can paint unconfirmed typing, but only PTY output ever changes the screen.
//! Keep one run of plain, single-cell typing in the focused remote pane. Nothing here is
//! debug-printed, persisted, shared with other clients, or resent to the application.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tui_lipan::{Paint, Span, Style, TerminalDecoration, TerminalRenderSnapshot};

use crate::config::PredictiveEcho as PredictiveEchoMode;
use crate::pane::id::PaneId;

pub(crate) const PENDING_TIMEOUT: Duration = Duration::from_millis(1_500);
const MAX_PENDING: usize = 64;
const AUTO_SLOW_RTT: Duration = Duration::from_millis(40);
const CONFIDENCE_IDLE_TTL: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct EchoTarget {
    pub epoch: u64,
    pub pane_id: PaneId,
    pub generation: u64,
}

pub(crate) struct KeyOutcome {
    pub view_changed: bool,
    pub arm_timeout: Option<u64>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Evidence {
    #[default]
    None,
    /// One confirmed non-space char. Reaching `Verified` requires a second distinct non-space
    /// char, so fixed-mask password fields (even when typing `*` into a `*` mask) never verify.
    One(char),
    Verified,
}

#[derive(Default)]
pub(crate) struct PredictiveEcho {
    target: Option<EchoTarget>,
    mode: PredictiveEchoMode,
    evidence: Evidence,
    last_confirmed: Option<Instant>,
    slow: bool,
    row: u16,
    col: u16,
    alt: bool,
    shape: Option<tui_lipan::CaretShape>,
    history_epoch: u64,
    prefix: String,
    fg: Option<Paint>,
    bg: Option<Paint>,
    pending: VecDeque<(char, Instant)>,
    timeout_seq: u64,
    invalidated: bool,
}

pub(crate) fn is_simple_printable(ch: char) -> bool {
    ch.is_ascii_graphic() || ch == ' '
}

pub(crate) fn eligible_target(state: &crate::state::State) -> Option<EchoTarget> {
    if state.config.remote.predictive_echo == PredictiveEchoMode::Never
        || !state.window_focused
        || state.mode != crate::state::Mode::Normal
        || state.sidebar.focused
        || state.scratch_visible
        || state.popup.is_some()
        || state.has_modal_overlay()
        || state.copy_mode.is_some()
        || state.hint_mode.is_some()
    {
        return None;
    }
    let attachment = state.current();
    if attachment.remote_target.is_none()
        || !attachment.session_attached
        || attachment.connection != crate::state::ConnectionState::Connected
        || attachment.pane_input_block_reason().is_some()
    {
        return None;
    }
    let workspace = attachment.active_workspace_ref();
    if workspace.synchronized {
        return None;
    }
    let pane_id = attachment.focused_pane?;
    if state
        .search
        .as_ref()
        .is_some_and(|search| search.target == pane_id)
    {
        return None;
    }
    let pane = workspace.panes.iter().find(|pane| pane.id == pane_id)?;
    if pane.closing
        || pane.opening
        || !pane.terminal_active
        || pane.linked.is_some()
        || !pane.terminal.is_ready()
        || pane.terminal.scrollback_offset() != 0
        || pane.terminal.is_history_loading()
        || !pane.terminal.pending_paste_queue.is_empty()
    {
        return None;
    }
    Some(EchoTarget {
        epoch: state.runtime_epoch,
        pane_id: pane.id,
        generation: pane.pty_generation,
    })
}

pub(crate) fn sync_state(state: &mut crate::state::State) -> bool {
    if state.predictive_echo.target.is_some()
        && (state.predictive_echo.invalidated
            || state.predictive_echo.mode != state.config.remote.predictive_echo
            || state.predictive_echo.target != eligible_target(state))
    {
        return state.predictive_echo.reset();
    }
    false
}

impl PredictiveEcho {
    pub(crate) fn tracks(&self, target: EchoTarget) -> bool {
        self.target == Some(target)
    }

    // A raw send can come from an operation without a view update of its own.
    pub(crate) fn invalidate(&mut self, pane_id: PaneId) {
        if self.target.is_some_and(|target| target.pane_id == pane_id) {
            self.invalidated = true;
        }
    }

    pub(crate) fn reset_if_target(&mut self, epoch: u64, pane_id: PaneId, generation: u64) -> bool {
        self.tracks(EchoTarget {
            epoch,
            pane_id,
            generation,
        }) && self.reset()
    }

    pub(crate) fn reset(&mut self) -> bool {
        let visible = self.visible();
        *self = Self {
            timeout_seq: self.timeout_seq,
            ..Self::default()
        };
        visible
    }

    fn visible(&self) -> bool {
        !self.pending.is_empty()
            && self.evidence == Evidence::Verified
            && (self.mode == PredictiveEchoMode::Always || self.slow)
    }

    pub(crate) fn on_printable_key(
        &mut self,
        target: EchoTarget,
        mode: PredictiveEchoMode,
        ch: char,
        pane: &super::TerminalPane,
        now: Instant,
    ) -> KeyOutcome {
        let was_visible = self.visible();
        if self.invalidated
            || self.target != Some(target)
            || self.mode != mode
            || self
                .last_confirmed
                .is_some_and(|at| now.duration_since(at) >= CONFIDENCE_IDLE_TTL)
        {
            self.reset();
        }

        let snapshot = pane.snapshot();
        let col = snapshot
            .cursor_col
            .saturating_add(self.pending.len() as u16);
        let row = snapshot.cursor_row;
        let line = snapshot.color_lines.get(usize::from(row));
        if !snapshot.cursor_visible
            || snapshot.scrollback_offset != 0
            || self.pending.len() >= MAX_PENDING
            || col.saturating_add(1) >= pane.cols
            || line.is_none_or(|spans| !blank(spans, col, col + 1))
        {
            self.reset();
            return KeyOutcome {
                view_changed: was_visible,
                arm_timeout: None,
            };
        }

        let first = self.pending.is_empty();
        if first {
            let spans = line.unwrap();
            self.target = Some(target);
            self.mode = mode;
            self.row = row;
            self.col = col;
            self.alt = pane.is_alternate_screen();
            self.shape = Some(snapshot.cursor_shape);
            self.history_epoch = snapshot.history_epoch;
            self.prefix = columns(spans, 0, col);
            // Keep the application's color pair, including when its theme is the
            // opposite of ours. Erased cells can carry only a background.
            let cell =
                tui_lipan::utils::spans::slice_columns(spans, col.into(), usize::from(col) + 1);
            self.bg = cell.first().and_then(|span| span.style.bg);
            self.fg = cell.first().and_then(|span| span.style.fg);
            self.timeout_seq = self.timeout_seq.wrapping_add(1);
        }
        self.pending.push_back((ch, now));
        KeyOutcome {
            view_changed: was_visible || self.visible(),
            arm_timeout: first.then_some(self.timeout_seq),
        }
    }

    /// Check the final cells after the terminal parser has applied a whole output chunk.
    /// A matching prefix confirms only that prefix. An unrelated redraw can confirm nothing.
    pub(crate) fn on_output(
        &mut self,
        snapshot: &TerminalRenderSnapshot,
        alt: bool,
        now: Instant,
    ) -> bool {
        let Some(spans) = snapshot.color_lines.get(usize::from(self.row)) else {
            return self.reset();
        };
        let end = self.col + self.pending.len() as u16;
        let cursor = snapshot.cursor_col;
        if self
            .last_confirmed
            .is_some_and(|at| now.duration_since(at) >= CONFIDENCE_IDLE_TTL)
            || self.alt != alt
            || self.shape != Some(snapshot.cursor_shape)
            || self.history_epoch != snapshot.history_epoch
            || !snapshot.cursor_visible
            || snapshot.scrollback_offset != 0
            || snapshot.cursor_row != self.row
            || !(self.col..=end).contains(&cursor)
            || columns(spans, 0, self.col) != self.prefix
            || !blank(spans, cursor, end)
        {
            return self.reset();
        }
        let count = usize::from(cursor - self.col);
        if count == 0 {
            return false;
        }
        let confirmed = columns(spans, self.col, cursor);
        if !confirmed
            .chars()
            .eq(self.pending.iter().take(count).map(|p| p.0))
        {
            return self.reset();
        }
        let was_visible = self.visible();
        for (ch, sent) in self.pending.drain(..count) {
            if ch != ' ' {
                self.evidence = match self.evidence {
                    Evidence::None => Evidence::One(ch),
                    Evidence::One(prev) if prev != ch => Evidence::Verified,
                    other => other,
                };
            }
            // Separate thresholds keep small variations around 40 ms from flickering.
            let delay = now.duration_since(sent);
            if delay >= AUTO_SLOW_RTT {
                self.slow = true;
            } else if delay < AUTO_SLOW_RTT / 2 {
                self.slow = false;
            }
        }
        self.last_confirmed = Some(now);
        self.prefix.push_str(&confirmed);
        self.col = cursor;
        was_visible || self.visible()
    }

    pub(crate) fn on_timeout(&mut self, seq: u64, now: Instant) -> (bool, Option<(u64, Duration)>) {
        if seq == self.timeout_seq
            && let Some((_, sent)) = self.pending.front()
        {
            let remaining = PENDING_TIMEOUT.saturating_sub(now.duration_since(*sent));
            if remaining.is_zero() {
                return (self.reset(), None);
            }
            return (false, Some((seq, remaining)));
        }
        (false, None)
    }

    pub(crate) fn overlay_for(
        &self,
        target: EchoTarget,
    ) -> Option<(TerminalDecoration, (u16, u16))> {
        if !self.tracks(target) || !self.visible() {
            return None;
        }
        let text: String = self.pending.iter().map(|p| p.0).collect();
        let cursor = (self.row, self.col + self.pending.len() as u16);
        let mut style = Style::new().underline();
        if let Some(bg) = self.bg {
            let fg = tui_lipan::utils::color_contrast::readable_text_color(
                self.fg.map(|paint| paint.color()),
                bg.color(),
            );
            style = style.bg(bg).fg(fg);
        } else if let Some(fg) = self.fg {
            style = style.fg(fg);
        }
        let decoration = TerminalDecoration::overlay(
            self.row.into(),
            self.col.into(),
            Span::new(text).style(style),
        );
        Some((decoration, cursor))
    }
}

fn columns(spans: &[Span], start: u16, end: u16) -> String {
    use tui_lipan::utils::spans::{line_text, slice_columns};
    line_text(&slice_columns(spans, start.into(), end.into()))
}

fn blank(spans: &[Span], start: u16, end: u16) -> bool {
    columns(spans, start, end).bytes().all(|b| b == b' ')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pane::TerminalPane;

    const TARGET: EchoTarget = EchoTarget {
        epoch: 1,
        pane_id: 1,
        generation: 1,
    };

    #[test]
    fn auto_waits_for_slow_matching_echo_and_forgets_stalled_predictions() {
        let mut echo = PredictiveEcho::default();
        let mut pane = TerminalPane::new(100);
        pane.process_server_output(b"$ ");
        let mut now = Instant::now();
        let key = |echo: &mut PredictiveEcho, pane: &TerminalPane, ch, now| {
            echo.on_printable_key(TARGET, PredictiveEchoMode::Auto, ch, pane, now)
        };

        for ch in ['g', 'i', 't'] {
            assert!(!key(&mut echo, &pane, ch, now).view_changed);
            pane.process_server_output(&[ch as u8]);
            now += Duration::from_millis(if ch == 't' { 100 } else { 5 });
            echo.on_output(&pane.snapshot(), false, now);
        }
        let space = key(&mut echo, &pane, ' ', now);
        assert!(space.view_changed);
        let seq = space.arm_timeout.unwrap();
        now += Duration::from_millis(100);
        key(&mut echo, &pane, 's', now);
        pane.process_server_output(b" ");
        echo.on_output(&pane.snapshot(), false, now);
        assert_eq!(echo.overlay_for(TARGET).unwrap().1, (0, 7));
        assert!(echo.on_timeout(seq, now + PENDING_TIMEOUT).0);
        assert!(echo.overlay_for(TARGET).is_none());
        assert!(!key(&mut echo, &pane, 'e', now + PENDING_TIMEOUT).view_changed);
    }

    #[test]
    fn typing_the_mask_character_does_not_authorize_predicting_a_password() {
        let mut echo = PredictiveEcho::default();
        let mut pane = TerminalPane::new(100);
        pane.process_server_output(b"Password: ");
        for ch in ['*', '*', 's', 'e'] {
            let key = echo.on_printable_key(
                TARGET,
                PredictiveEchoMode::Always,
                ch,
                &pane,
                Instant::now(),
            );
            assert!(!key.view_changed);
            pane.process_server_output(b"*");
            assert!(!echo.on_output(&pane.snapshot(), false, Instant::now()));
        }
    }
}
