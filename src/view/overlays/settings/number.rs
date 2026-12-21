use tui_lipan::EffectPulse;

use super::super::common::HINT_PAD_X;
use super::*;
use crate::state::{SettingsNumberEditor, SettingsNumberField};
use crate::view::settings_number_slider_key;

const SETTINGS_NUMBER_WIDTH: u16 = 40;

pub(crate) fn settings_number_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(editor) = ctx.state.settings_number_editor.as_ref() else {
        return Spacer::new().into();
    };
    let controls = if editor.uses_slider() {
        percentage_controls(ctx, editor)
    } else {
        stepper_controls(ctx, editor)
    };
    let content = VStack::new()
        .height(Length::Auto)
        .padding((u16::from(ctx.viewport().h >= 20), HINT_PAD_X, 0, HINT_PAD_X))
        .child(controls);
    let footer = number_hints(ctx, editor);
    let body = VStack::new()
        .height(Length::Auto)
        .child(content)
        .child(footer);
    // Previews its value on the panes behind it, so it must not dim them.
    crate::view::stack_preview_modal(
        ctx,
        action_palette_modal(ctx, editor.title),
        ACTION_PALETTE_MAX_HEIGHT_PERCENT,
        1,
    )
    .width(Length::Px(SETTINGS_NUMBER_WIDTH))
    .on_close(ctx.link().callback(|_| Msg::CloseSettingsNumberEditor))
    .child(body)
    .key("rozi-settings-number-modal")
}

fn number_hints(ctx: &Context<AppRoot>, editor: &SettingsNumberEditor) -> Flow {
    let theme = &ctx.state.theme;
    let narrow = ctx.viewport().w < 36;
    let mut hints = hint_row();
    if editor.uses_slider() {
        if !narrow {
            hints = hints.child(hint_pill(theme, "adjust", "←/→"));
        }
        hints = hints.child(hint_pill(theme, "type", "0–9"));
    } else {
        hints = hints.child(hint_pill(theme, "step", "←/→"));
        if !narrow && editor.fields.len() > 1 {
            hints = hints.child(hint_pill(theme, "switch", "↑/↓"));
        }
    }
    hints.child(hint_button(ctx, "apply", "enter", Msg::SettingsNumberApply))
}

fn percentage_controls(ctx: &Context<AppRoot>, editor: &SettingsNumberEditor) -> Element {
    let theme = &ctx.state.theme;
    let field = &editor.fields[0];
    let invalid = editor.invalid_field.is_some();
    let (min, max) = field.bounds();
    let slider_key = settings_number_slider_key();
    let accent = fg_only(&theme.accent);
    let keys = ctx.link().key_handler(|event| match event.code {
        KeyCode::Char(digit @ '0'..='9') if event.mods.is_empty() => {
            Some(Msg::SettingsPercentType(digit))
        }
        // The slider steps by `key_step` itself.
        KeyCode::Left | KeyCode::Right => None,
        _ => number_keys(event, 0),
    });
    let slider = Slider::new(field.slider_value())
        .min(f64::from(min))
        .max(f64::from(max))
        .step(5.0)
        .key_step(1.0)
        .show_value(false)
        .style(fg_only(&theme.muted))
        .filled_track_style(accent)
        .thumb_style(accent.bold())
        .focus_thumb_style(Style::new())
        .focus_style(Style::new())
        .hover_style(Style::new())
        .hover_thumb_style(Style::new())
        .on_change(
            ctx.link()
                .callback(|value: f64| Msg::SettingsPercentChanged(value.round() as u16)),
        )
        .on_key(percentage_keys(keys))
        .key(slider_key)
        .semantic_name(field.label);
    VStack::new()
        .height(Length::Auto)
        .child(value_row(
            theme,
            editor.description().unwrap_or_default(),
            field,
            number_input(ctx, 0, field, invalid, true),
            invalid,
        ))
        .child(Spacer::new().height(Length::Px(1)))
        .child(slider)
        .child(
            HStack::new()
                .height(Length::Auto)
                .justify(Justify::SpaceBetween)
                .child(Text::new(format!("{min}%")).style(fg_only(&theme.muted)))
                .child(Text::new(format!("{max}%")).style(fg_only(&theme.muted))),
        )
        .into()
}

fn stepper_controls(ctx: &Context<AppRoot>, editor: &SettingsNumberEditor) -> Element {
    let theme = &ctx.state.theme;
    let mut controls = VStack::new().height(Length::Auto);
    for (index, field) in editor.fields.iter().enumerate() {
        let invalid = editor.invalid_field == Some(index);
        let stepper = HStack::new()
            .height(Length::Auto)
            .width(Length::Auto)
            .child(step_button(ctx, index, "−", -1, "decrease"))
            .child(number_input(ctx, index, field, invalid, false))
            .child(step_button(ctx, index, "+", 1, "increase"));
        let label = if editor.fields.len() == 1 {
            editor.description().unwrap_or_default()
        } else {
            field.label
        };
        controls = controls.child(value_row(theme, label, field, stepper.into(), invalid));
    }
    if let Some(padding) = editor.asymmetric_padding {
        controls = controls
            .child(
                Text::new(format!("Current  {}", padding_summary(padding)))
                    .style(fg_only(&theme.muted)),
            )
            .child(Text::new("Apply    Symmetric").style(fg_only(&theme.primary)));
    }
    controls.into()
}

