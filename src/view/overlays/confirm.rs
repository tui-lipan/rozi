use super::palette::{matching_action, overlay_action_keys};
use super::*;

/// The chips of a two-answer dialog, in the order the row draws them.
///
/// The refusal comes first and the affirmative last, where a dialog's commit belongs. The
/// affirmative is also what the dialog opens on: it is the answer the user came for, and the other
/// one is a single arrow key — or `Esc` — away.
pub(crate) const DIALOG_REFUSE: usize = 0;
pub(crate) const DIALOG_AFFIRM: usize = 1;

/// One answer in a dialog's button row.
///
/// Focus *is* the selection here, so a chip carries the message that moves focus onto it as well
/// as the one that commits it: its neighbours send the first, and `Enter`, `Space`, or a click
/// send the second.
pub(super) struct DialogButton<'a> {
    label: &'a str,
    answer: Msg,
    focus: Msg,
    /// Fill with the error accent rather than the ordinary focus highlight, for an answer that
    /// destroys something. The same signal an armed picker row and an armed prompt already use.
    destructive: bool,
}

impl<'a> DialogButton<'a> {
    pub(super) fn new(label: &'a str, answer: Msg, focus: Msg) -> Self {
        Self {
            label,
            answer,
            focus,
            destructive: false,
        }
    }

    /// Mark this answer as one that ends or destroys something.
    pub(super) fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = destructive;
        self
    }
}

/// The answer row shared by dialogs whose question has a fixed set of answers rather than a field.
///
/// Right-aligned, because the question above it is left-aligned: the eye finishes the sentence and
/// lands on the answers. The chip with focus wears the highlight a picker's selected row wears, so
/// "what `Enter` does" looks the same across the app whether it is a row or a button.
///
/// `actions` are the keys a card answers besides its buttons. Focus stays on the buttons, so they
/// listen for them.
pub(super) fn dialog_button_row(
    ctx: &Context<AppRoot>,
    close: &Msg,
    buttons: &[DialogButton<'_>],
    actions: &[OverlayAction],
) -> Element {
    let theme = &ctx.state.theme;
    // No leading gap of its own: every row above it already ends with one, and the modal's own top
    // padding covers a dialog whose question fits in the title. It is the last row, so it carries
    // the trailing gap that keeps the chips off the modal's border.
    let mut row = HStack::new()
        .height(Length::Auto)
        .padding((0, 1, 1, 1))
        .justify(Justify::End);
    for (index, button) in buttons.iter().enumerate() {
        // Wrapping, so two chips swap on either arrow and a longer row still walks end to end.
        let previous = buttons[(index + buttons.len() - 1) % buttons.len()]
            .focus
            .clone();
        let next = buttons[(index + 1) % buttons.len()].focus.clone();
        let close = close.clone();
        let answer = button.answer.clone();
        let actions = overlay_action_keys(actions);
        let key = crate::view::dialog_answer_key(index);
        // A filled chip already carries a background, so lifting the background is what reads as
        // hover on it; an unfilled one has only its text to lift.
        let hover = if ctx.has_focus_within_key(key.clone()) {
            Style::new().transform_bg(crate::view::hover_lift())
        } else {
            Style::new().transform_fg(crate::view::hover_lift())
        };
        row = row.child(crate::view::scripted(
            Button::filled(button.label)
                .style(fg_only(&theme.muted))
                .focus_style(
                    picker_selection(theme, button.destructive.then_some(theme.status.error)).row,
                )
                .hover_style(hover)
                .padding((0, 3))
                .on_click(ctx.link().callback(move |_| answer.clone()))
                // `Enter` and `Space` fall through to the button's own activation, which is what
                // fires `on_click`; only movement and the escape hatch are claimed here.
                .on_key(ctx.link().key_handler(move |key| match key.code {
                    KeyCode::Left | KeyCode::Char('h') => Some(previous.clone()),
                    KeyCode::Right | KeyCode::Char('l') => Some(next.clone()),
                    KeyCode::Esc => Some(close.clone()),
                    _ => matching_action(&actions, key),
                })),
            key,
        ));
    }
    row.into()
}

/// What the dialog has to say for itself, on the line above the answers. The scrollable and
/// spinner forms belong to the prompts that opt into them; a dialog gets the plain line.
fn dialog_caption_row(theme: &Theme, caption: PromptCaption<'_>) -> Element {
    let accent = prompt_caption_accent(theme, caption);
    HStack::new()
        .height(Length::Auto)
        .padding((0, 1, 1, 1))
        .child(
            Element::from(
                Text::new(caption.text())
                    .overflow(Overflow::Wrap)
                    .width(Length::Flex(1))
                    .style(Style::new().fg(accent).italic()),
            )
            .semantic_live(caption.live()),
        )
        .into()
}

/// The labelled values of a dialog, labels padded to one column so the values line up.
fn dialog_facts(theme: &Theme, facts: &[(&str, &str)]) -> Element {
    let label_width = facts
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or_default();
    let mut rows = VStack::new().height(Length::Auto).padding((0, 1, 1, 1));
    for (index, (label, value)) in facts.iter().enumerate() {
        let value_style = if index == 0 {
            fg_only(&theme.accent).bold()
        } else {
            fg_only(&theme.primary)
        };
        rows = rows.child(
            HStack::new()
                .height(Length::Auto)
                .child(
                    Text::new(format!("{label:<label_width$}  "))
                        .overflow(Overflow::Clip)
                        .style(fg_only(&theme.muted)),
                )
                .child(
                    Text::new(*value)
                        .overflow(Overflow::Wrap)
                        .width(Length::Flex(1))
                        .style(value_style),
                ),
        );
    }
    rows.into()
}

/// What one chosen-answer dialog differs by. The mirror of [`PromptChrome`] for a question with
/// no field: same modal, same body slots, an answer row where the input would be.
pub(super) struct DialogChrome<'a> {
    pub(super) title: &'a str,
    /// Wrapped text between the title and the answers, for a question too long to be a title.
    pub(super) detail: Option<&'a str>,
    /// Labelled values between the detail and the answers, one per row: the label muted, the value
    /// in the body colour, and the first value — the subject of the question — in the accent.
    pub(super) facts: &'a [(&'a str, &'a str)],
    /// Rows a dialog draws itself, after the facts, for a list the label and value columns do not
    /// fit, such as one item per row with a right-aligned status.
    pub(super) rows: Option<Element>,
    /// One string out of [`Self::detail`] repeated unbroken on its own line. See
    /// [`PromptChrome::highlight`].
    pub(super) highlight: Option<&'a str>,
    /// An inline caption above the hints. See [`PromptCaption`] for what each kind costs the
    /// chrome.
    pub(super) caption: Option<PromptCaption<'a>>,
    /// Fade whatever is already on screen behind this dialog. A stacked dialog always does. See
    /// [`PromptChrome::dim_behind`].
    pub(super) dim_behind: bool,
    /// When this dialog stacks on a list overlay, pin it below that overlay's top.
    pub(super) parent_reserve_percent: Option<u16>,
    /// How many cards stack between that list overlay and this dialog, counting the dialog.
    pub(super) layers: u16,
    /// The modal's identity, when it must outlive a change of title: two dialogs that share a key
    /// are one card whose content changes, rather than one card closing as another opens. `None`
    /// keys the dialog by its title.
    pub(super) key: Option<&'a str>,
    /// A status colour for the frame and title, for a dialog that reports an outcome rather than
    /// asks a question. An armed caption still wins with the error colour.
    pub(super) tone: Option<Color>,
    /// Light to play over everything inside the frame. A dialog that will want some passes an empty
    /// list until then, so its content is not remounted when the light starts.
    pub(super) light: Option<Vec<tui_lipan::style::VisualEffect>>,
}

