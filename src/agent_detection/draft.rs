//! Reading whether an agent's prompt holds text its user has not sent.
//!
//! Text typed into a prompt joins whatever it already holds, and Enter sends both. Only Claude
//! Code's and Codex's prompts are read. Both draw their own hints dim and typed text not.

use tui_lipan::style::Span;

/// Hints Claude draws in its prompt that are not always dim.
const CLAUDE_HINTS: [&str; 2] = [
    "describe a task for a new session",
    "Press up to edit queued messages",
];

/// Whether the prompt of `agent` on `snapshot` holds typed text. False when it shows no prompt.
pub(crate) fn holds_draft(agent: &str, snapshot: &tui_lipan::TerminalRenderSnapshot) -> bool {
    let rows = &snapshot.color_lines;
    match agent {
        "claude" => claude_prompt(rows).is_some_and(|prompt| {
            let typed = typed_text(prompt, '❯');
            !typed.is_empty() && !CLAUDE_HINTS.contains(&typed.as_str())
        }),
        "codex" => codex_prompt(rows).is_some_and(|prompt| !typed_text(prompt, '›').is_empty()),
        _ => false,
    }
}

/// The rows between Claude's last two dividers. A draft taller than the screen pushes the upper
/// divider off it, and then everything above the lower one is the draft.
fn claude_prompt(rows: &[Vec<Span>]) -> Option<&[Vec<Span>]> {
    let divider = |row: &Vec<Span>| row_text(row).starts_with("────────");
    let bottom = rows.iter().rposition(divider)?;
    let footer = rows[bottom + 1..]
        .iter()
        .filter(|row| !row_text(row).trim().is_empty());
    if footer.count() >= super::FOOTER_ROWS {
        return None;
    }
    let Some(top) = rows[..bottom].iter().rposition(divider) else {
        return Some(&rows[..bottom]);
    };
    let prompt = &rows[top + 1..bottom];
    // `!` replaces the `❯` while the prompt takes a shell command.
    row_text(prompt.first()?)
        .trim_start()
        .starts_with(['❯', '!'])
        .then_some(prompt)
}

/// Codex's prompt: the last row starting with `›` on a shaded background, and the rows below it
/// on the same one. Sent prompts in the transcript look alike but have a dim `›`, and a dialog's
/// choices have no shading.
fn codex_prompt(rows: &[Vec<Span>]) -> Option<&[Vec<Span>]> {
    let start = rows
        .iter()
        .rposition(|row| row_text(row).starts_with('›'))?;
    let marker = rows[start].iter().find(|span| !span.content.is_empty())?;
    let background = marker.style.bg?;
    if marker.style.dim == Some(true) {
        return None;
    }
    let shaded = |row: &&Vec<Span>| {
        let first = row.iter().find(|span| !span.content.is_empty());
        first.is_some_and(|span| span.style.bg == Some(background))
    };
    let height = rows[start..].iter().take_while(shaded).count();
    Some(&rows[start..start + height])
}

/// What `prompt` holds besides its `marker`, dim hints, and the cell under a drawn cursor, which
/// can be the first of a hint.
fn typed_text(prompt: &[Vec<Span>], marker: char) -> String {
    let typed: String = prompt
        .iter()
        .flatten()
        .filter(|span| span.style.dim != Some(true) && span.style.reverse != Some(true))
        .map(|span| span.content.as_ref())
        .collect();
    let typed = typed.trim();
    typed.strip_prefix(marker).unwrap_or(typed).trim().into()
}

fn row_text(row: &[Span]) -> String {
    row.iter().map(|span| span.content.as_ref()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "────────────────────────────────────────";

    fn holds(agent: &str, screen: &str) -> bool {
        let mut terminal = tui_lipan::TerminalScreen::new(12, 60, 0);
        terminal.process_bytes(screen.replace('\n', "\r\n").as_bytes());
        holds_draft(agent, &terminal.render_snapshot())
    }

    #[test]
    fn only_typed_text_in_claudes_prompt_is_a_draft() {
        let claude = |prompt: &str| {
            let sent = "❯ an earlier prompt\n● Done.\n";
            holds(
                "claude",
                &format!("{sent}{RULE}\n{prompt}\n{RULE}\n  1 shell"),
            )
        };
        for empty in [
            "❯\u{a0}",
            "❯ \x1b[2mTry \"fix lint errors\"\x1b[0m",
            "❯ \x1b[7mT\x1b[0;2mry \"fix lint errors\"\x1b[0m",
            "❯ Press up to edit queued messages",
        ] {
            assert!(!claude(empty), "{empty:?}");
        }
        for typed in ["❯ test", "❯\n  second line", "! ls", "❯ a\x1b[7mb\x1b[0m"] {
            assert!(claude(typed), "{typed:?}");
        }
        let tall = "a line of a tall draft\n".repeat(20);
        assert!(claude(&format!("❯ {tall}")));
        // A dialog has no prompt to hold a draft.
        assert!(!claude(" Do you want to proceed?\n ❯ 1. Yes\n   2. No"));
    }

    /// Styled as Codex 0.17x draws it, read from live panes.
    #[test]
    fn only_typed_text_in_codexs_prompt_is_a_draft() {
        const SHADE: &str = "\x1b[0;48;2;35;40;57m";
        let sent = "\x1b[1;2;48;2;45;50;66m› \x1b[22man earlier prompt \x1b[0m\n\n• Done.\n\n";
        let codex = |prompt: &str| {
            let marker = format!("{SHADE}\x1b[1m›{SHADE} ");
            holds(
                "codex",
                &format!("{sent}{marker}{prompt}\x1b[0m\n\n  GPT-6.1-Sol medium"),
            )
        };
        assert!(!codex(&format!(
            "\x1b[2mAsk Codex to do anything{SHADE}   "
        )));
        assert!(codex("test   "));
        assert!(codex(&format!("\n{SHADE}  second line")));
        // With the prompt gone, neither a sent prompt nor a dialog's choice passes for one.
        assert!(!holds("codex", sent));
        assert!(!holds(
            "codex",
            &format!("{sent}› 1. Yes, proceed\n  2. No")
        ));
    }
}
