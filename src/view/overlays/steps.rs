//! The rows of a card that works through steps, shared so every such card marks them alike.

use super::*;
use crate::view::vocabulary;

/// Where a step stands: waiting, working, done, or where the work stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    Waiting,
    Working,
    Done,
    Stopped,
}

/// A step: its marker, its name, and its status right-aligned, as a picker row reads.
pub(super) fn step_row(theme: &Theme, marker: Element, name: &str, status: Span) -> Element {
    HStack::new()
        .height(Length::Px(1))
        .child(marker)
        .child(
            Text::new(name)
                .overflow(Overflow::Ellipsis)
                .width(Length::Flex(1))
                .style(fg_only(&theme.primary)),
        )
        .child(Text::from_spans([status]))
        .into()
}

/// A spinner while the step works; the session family's settled marks otherwise.
pub(super) fn step_marker(theme: &Theme, standing: Standing) -> Element {
    let glyph = |glyph: &str, style: Style| -> Element {
        Text::new(format!("{glyph} ")).style(style).into()
    };
    match standing {
        Standing::Working => HStack::new()
            .width(Length::Px(2))
            .height(Length::Px(1))
            .child(vocabulary::picker_circle_spinner(fg_only(&theme.accent)))
            .into(),
        Standing::Done => glyph("●", Style::new().fg(theme.status.success)),
        Standing::Stopped => glyph("×", Style::new().fg(theme.status.error).bold()),
        Standing::Waiting => glyph("○", fg_only(&theme.muted)),
    }
}

/// The step's status word: `working` ends with `…`, settled states do not.
pub(super) fn step_status(theme: &Theme, standing: Standing, working: &'static str) -> Span {
    let (word, style) = match standing {
        Standing::Working => (working, fg_only(&theme.muted)),
        Standing::Done => ("Done", Style::new().fg(theme.status.success)),
        Standing::Stopped => ("Failed", Style::new().fg(theme.status.error).bold()),
        Standing::Waiting => ("", fg_only(&theme.muted)),
    };
    Span::new(word).style(style)
}

/// The fill runs through the mark's own gradient, the same in every theme, over a quiet track.
pub(super) fn progress_bar(theme: &Theme, fraction: f64) -> Element {
    let (top, bottom) = (super::welcome::LOGO_TOP, super::welcome::LOGO_BOTTOM);
    ProgressBar::new(fraction)
        .progress_style(ProgressStyle::Line)
        .filled_gradient(ColorGradient::new(
            Color::Rgb(top.0, top.1, top.2),
            Color::Rgb(bottom.0, bottom.1, bottom.2),
        ))
        .empty_style(fg_only(&theme.border))
        .show_percentage(true)
        .label_style(fg_only(&theme.muted))
        .width(Length::Flex(1))
        .into()
}