/// Shared chrome for the dialogs answered by choosing rather than typing: the palette modal every
/// prompt wears, the same detail and caption rows, and a right-aligned answer row in place of the
/// field.
pub(super) fn dialog_overlay(
    ctx: &Context<AppRoot>,
    chrome: DialogChrome<'_>,
    close: Msg,
    buttons: &[DialogButton<'_>],
) -> Element {
    let DialogChrome {
        title,
        detail,
        facts,
        rows,
        highlight,
        caption,
        dim_behind,
        parent_reserve_percent,
        layers,
        key,
        tone,
        light,
    } = chrome;
    let theme = &ctx.state.theme;
    let mut body = VStack::new().height(Length::Auto).padding((1, 0, 0, 0));
    if let Some(detail) = detail {
        body = body.child(prompt_detail_row(theme, detail));
    }
    if !facts.is_empty() {
        body = body.child(dialog_facts(theme, facts));
    }
    if let Some(rows) = rows {
        body = body.child(rows);
    }
    if let Some(highlight) = highlight {
        body = body.child(prompt_highlight_row(theme, highlight));
    }
    // Above the answers, not below them: a rejected answer or a warning is part of the question
    // being asked again, and belongs on the reading side of the row that resolves it.
    if let Some(caption) = caption {
        body = body.child(dialog_caption_row(theme, caption));
    }
    // No hint bar. Every pill a dialog could carry names something the row already shows: the
    // highlight says what `Enter` does, the second chip says the other answer is reachable, and
    // `cancel esc` would put a second name on what the refusal chip is already offering.
    body = body.child(dialog_button_row(ctx, &close, buttons, &[]));
    let body: Element = match light {
        Some(light) => light
            .into_iter()
            .fold(EffectScope::new(), EffectScope::effect)
            .child(body)
            .into(),
        None => body.into(),
    };

    let mut modal = match parent_reserve_percent {
        Some(parent) => {
            crate::view::stack_modal(ctx, action_palette_modal(ctx, title), parent, layers)
        }
        None => action_palette_modal(ctx, title),
    }
    .on_close(ctx.link().callback(move |_| close.clone()))
    .child(body);
    if dim_behind {
        modal = modal.backdrop_style(receding_backdrop(ctx));
    }
    if caption.is_some_and(PromptCaption::arms_chrome) {
        modal = crate::view::error_modal_chrome(theme, modal);
    } else if let Some(color) = tone {
        modal = crate::view::status_modal_chrome(theme, modal, color);
    }
    match key {
        Some(key) => crate::view::scripted(modal, key),
        None => modal.key(format!("rozi-confirm-{title}")),
    }
}
