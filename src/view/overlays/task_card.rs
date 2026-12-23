//! What a dialog becomes while its answer is carried out: see [`TaskCard`].

use tui_lipan::style::{EffectOrigin, RippleRadius, VisualEffect};

use super::confirm::{DialogButton, DialogChrome, dialog_overlay};
use super::steps::{Standing, progress_bar, step_marker, step_row, step_status};
use super::*;
use crate::msg::HostMsg;
use crate::state::{TaskCard, TaskEndKind, TaskStanding};

/// The card's identity from the question on, so one card changes rather than one closing as the
/// next opens. The question has to be drawn under it too.
pub(super) const CARD_KEY: &str = "rozi-task-card";
const FRAME_KEY: &str = "rozi-task-frame";
/// How long the ring of light takes to cross the card, in effect ticks of 16 ms.
const LIGHT_TICKS: u32 = 50;

pub(crate) fn task_card_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(card) = ctx.state.task_card.as_ref() else {
        return Spacer::new().into();
    };
    let theme = &ctx.state.theme;
    let (title, tone, label) = match &card.end {
        // Says that the work goes on: "Hide" alone reads as if it might stop it.
        None => (card.title, theme.border_active, "Run in background"),
        Some(end) => {
            let tone = match end.kind {
                TaskEndKind::Worked { .. } | TaskEndKind::Noted => theme.status.success,
                TaskEndKind::Warned => theme.status.warning,
                TaskEndKind::Failed => theme.status.error,
            };
            (end.title, tone, "Close")
        }
    };
    let facts: Vec<_> = card
        .facts
        .iter()
        .map(|(label, value)| (format!("{label:<width$}", width = card.label_width), value))
        .collect();
    let facts: Vec<_> = facts
        .iter()
        .map(|(label, value)| (label.as_str(), value.as_str()))
        .collect();
    let (parent_reserve_percent, layers) = super::prompts::askpass_stack(ctx);
    dialog_overlay(
        ctx,
        DialogChrome {
            title,
            detail: None,
            facts: &facts,
            rows: Some(rows(theme, card)),
            highlight: None,
            caption: None,
            dim_behind: true,
            parent_reserve_percent,
            layers,
            key: Some(CARD_KEY),
            tone: Some(frame_color(ctx, card, tone)),
            light: Some(light(ctx, card)),
        },
        Msg::Host(HostMsg::TaskClose),
        &[DialogButton::new(
            label,
            Msg::Host(HostMsg::TaskClose),
            Msg::Host(HostMsg::TaskFocus),
        )],
    )
}

/// The frame turns from the focus colour to the outcome's, at the pace focus moves.
fn frame_color(ctx: &Context<AppRoot>, card: &TaskCard, target: Color) -> Color {
    // As with pane chrome, a colour the terminal's palette owns cannot be blended.
    if !crate::ops::theme::chrome_color_animates(target) {
        return target;
    }
    ctx.transition(
        format!("{FRAME_KEY}-{}", card.session),
        target,
        crate::view::animation::focus_chrome_transition_config(ctx),
    )
}

fn rows(theme: &Theme, card: &TaskCard) -> Element {
    let mut rows = VStack::new().height(Length::Auto).padding((0, 1, 1, 1));
    for (index, step) in card.steps.iter().enumerate() {
        let standing = match card.standing(index) {
            TaskStanding::Waiting => Standing::Waiting,
            TaskStanding::Working => Standing::Working,
            TaskStanding::Done => Standing::Done,
            TaskStanding::Stopped => Standing::Stopped,
        };
        let marker = step_marker(theme, standing);
        rows = rows.child(match card.progress {
            Some((done, total)) if standing == Standing::Working && total > 0 => {
                progress_row(theme, marker, step.name, done, total)
            }
            _ => step_row(
                theme,
                marker,
                step.name,
                step_status(theme, standing, step.working),
            ),
        });
    }
    // The line is there from the start, so the end arriving moves nothing.
    let message = card.end.as_ref().map_or(" ", |end| end.message.as_str());
    rows = rows
        .child(HStack::new().height(Length::Px(1)))
        .child(line(message, fg_only(&theme.primary)));
    if let Some(hint) = card.end.as_ref().and_then(|end| end.hint.as_deref()) {
        rows = rows.child(line(hint, fg_only(&theme.muted)));
    }
    rows.into()
}

fn progress_row(theme: &Theme, marker: Element, name: &str, done: u64, total: u64) -> Element {
    HStack::new()
        .height(Length::Px(1))
        .child(marker)
        .child(Text::new(format!("{name}  ")).style(fg_only(&theme.primary)))
        .child(progress_bar(
            theme,
            (done as f64 / total as f64).clamp(0.0, 1.0),
        ))
        .child(
            Text::new(format!("  {}", crate::platform::progress::bytes(done)))
                .style(fg_only(&theme.muted)),
        )
        .into()
}

fn line(text: &str, style: Style) -> Element {
    HStack::new()
        .height(Length::Auto)
        .child(
            Text::new(text)
                .overflow(Overflow::Wrap)
                .width(Length::Flex(1))
                .style(style),
        )
        .into()
}

/// Once it worked, light runs out from the step that proved it: through the text, with a faint
/// glow behind.
fn light(ctx: &Context<AppRoot>, card: &TaskCard) -> Vec<VisualEffect> {
    let Some(TaskEndKind::Worked { at }) = card.end.as_ref().map(|end| end.kind) else {
        return Vec::new();
    };
    if !ctx.state.config.animations.enabled {
        return Vec::new();
    }
    // The dialog's top gap, the facts and the gap after them come before the steps.
    let row = 1 + card.facts.len() + card.steps.len();
    let ring = |ring_width, strength| VisualEffect::Ripple {
        origin: EffectOrigin::cell(1.0, row as f32),
        radius: RippleRadius::once(70.0, LIGHT_TICKS, at),
        ring_width,
        tint: ctx.state.theme.status.success,
        strength,
    };
    vec![
        ring(12.0, 1.0).foreground_only(),
        ring(16.0, 0.16).background_only(),
    ]
}
