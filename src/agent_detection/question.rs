//! Reading the numbered list an agent's dialog offers, so the user can answer it from somewhere
//! else.
//!
//! Many agents draw the same shape: what they ask, then options numbered from 1 with a cursor at
//! one of them, then a line naming the keys. Anything else is left unread, and so is a list Enter
//! would not pick from. The caller has already settled that the agent is waiting for an answer.

use std::borrow::Cow;

use sha2::{Digest, Sha256};

/// What an agent draws at the option Enter would pick.
const CURSORS: [char; 6] = ['❯', '›', '>', '❭', '▶', '▸'];
/// What an agent's transcript starts a message with, at the left edge.
const TRANSCRIPT_MARKERS: [char; 6] = ['•', '●', '■', '❯', '›', '⏺'];
/// How far above its options a question is read.
const MAX_TEXT_ROWS: usize = 60;
/// How many rows of hints and status may follow the options.
const MAX_ROWS_BELOW: usize = 6;

/// A dialog on an agent's screen, waiting for one of its options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScreenQuestion {
    /// What the dialog says above its options, a line per row.
    pub text: String,
    /// Whether the start of the dialog is on screen, so `text` is all it says.
    pub complete: bool,
    /// The options in order. The first is number 1.
    pub options: Vec<ScreenOption>,
    /// The index in `options` of the one Enter would pick.
    pub selected: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScreenOption {
    pub label: String,
    /// What the dialog says about the option beside or below its label.
    pub detail: String,
}

impl ScreenQuestion {
    /// The question on `snapshot`, if it shows one this can read.
    pub(crate) fn read(snapshot: &tui_lipan::TerminalRenderSnapshot) -> Option<Self> {
        Self::read_text(&super::logical_screen_text(snapshot))
    }

    fn read_text(screen: &str) -> Option<Self> {
        let rows: Vec<&str> = screen.split('\n').map(str::trim_end).collect();
        let cursor_row = rows
            .iter()
            .rposition(|row| OptionRow::read(unboxed(row).1).is_some_and(|row| row.cursor))?;
        // A dialog in a box has its edge on every row. Blank it, keeping the columns.
        let edge = unboxed(rows[cursor_row]).0;
        let rows: Vec<Cow<'_, str>> = rows
            .into_iter()
            .map(|row| match unboxed(row) {
                (Some(column), inner) if edge == Some(column) => {
                    Cow::Owned(format!("{:width$}{inner}", "", width = column + 1))
                }
                _ => Cow::Borrowed(row),
            })
            .collect();
        let cursor = OptionRow::read(&rows[cursor_row])?;

        let mut first = cursor_row;
        for number in (1..cursor.number).rev() {
            first = (0..first)
                .rev()
                .find(|&row| indent(&rows[row]).is_some_and(|column| column <= cursor.column))?;
            if !cursor.is_sibling(&rows[first], number) {
                return None;
            }
        }

        let mut options: Vec<ScreenOption> = Vec::new();
        let mut detail_column = None;
        let mut last = first;
        for (row, text) in rows.iter().enumerate().skip(first) {
            let next = options.len() + 1;
            if let Some(option) = OptionRow::read(text)
                .filter(|option| option.number == next && option.column == cursor.column)
            {
                // Two cursors are a half-drawn screen.
                if option.cursor != (row == cursor_row) {
                    return None;
                }
                let (label, detail) = split_label(option.label);
                detail_column = detail.map(|(offset, _)| option.label_column + offset);
                options.push(ScreenOption {
                    label: label.to_owned(),
                    detail: detail.map_or_else(String::new, |(_, detail)| detail.to_owned()),
                });
            } else if indent(text).is_some_and(|column| column <= cursor.column) {
                break;
            } else if let Some(more) = continuation(text, &cursor, detail_column) {
                let detail = &mut options.last_mut()?.detail;
                if !detail.is_empty() {
                    detail.push(' ');
                }
                detail.push_str(more);
            }
            if !text.is_empty() {
                last = row;
            }
        }
        let selected = cursor.number - 1;
        if options.len() < 2 || selected >= options.len() || options.iter().any(picks_several) {
            return None;
        }

        let below: Vec<&Cow<'_, str>> = rows[last + 1..]
            .iter()
            .filter(|row| !row.trim().is_empty())
            .collect();
        // Text an agent quoted has no line about the keys below it.
        let names_keys = below.iter().any(|row| {
            let row = row.to_lowercase();
            row.contains("enter") || row.contains("esc") || row.contains('↵')
        });
        if below.len() > MAX_ROWS_BELOW || !names_keys {
            return None;
        }

        let (text, complete) = question_text(&rows[..first], cursor.cursor_column, edge);
        (!text.is_empty()).then_some(Self {
            text,
            complete,
            options,
            selected,
        })
    }