/// `label` names a field among several, or says what a lone field's current value means.
fn value_row(
    theme: &Theme,
    label: &str,
    field: &SettingsNumberField,
    control: Element,
    invalid: bool,
) -> VStack {
    let mut value = VStack::new().height(Length::Auto).child(
        HStack::new()
            .height(Length::Auto)
            .gap(1)
            .justify(Justify::SpaceBetween)
            .child(
                Text::new(label)
                    .style(fg_only(&theme.primary))
                    .overflow(Overflow::Clip),
            )
            .child(control),
    );
    if invalid {
        value = value.child(
            HStack::new()
                .height(Length::Auto)
                .justify(Justify::End)
                .child(
                    Text::new(field.range_hint())
                        .style(Style::new().fg(theme.status.error))
                        .overflow(Overflow::Clip),
                ),
        );
    }
    value
}

fn number_input(
    ctx: &Context<AppRoot>,
    index: usize,
    field: &SettingsNumberField,
    invalid: bool,
    percentage: bool,
) -> Element {
    let theme = &ctx.state.theme;
    let input_width = if field.decimal { 8 } else { 6 };
    let (style, focus, selection) = number_input_styles(ctx, invalid);
    let keys = ctx
        .link()
        .key_handler(move |event| number_keys(event, index));
    let keys = if percentage {
        percentage_keys(keys)
    } else {
        keys
    };
    Input::bound(&field.input)
        .style(style)
        .focus_style(focus)
        .selection_style(selection)
        .suffix(field.unit)
        .suffix_style(fg_only(&theme.muted))
        .width(Length::Px(input_width + field.unit.chars().count() as u16))
        .border(false)
        .padding((0, 1))
        .on_change(
            ctx.link()
                .callback(move |event| Msg::SettingsNumberChanged(index, event)),
        )
        .key_interceptor(keys)
        .key(settings_number_field_key(index))
        .semantic_name(field.label)
}

fn number_input_styles(ctx: &Context<AppRoot>, invalid: bool) -> (Style, Style, Style) {
    let theme = &ctx.state.theme;
    let surface = theme.surface.element;
    let text = fg_only(&theme.primary).bold();
    if !invalid {
        let focus = text.bg(surface.blend_toward(theme.border_active, 0.30));
        return (
            text.bg(surface.elevate_by(0.10)),
            focus,
            theme.text_selection,
        );
    }
    let error = theme.status.error;
    let animations = ctx.state.config.animations;
    let amount = if animations.enabled && animations.focus_chrome {
        ctx.pulsing_amount(
            "settings-number-error",
            EffectPulse::new(0.06, 0.17)
                .period(std::time::Duration::from_millis(1400))
                .easing(Easing::EaseInOutCubic)
                .frame_rate(20),
        )
    } else {
        0.10.into()
    };
    let tint = ColorTransform::tint(error, amount);
    let style = text
        .bg(surface.blend_toward(error, 0.17))
        .transform_bg(tint);
    let focus = text
        .bg(surface.blend_toward(error, 0.28))
        .transform_bg(tint);
    let selection = text
        .bg(surface.blend_toward(error, 0.42))
        .transform_bg(tint);
    (style, focus, selection)
}

fn step_button(ctx: &Context<AppRoot>, index: usize, glyph: &str, step: i8, name: &str) -> Element {
    let theme = &ctx.state.theme;
    Element::from(
        Button::new(glyph)
            .variant(ButtonVariant::Filled)
            .style(fg_only(&theme.muted).bg(theme.surface.element.elevate_by(0.04)))
            .hover_style(fg_only(&theme.accent).bg(theme.surface.element.elevate_by(0.14)))
            .width(Length::Px(if ctx.viewport().w < 36 { 1 } else { 3 }))
            .padding(0)
            .focusable(false)
            .on_click(ctx.link().callback(move |_| Msg::SettingsNumberStep {
                field: index,
                direction: step,
                select_value: false,
            })),
    )
    .semantic_name(name)
}

fn percentage_keys(keys: KeyHandler) -> KeyHandler {
    KeyHandler::new(move |event| {
        matches!(event.code, KeyCode::Up | KeyCode::Down)
            || (event.mods.is_empty() && matches!(event.code, KeyCode::Char('k' | 'j')))
            || keys.handle(event)
    })
}

fn number_keys(event: KeyEvent, field: usize) -> Option<Msg> {
    if !event.mods.is_empty() {
        return None;
    }
    let step = |direction| Msg::SettingsNumberStep {
        field,
        direction,
        select_value: true,
    };
    match event.code {
        KeyCode::Enter => Some(Msg::SettingsNumberApply),
        KeyCode::Esc => Some(Msg::CloseSettingsNumberEditor),
        KeyCode::Left | KeyCode::Char('h') => Some(step(-1)),
        KeyCode::Right | KeyCode::Char('l') => Some(step(1)),
        KeyCode::Up | KeyCode::Char('k') => Some(Msg::SettingsNumberFocus(field.saturating_sub(1))),
        KeyCode::Down | KeyCode::Char('j') => Some(Msg::SettingsNumberFocus(field + 1)),
        _ => None,
    }
}
