//! Reading the options an agent's dialog offers, so the user can answer it from somewhere else.
//!
//! Many agents draw the same shape: what they ask, then a list with a cursor at one option, mostly
//! numbered, then a line naming the keys. OpenCode draws a row of buttons instead. Anything else is
//! left unread, and so is a list Enter would not pick from. The caller has already settled that the
//! agent is waiting for an answer.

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
/// The rows OpenCode gives a dialog with buttons, its padding included. It cuts what does not fit.
const BUTTON_DIALOG_ROWS: usize = 15;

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
    pub axis: Axis,
}

/// Which way the options lie, and so which arrows move between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Axis {
    Down,
    Across,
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
        let rows = colored_rows(snapshot);
        // First, since a command or an edit above the buttons can quote a list.
        match ButtonKeys::find(&rows) {
            Some(keys) => buttons(&rows, keys),
            None => Self::read_text(&super::logical_screen_text(snapshot)),
        }
    }

    fn read_text(screen: &str) -> Option<Self> {
        let rows: Vec<&str> = screen.split('\n').map(str::trim_end).collect();
        Self::read_numbered(&rows).or_else(|| Self::read_unnumbered(&rows))
    }

    fn read_numbered(rows: &[&str]) -> Option<Self> {
        let cursor_row = rows
            .iter()
            .rposition(|row| OptionRow::read(unboxed(row).1).is_some_and(|row| row.cursor))?;
        // A dialog in a box has its edge on every row. Blank it, keeping the columns.
        let edge = unboxed(rows[cursor_row]).0;
        let rows = without_edge(rows, edge);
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
            axis: Axis::Down,
        })
    }

    /// A list whose options are only told apart by the row and column they are at, so every row of
    /// it has to look like an option.
    fn read_unnumbered(rows: &[&str]) -> Option<Self> {
        let cursor_row = rows
            .iter()
            .rposition(|row| cursor_label(unboxed(row).1).is_some())?;
        let edge = unboxed(rows[cursor_row]).0;
        let rows = without_edge(rows, edge);
        let (cursor_column, column) = cursor_label(&rows[cursor_row])?;
        let is_option = |row: usize| rows.get(row).is_some_and(|row| indent(row) == Some(column));
        let first = (0..cursor_row)
            .rev()
            .take_while(|&row| is_option(row))
            .last()
            .unwrap_or(cursor_row);
        let last = (cursor_row + 1..rows.len())
            .take_while(|&row| is_option(row))
            .last()
            .unwrap_or(cursor_row);

        let options = rows[first..=last]
            .iter()
            .map(|row| {
                let label: &str = &row[row.char_indices().nth(column)?.0..];
                // The rest of a wrapped label would pass for an option of its own, and arrows
                // beside an option change what picking it means.
                let plain = label.starts_with(|c: char| c.is_alphabetic() && !c.is_lowercase());
                if !plain || label.contains(['←', '→']) {
                    return None;
                }
                let (label, detail) = split_label(label);
                Some(ScreenOption {
                    label: label.to_owned(),
                    detail: detail.map_or_else(String::new, |(_, detail)| detail.to_owned()),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let below: Vec<String> = rows[last + 1..]
            .iter()
            .filter(|row| !row.trim().is_empty())
            .map(|row| row.to_lowercase())
            .collect();
        let picks = below
            .iter()
            .any(|row| row.contains("enter") || row.contains('↵'));
        if options.len() < 2 || below.len() > MAX_ROWS_BELOW || !picks {
            return None;
        }

        let (mut text, mut complete) = question_text(&rows[..first], cursor_column, edge);
        if complete && !text.contains('\n') && edge.is_none() {
            // Kiro rules off `shell requires approval` from the command it is about.
            let start = rows[..first].iter().rposition(|row| is_rule(row));
            let (about, whole) = question_text(&rows[..start.unwrap_or(0)], cursor_column, edge);
            complete = whole && !about.is_empty();
            if !about.is_empty() {
                text = format!("{about}\n\n{text}");
            }
        }
        (!text.is_empty()).then_some(Self {
            text,
            complete,
            options,
            selected: cursor_row - first,
            axis: Axis::Down,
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

/// `rows` with the edge of the box they are in blanked, keeping the columns.
fn without_edge<'a>(rows: &[&'a str], edge: Option<usize>) -> Vec<Cow<'a, str>> {
    rows.iter()
        .map(|row| match unboxed(row) {
            (Some(column), inner) if edge == Some(column) => {
                Cow::Owned(format!("{:width$}{inner}", "", width = column + 1))
            }
            _ => Cow::Borrowed(*row),
        })
        .collect()
}

/// The columns of the cursor in `row` and of the label it is at.
fn cursor_label(row: &str) -> Option<(usize, usize)> {
    let cursor_column = indent(row)?;
    let label = row.trim_start().strip_prefix(CURSORS)?;
    let name = label.trim_start();
    (!name.is_empty() && name.len() < label.len())
        .then(|| (cursor_column, row.chars().count() - name.chars().count()))
}

/// A row of the screen, each character with its background.
type ColoredRow = Vec<(char, Option<tui_lipan::style::Paint>)>;

fn colored_rows(snapshot: &tui_lipan::TerminalRenderSnapshot) -> Vec<ColoredRow> {
    snapshot
        .color_lines
        .iter()
        .map(|spans| {
            spans
                .iter()
                .flat_map(|span| span.content.chars().map(|c| (c, span.style.bg)))
                .collect()
        })
        .collect()
}

/// Where a dialog with buttons names its keys, `⇆ select  enter confirm`.
struct ButtonKeys {
    row: usize,
    /// The column of the dialog's left edge.
    edge: usize,
    start: usize,
    end: usize,
}

impl ButtonKeys {
    fn find(rows: &[ColoredRow]) -> Option<Self> {
        const CONFIRM: &str = "enter confirm";
        let blank = |row: &ColoredRow| row.iter().all(|(c, _)| c.is_whitespace());
        let mut below = 0;
        for (at, row) in rows.iter().enumerate().rev() {
            let text: String = row.iter().map(|&(c, _)| c).collect();
            let edge = indent(&text).filter(|_| text.trim_start().starts_with('┃'));
            if let Some(edge) = edge
                && let Some(select) = text.find('⇆')
                && let Some(enter) = text[select..].find("enter")
            {
                // A pane with little room for them cuts the last word short.
                let enter = select + enter;
                let shown = text[enter..].chars().zip(CONFIRM.chars());
                let shown = shown.take_while(|(shown, whole)| shown == whole).count();
                let column = |byte: usize| text[..byte].chars().count();
                return Some(Self {
                    row: at,
                    edge,
                    start: column(select),
                    end: column(enter) + shown,
                });
            }
            below += usize::from(!blank(row));
            if below > MAX_ROWS_BELOW {
                return None;
            }
        }
        None
    }
}

/// The labels in `cells` and their backgrounds, without the keys that may follow them.
fn button_labels(cells: &[(char, Option<tui_lipan::style::Paint>)]) -> Vec<Button> {
    let mut found: Vec<Button> = Vec::new();
    let mut gap = 2;
    for &(c, background) in cells {
        if c.is_whitespace() {
            gap += 1;
            continue;
        }
        match found.last_mut() {
            Some((label, _)) if gap < 2 => {
                label.extend(std::iter::repeat_n(' ', gap));
                label.push(c);
            }
            _ => found.push((c.to_string(), background)),
        }
        gap = 0;
    }
    // `ctrl+f fullscreen` is the first of the keys.
    found.retain(|(label, _)| !label.ends_with("fullscreen") && !label.ends_with("minimize"));
    found
}

type Button = (String, Option<tui_lipan::style::Paint>);

/// The question above a row of buttons, as OpenCode and its fork Kilo draw it.
///
/// Only its color tells which button Enter would press, so this is the one whose background no
/// other has. Two buttons leave that open.
fn buttons(rows: &[ColoredRow], keys: ButtonKeys) -> Option<ScreenQuestion> {
    let edge = keys.edge;
    let inside = |row: &ColoredRow| row.get(edge).is_some_and(|&(c, _)| c == '┃');

    // A narrow pane has the keys below the buttons instead of beside them.
    let mut found = button_labels(&rows[keys.row][edge + 1..keys.start]);
    let beside = !found.is_empty();
    let mut button_row = keys.row;
    if !beside {
        button_row = (0..keys.row)
            .rev()
            .take_while(|&row| inside(&rows[row]))
            .find(|&row| {
                rows[row][edge + 1..]
                    .iter()
                    .any(|(c, _)| !c.is_whitespace())
            })?;
        found = button_labels(&rows[button_row][edge + 1..]);
    }
    if found.len() < 3 {
        return None;
    }
    let selected = (0..found.len()).find(|&at| {
        let mut others = found.iter().enumerate().filter(|&(other, _)| other != at);
        let (_, (_, usual)) = others.next().expect("three buttons");
        found[at].1 != *usual && others.all(|(_, (_, background))| background == usual)
    })?;

    // What is right of the dialog, such as the sidebar, is no part of it.
    let width = if beside { keys.end } else { usize::MAX };
    let mut above: Vec<String> = rows[..button_row]
        .iter()
        .rev()
        .take_while(|row| inside(row))
        .map(|row| {
            let row = row.iter().take(width).skip(edge + 1);
            row.map(|&(c, _)| c)
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    above.reverse();
    // The top of the box, and not any row like it that the agent quotes.
    let started = above
        .iter()
        .find(|row| !row.is_empty())
        .is_some_and(|row| row.trim_start().starts_with('△'));
    // With the buttons and the padding below them.
    let height = above.len() + (keys.row - button_row) + 2;
    let left = above.iter().filter_map(|row| indent(row)).min()?;
    let mut lines: Vec<String> = Vec::new();
    for row in &above {
        let line: String = row.chars().skip(left).collect();
        if !line.is_empty() || lines.last().is_some_and(|line| !line.is_empty()) {
            lines.push(line);
        }
    }
    let text = lines.join("\n").trim_end().to_owned();
    (!text.is_empty()).then(|| ScreenQuestion {
        text,
        complete: started && height < BUTTON_DIALOG_ROWS,
        options: found
            .into_iter()
            .map(|(label, _)| ScreenOption {
                label,
                detail: String::new(),
            })
            .collect(),
        selected,
        axis: Axis::Across,
    })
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

/// Whether `row` is nothing but a line across.
fn is_rule(row: &str) -> bool {
    let row = row.trim();
    !row.is_empty() && row.chars().all(|c| matches!(c, '─' | '━' | '═'))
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
                is_rule(text) && column < cursor_column.max(1)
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
    fn lists_without_numbers_are_read_by_where_their_options_are() {
        let trust = read("claude", "startup-trust-dialog-unnumbered");
        assert_eq!(labels(&trust), ["No, exit", "Yes, I trust this folder"]);
        assert_eq!((trust.selected, trust.complete), (0, true));
        assert!(trust.text.contains("~/.cache/rozi-agent-lab"), "{trust:?}");

        let trust = read("antigravity", "startup-trust-dialog");
        assert_eq!(labels(&trust), ["Yes, I trust this folder", "No, exit"]);

        // Its command is above the line that starts the dialog.
        let shell = read("kiro", "blocked-approval-shell");
        assert_eq!(
            labels(&shell),
            [
                "Yes, single permission",
                "Trust, always allow in this session",
                "No (Tab to edit)"
            ]
        );
        assert!(shell.complete);
        assert!(shell.text.contains("rm ~/.cache/rozi-agent-lab/README.md"));
        assert!(shell.text.ends_with("\n\nshell requires approval"));
        let screen = captured_screen("kiro", "blocked-approval-shell");
        let cut = &screen[screen.find("rozi-agent-lab/README.md").unwrap()..];
        assert!(!ScreenQuestion::read_text(cut).unwrap().complete);

        // The rest of a label is no option of its own.
        let wrapped = screen.replace("always allow in", "always allow\n   in");
        assert_eq!(ScreenQuestion::read_text(&wrapped), None);
    }

    /// The captures have no color, so this adds what OpenCode's source gives the buttons.
    #[test]
    fn a_row_of_buttons_is_read_by_the_color_of_the_one_in_focus() {
        let read = |screen: &str, columns: u16| {
            let mut terminal = tui_lipan::TerminalScreen::new(60, columns, 0);
            terminal.process_bytes(screen.trim_end().replace('\n', "\r\n").as_bytes());
            ScreenQuestion::read(&terminal.render_snapshot())
        };
        let focus = |screen: &str, label: &str| {
            screen.replace(
                &format!(" {label} "),
                &format!("\x1b[48;2;250;180;40m {label} \x1b[0m"),
            )
        };
        for agent in ["opencode", "kilo"] {
            let screen = captured_screen(agent, "blocked-permission-required");
            assert_eq!(read(&screen, 140), None, "{agent}: nothing is in focus");
            let first = read(&focus(&screen, "Allow once"), 140).unwrap();
            // Not to the end, since scrubbing a path moved Kilo's sidebar into its last row.
            assert!(
                first.text.starts_with(
                    "△ Permission required\n  ← Access external directory ~/Downloads\n\nPatterns\n\n- ~/Downloads/*"
                ),
                "{agent}: {first:?}"
            );
            assert!(
                !first.text.contains("rozi-agent-lab"),
                "{agent}: the sidebar"
            );
            assert!(first.complete, "{agent}");
            assert_eq!(labels(&first), ["Allow once", "Allow always", "Reject"]);
            let last = read(&focus(&screen, "Reject"), 140).unwrap();
            assert_eq!((first.selected, last.selected), (0, 2), "{agent}");
            assert_eq!(first.digest(), last.digest(), "{agent}");
        }

        let narrow = "  ┃\n  ┃  △ Permission required\n  ┃    # Remove the build\n  ┃\n  ┃  $ rm -rf target\n  ┃\n  ┃\n  ┃   Allow once   Allow always   Reject\n  ┃\n  ┃  ⇆ select  enter confirm\n  ┃";
        let question = read(&focus(narrow, "Allow always"), 60).unwrap();
        assert_eq!(question.selected, 1);
        assert!(question.complete && question.text.contains("$ rm -rf target"));

        // As OpenCode 2 and Kilo 7 draw it at 74, 84 and 124 columns, the last with a sidebar.
        let wrapped = narrow
            .replace("┃  ⇆", "┃  ctrl+f fullscreen  ⇆")
            .replace("Reject\n", "Reject \n");
        let row = |end: &str| {
            let keys = format!("Reject  ctrl+f fullscreen  ⇆ select  {end}");
            narrow
                .replace("Reject\n  ┃\n  ┃  ⇆ select  enter confirm", &keys)
                .replace("target\n", &format!("target{:70}LSP\n", ""))
        };
        for screen in [
            wrapped,
            row("enter confi"),
            row("enter con      /proj:master"),
        ] {
            let question = read(&focus(&screen, "Reject"), 124).unwrap();
            assert_eq!(labels(&question), ["Allow once", "Allow always", "Reject"]);
            assert_eq!((question.selected, question.complete), (2, true));
            assert!(question.text.ends_with("$ rm -rf target"), "{question:?}");
        }

        // What the command quotes is no list to pick from, whatever the buttons are.
        for quote in ["> Careful\n  ┃    Read this", "> 1. Yes\n  ┃    2. No"] {
            let quoting = narrow.replace("$ rm -rf target", quote);
            let question = read(&focus(&quoting, "Allow once"), 60).unwrap();
            assert_eq!(labels(&question), ["Allow once", "Allow always", "Reject"]);
            let confirming =
                quoting.replace("Allow once   Allow always   Reject", "Confirm   Cancel");
            assert_eq!(read(&focus(&confirming, "Confirm"), 60), None);
        }

        // It cuts a long command without a mark, and a command cannot pass for the dialog's start.
        let command = "  ┃  $ rm -rf target\n";
        let long = narrow.replace(command, &command.repeat(9));
        let question = read(&focus(&long, "Allow once"), 60).unwrap();
        assert!(!question.complete);
        let hiding = narrow.replace(command, &format!("{command}  ┃  △ Permission required\n"));
        let question = read(&focus(&hiding, "Allow once"), 60).unwrap();
        assert!(question.text.contains("$ rm -rf target"), "{question:?}");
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
        // Space ticks these, and arrows change how far this one reaches.
        for (agent, name) in [
            ("cursor", "asking-a-question"),
            ("devin", "approval-to-run-a-command"),
        ] {
            assert_eq!(
                ScreenQuestion::read_text(&captured_screen(agent, name)),
                None
            );
        }
        // A numbered list someone typed, with no dialog around it.
        assert_eq!(
            ScreenQuestion::read_text("❯ 1. first do this\n  2. then that\n\n● Working on it"),
            None
        );
    }
}