    /// Names what this asks, whichever option the cursor is at and however wide the pane is.
    pub(crate) fn digest(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        let mut part = |text: &str| {
            for word in text.split_whitespace() {
                hash.update(word.as_bytes());
            }
            hash.update([0]);
        };
        part(&self.text);
        for option in &self.options {
            // Together, since a narrower pane can move the end of a label to the row below.
            part(&format!("{} {}", option.label, option.detail));
        }
        hash.finalize().into()
    }
}

/// A row that starts with a number, and the columns that align it with its siblings.
struct OptionRow<'a> {
    cursor: bool,
    cursor_column: usize,
    number: usize,
    column: usize,
    label_column: usize,
    label: &'a str,
}

impl<'a> OptionRow<'a> {
    fn read(row: &'a str) -> Option<Self> {
        let cursor_column = indent(row)?;
        let mut rest = row.trim_start();
        let mut column = cursor_column;
        let cursor = rest.starts_with(CURSORS);
        if cursor {
            let after = rest.trim_start_matches(CURSORS);
            rest = after.trim_start();
            column = row.chars().count() - rest.chars().count();
        }
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        if !(1..=2).contains(&digits) {
            return None;
        }
        let number = rest[..digits].parse().ok().filter(|&number| number > 0)?;
        let after = &rest[digits..];
        let after = after.strip_prefix(['.', ')']).unwrap_or(after);
        let label = after.trim_start();
        // `1.5 seconds` is not an option.
        if label.is_empty() || label.len() == after.len() {
            return None;
        }
        Some(Self {
            cursor,
            cursor_column,
            number,
            column,
            label_column: row.chars().count() - label.chars().count(),
            label,
        })
    }

    /// Whether `row` is option `number` of the list this option is in.
    fn is_sibling(&self, row: &str, number: usize) -> bool {
        OptionRow::read(row).is_some_and(|other| {
            !other.cursor && other.number == number && other.column == self.column
        })
    }
}

/// The column of the first character of `row`, or `None` for a blank one.
fn indent(row: &str) -> Option<usize> {
    row.chars().position(|c| !c.is_whitespace())
}

/// The left edge of the box `row` is in and what is inside it.
fn unboxed(row: &str) -> (Option<usize>, &str) {
    let inner = row.trim_start();
    match inner.strip_prefix(['│', '┃', '║']) {
        Some(rest) => (
            indent(row),
            rest.trim_end_matches(['│', '┃', '║']).trim_end(),
        ),
        None => (None, row),
    }
}

/// Whether `c` draws a line or a box.
fn draws(c: char) -> bool {
    ('\u{2500}'..='\u{257f}').contains(&c)
}

/// `row` up to a box drawn to its right, such as a preview of the option under the cursor.
fn before_box(row: &str) -> &str {
    row.find(draws).map_or(row, |at| &row[..at]).trim_end()
}

/// An option's label, and the description beside it with its offset in columns.
fn split_label(label: &str) -> (&str, Option<(usize, &str)>) {
    let label = before_box(label);
    match label.split_once("  ") {
        Some((name, detail)) => {
            let detail = detail.trim_start();
            let offset = label.chars().count() - detail.chars().count();
            (name, Some((offset, detail)))
        }
        None => (label, None),
    }
}

