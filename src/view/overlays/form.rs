//! Compact, labelled fields for dialogs with more than one control.
use super::*;
use tui_lipan::Form;

pub(super) struct CompactForm<'a> {
    ctx: &'a Context<AppRoot>,
    title: &'a str,
    label_width: u16,
    body: Form,
    close: Msg,
    submit: Msg,
    hints: Flow,
    shortcut: Option<fn(KeyEvent) -> Option<Msg>>,
}

impl<'a> CompactForm<'a> {
    pub(super) fn new(
        ctx: &'a Context<AppRoot>,
        title: &'a str,
        label_width: u16,
        close: Msg,
        action: &str,
        submit: Msg,
    ) -> Self {
        Self {
            ctx,
            title,
            label_width,
            body: Form::new().name(title).gap(0).padding((1, 0, 0, 0)),
            close,
            shortcut: None,
            hints: hint_row()
                .child(hint_button(ctx, action, "enter", submit.clone()))
                .child(hint_pill(&ctx.state.theme, "next field", "tab")),
            submit,
        }
    }

    pub(super) fn shortcut(mut self, handler: fn(KeyEvent) -> Option<Msg>) -> Self {
        self.shortcut = Some(handler);
        self
    }

    pub(super) fn hint(mut self, label: &str, key: &str, msg: Msg) -> Self {
        self.hints = self.hints.child(hint_button(self.ctx, label, key, msg));
        self
    }

    pub(super) fn input(
        &self,
        value: &TextInput,
        placeholder: &'static str,
        change: impl Fn(InputEvent) -> Msg + 'static,
    ) -> Input {
        let theme = &self.ctx.state.theme;
        let shortcut = self.shortcut;
        let close = self.close.clone();
        let submit = self.submit.clone();
        super::prompts::prompt_input(theme, value)
            .padding(0)
            .placeholder(placeholder)
            .placeholder_style(fg_only(&theme.muted).italic())
            .focus_placeholder_style(fg_only(&theme.muted))
            .on_change(self.ctx.link().callback(change))
            .on_key(self.ctx.link().key_handler(move |key| {
                if key.is(KeyCode::Esc) {
                    Some(close.clone())
                } else if key.code == KeyCode::Enter && !key.mods.ctrl && !key.mods.alt {
                    Some(submit.clone())
                } else {
                    shortcut.and_then(|handler| handler(key))
                }
            }))
    }

    pub(super) fn row(mut self, label: &'static str, focused: bool, control: Element) -> Self {
        let theme = &self.ctx.state.theme;
        let label_style = if focused {
            fg_only(&theme.primary).bold()
        } else {
            fg_only(&theme.muted)
        };
        self.body = self.body.child(
            HStack::new()
                .height(Length::Auto)
                .padding((0, 1, 0, 0))
                .child(
                    Text::new(if focused { "› " } else { "  " })
                        .overflow(Overflow::Clip)
                        .width(Length::Px(2))
                        .style(fg_only(&theme.accent)),
                )
                .child(
                    Text::new(label)
                        .overflow(Overflow::Clip)
                        .width(Length::Px(self.label_width))
                        .style(label_style),
                )
                .child(control.semantic_name(label)),
        );
        self
    }

    pub(super) fn warning(mut self, message: Option<&str>) -> Self {
        if let Some(message) = message {
            let text = Text::new(message)
                .overflow(Overflow::Wrap)
                .width(Length::Flex(1))
                .style(
                    Style::new()
                        .fg(self.ctx.state.theme.status.warning)
                        .italic(),
                );
            self.body = self.body.child(
                HStack::new()
                    .height(Length::Auto)
                    .padding((0, 1, 0, 1))
                    .child(
                        Element::from(text)
                            .semantic_live(tui_lipan::automation::SemanticLive::Polite),
                    ),
            );
        }
        self
    }

    pub(super) fn render(self, key: &'static str) -> Element {
        super::prompts::action_palette(
            self.ctx,
            self.title,
            key,
            self.close,
            self.body.child(self.hints),
            60,
        )
    }
}