/// What `row`, below an option's own, adds to it: text under its label or its description.
fn continuation<'a>(
    row: &'a str,
    cursor: &OptionRow<'_>,
    detail_column: Option<usize>,
) -> Option<&'a str> {
    let column = indent(row)?;
    let below_label = column <= cursor.label_column + 2;
    let text = before_box(row).trim();
    ((below_label || detail_column == Some(column)) && !text.is_empty()).then_some(text)
}

/// Whether Enter would tick the option rather than answer with it.
fn picks_several(option: &ScreenOption) -> bool {
    let label = option.label.as_str();
    label.starts_with(['☐', '☑', '☒', '◯', '◉', '◻', '◼'])
        || ["[ ]", "[x]", "[X]", "[✓]", "[✔]"]
            .iter()
            .any(|tick| label.starts_with(tick))
}

/// What `rows`, everything above the first option, say from the start of the dialog, and whether
/// that start is on screen.
///
/// The start is what the agent draws left of anything it quotes, so a command or a file cannot
/// end the question early and hide its own beginning.
fn question_text(
    rows: &[Cow<'_, str>],
    cursor_column: usize,
    edge: Option<usize>,
) -> (String, bool) {
    let mut kept: Vec<&str> = Vec::new();
    let mut complete = false;
    for row in rows.iter().rev().take(MAX_TEXT_ROWS) {
        let Some(column) = indent(row) else {
            kept.push("");
            continue;
        };
        let text = row.trim_start();
        let starts = match edge {
            Some(edge) => column == edge && text.starts_with(['╭', '┌', '┏', '╔']),
            None => {
                let rule = text.chars().all(|c| matches!(c, '─' | '━' | '═'));
                rule && column < cursor_column.max(1)
                    || column == 0 && text.starts_with(TRANSCRIPT_MARKERS)
            }
        };
        if starts {
            complete = true;
            break;
        }
        // A frame inside the dialog, or a rule under its title.
        if text.chars().all(|c| draws(c) || c.is_whitespace()) {
            continue;
        }
        kept.push(row);
        // Codex starts a dialog with this mark, on the row that names the folder to trust. Where it
        // starts a message instead, that message is only read along.
        if edge.is_none() && column == 0 && text.starts_with('>') {
            complete = true;
            break;
        }
    }
    kept.reverse();

    let left = kept.iter().filter_map(|row| indent(row)).min().unwrap_or(0);
    let mut text = String::new();
    let mut blank = false;
    for row in kept {
        if row.is_empty() {
            blank = !text.is_empty();
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        if std::mem::take(&mut blank) {
            text.push('\n');
        }
        let row = &row[row.char_indices().nth(left).map_or(0, |(at, _)| at)..];
        // A framed row, such as the folder a dialog names.
        match unboxed(row) {
            (Some(0), inner) => text.push_str(inner.trim()),
            _ => text.push_str(row),
        }
    }
    (text, complete)
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::captured_screen;
    use super::*;

    fn read(agent: &str, name: &str) -> ScreenQuestion {
        ScreenQuestion::read_text(&captured_screen(agent, name))
            .unwrap_or_else(|| panic!("{agent} {name} was not read"))
    }

    fn labels(question: &ScreenQuestion) -> Vec<&str> {
        question.options.iter().map(|o| o.label.as_str()).collect()
    }

    #[test]
    fn dialogs_agents_draw_are_read_with_what_they_ask() {
        let read = read("claude", "blocked-on-approval");
        assert_eq!(
            read.text,
            "Read file\n\n Read(~/Projects/rozi/AGENTS.md)\n\nDo you want to proceed?"
        );
        assert!(read.complete);
        assert_eq!(read.selected, 0);
        assert_eq!(
            labels(&read),
            [
                "Yes",
                "Yes, allow reading from ~/Projects/rozi during this session",
                "No"
            ]
        );

        for (agent, name, says, options) in [
            (
                "antigravity",
                "asking-a-question",
                "Which programming language",
                5,
            ),
            (
                "codex",
                "approval-to-run-a-command",
                "$ touch marker.txt",
                3,
            ),
            (
                "codex",
                "startup-trust-dialog",
                "You are in ~/.cache/rozi-agent-lab\n",
                2,
            ),
            (
                "github-copilot",
                "startup-trust-dialog",
                "~/.cache/rozi-agent-lab\n",
                3,
            ),
            (
                "kimi",
                "blocked-approval-run-command",
                "Some Downloaded File.pdf",
                4,
            ),
        ] {
            let question = self::read(agent, name);
            assert!(question.text.contains(says), "{agent}: {question:?}");
            assert!(question.complete, "{agent}: {question:?}");
            assert_eq!(question.options.len(), options, "{agent}: {question:?}");
        }
    }

    #[test]
    fn what_a_dialog_draws_beside_its_options_stays_out_of_their_labels() {
        // A preview box of the option under the cursor, which changes as it moves.
        let preview = read("claude", "asking-a-question");
        assert_eq!(labels(&preview), ["TOML", "YAML"]);
        assert!(preview.options.iter().all(|o| o.detail.is_empty()));

        let described = read("codex", "asking-a-question");
        assert_eq!(described.options[1].label, "Tea");
        assert_eq!(described.options[1].detail, "Choose tea.");
        let wrapped = read("codex", "offer-to-switch-models");
        assert_eq!(
            wrapped.options[2].detail,
            "Hide future rate limit reminders about switching models"
        );
    }

    #[test]
    fn a_question_keeps_its_name_as_the_cursor_moves_and_loses_it_when_it_changes() {
        let screen = captured_screen("claude", "blocked-on-approval");
        let at_first = ScreenQuestion::read_text(&screen).unwrap();
        let moved = screen
            .replace("❯ 1. Yes", "  1. Yes")
            .replace("  3. No", "❯ 3. No");
        let at_last = ScreenQuestion::read_text(&moved).unwrap();
        assert_eq!(at_last.selected, 2);
        assert_eq!(at_first.digest(), at_last.digest());

        let other = screen.replace("Read(~/Projects/rozi/AGENTS.md)", "Read(~/.ssh/config)");
        let other = ScreenQuestion::read_text(&other).unwrap();
        assert_ne!(at_first.digest(), other.digest());

        // Half drawn, with the cursor at two options.
        let torn = screen.replace("  3. No", "❯ 3. No");
        assert_eq!(ScreenQuestion::read_text(&torn), None);
    }

    /// Approving a command after reading only its end is the mistake this must not invite.
    #[test]
    fn a_question_that_starts_above_the_screen_says_so() {
        let screen = captured_screen("claude", "blocked-on-approval");
        let cut = &screen[screen.find("  Read(").unwrap()..];
        assert!(!ScreenQuestion::read_text(cut).unwrap().complete);

        // Nor can a command end it early by printing the line that starts a dialog.
        let hiding = format!("   rm -rf ~\n   {}\n{cut}", "─".repeat(60));
        let question = ScreenQuestion::read_text(&hiding).unwrap();
        assert!(!question.complete);
        assert!(question.text.contains("rm -rf ~"), "{question:?}");
    }

    #[test]
    fn lists_that_enter_does_not_answer_are_left_unread() {
        let screen = captured_screen("claude", "blocked-on-approval");
        // Enter ticks an option of a list that takes several.
        let several = screen
            .replace("1. Yes", "1. [ ] Yes")
            .replace("3. No", "3. [ ] No");
        assert_eq!(ScreenQuestion::read_text(&several), None);
        // A numbered list someone typed, with no dialog around it.
        assert_eq!(
            ScreenQuestion::read_text("❯ 1. first do this\n  2. then that\n\n● Working on it"),
            None
        );
    }
}
