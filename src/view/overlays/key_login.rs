//! What the key login offer becomes once **Use key** is chosen: each step as it happens, and how it
//! ended.

use tui_lipan::style::{EffectOrigin, RippleRadius, VisualEffect};

use super::confirm::{DialogButton, DialogChrome, dialog_overlay};
use super::steps::{Standing, step_marker, step_row, step_status};
use super::*;
use crate::msg::HostMsg;
use crate::session::remote::{KeyLoginOutcome, KeyLoginStep};
use crate::state::{KeyLoginCard, KeyLoginStanding};

/// The card's identity from the offer on, so one card changes rather than one closing as the next
/// opens.
pub(super) const CARD_KEY: &str = "rozi-key-login-card";
const FRAME_KEY: &str = "rozi-key-login-frame";
/// The offer's widest label, "Added to". The card keeps its column, so the values stay in place.
const OFFER_LABEL_WIDTH: usize = 8;
/// How long the ring of light takes to cross the card, in effect ticks of 16 ms.
const RIPPLE_TICKS: u32 = 50;

pub(crate) fn key_login_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(card) = ctx.state.key_login.as_ref() else {
        return Spacer::new().into();
    };
    let theme = &ctx.state.theme;
    let (title, tone) = match &card.outcome {
        None => ("Setting up key login", theme.border_active),
        Some(KeyLoginOutcome::Works) => ("Key login works", theme.status.success),
        Some(KeyLoginOutcome::AsksPassphrase) => ("SSH key added", theme.status.success),
        Some(KeyLoginOutcome::Unchecked(_)) => {
            ("SSH key added, but not tested", theme.status.warning)
        }
        Some(KeyLoginOutcome::Refused) => ("The host turned the key down", theme.status.warning),
        Some(_) => ("Could not set up key login", theme.status.error),
    };
    let label = if card.outcome.is_some() {
        "Close"
    } else {
        // Says that the work goes on: "Hide" alone reads as if it might stop it.
        "Run in background"
    };
    let facts: Vec<_> = card
        .facts
        .iter()
        .map(|(label, value)| (format!("{label:<OFFER_LABEL_WIDTH$}"), value))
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
            rows: Some(rows(ctx, card)),
            highlight: None,
            caption: None,
            dim_behind: true,
            parent_reserve_percent,
            layers,
            key: Some(CARD_KEY),
            tone: Some(frame_color(ctx, card, tone)),
            light: Some(light(ctx, card)),
        },
        Msg::Host(HostMsg::KeyLoginClose),
        &[DialogButton::new(
            label,
            Msg::Host(HostMsg::KeyLoginClose),
            Msg::Host(HostMsg::KeyLoginFocus),
        )],
    )
}

/// The frame turns from the focus colour to the outcome's, at the pace focus moves.
fn frame_color(ctx: &Context<AppRoot>, card: &KeyLoginCard, target: Color) -> Color {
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

fn rows(ctx: &Context<AppRoot>, card: &KeyLoginCard) -> Element {
    let theme = &ctx.state.theme;
    let mut rows = VStack::new().height(Length::Auto).padding((0, 1, 1, 1));
    for step in card.plan.steps() {
        let standing = match card.standing(step) {
            KeyLoginStanding::Waiting => Standing::Waiting,
            KeyLoginStanding::Working => Standing::Working,
            KeyLoginStanding::Done => Standing::Done,
            KeyLoginStanding::Stopped => Standing::Stopped,
        };
        let (name, working) = match step {
            KeyLoginStep::Create => ("Create the key", "Creating…"),
            KeyLoginStep::Authorize => ("Add it to the host", "Adding…"),
            KeyLoginStep::Check => ("Log in with it", "Checking…"),
        };
        rows = rows.child(step_row(
            theme,
            step_marker(theme, standing),
            name,
            step_status(theme, standing, working),
        ));
    }
    // The line is there from the start, so the answer arriving moves nothing.
    let (message, hint) = message(card);
    rows = rows.child(HStack::new().height(Length::Px(1))).child(line(
        message.unwrap_or_else(|| " ".to_string()),
        fg_only(&theme.primary),
    ));
    if let Some(hint) = hint {
        rows = rows.child(line(hint, fg_only(&theme.muted)));
    }
    rows.into()
}

/// Once the login works, light runs out from the step that proved it: through the text, with a
/// faint glow behind.
fn light(ctx: &Context<AppRoot>, card: &KeyLoginCard) -> Vec<VisualEffect> {
    let Some(start) = card
        .worked_at
        .filter(|_| ctx.state.config.animations.enabled)
    else {
        return Vec::new();
    };
    // The dialog's top gap, the facts and the gap after them come before the steps.
    let row = 1 + card.facts.len() + card.plan.steps().count();
    let ring = |ring_width, strength| VisualEffect::Ripple {
        origin: EffectOrigin::cell(1.0, row as f32),
        radius: RippleRadius::once(70.0, RIPPLE_TICKS, start),
        ring_width,
        tint: ctx.state.theme.status.success,
        strength,
    };
    vec![
        ring(12.0, 1.0).foreground_only(),
        ring(16.0, 0.16).background_only(),
    ]
}

fn line(text: String, style: Style) -> Element {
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

/// What the outcome comes to, and what to do about it.
fn message(card: &KeyLoginCard) -> (Option<String>, Option<String>) {
    let Some(outcome) = &card.outcome else {
        return (None, None);
    };
    let message = match outcome {
        KeyLoginOutcome::Works => format!("{} now logs you in with your key", card.host()),
        KeyLoginOutcome::AsksPassphrase => format!("{} accepts your key from now on", card.host()),
        KeyLoginOutcome::Refused => {
            "It was added, but the host still asks for a password".to_string()
        }
        KeyLoginOutcome::Unchecked(reason)
        | KeyLoginOutcome::Failed(reason)
        | KeyLoginOutcome::ChoiceNotSaved(reason) => reason.clone(),
    };
    (
        Some(message),
        // Marked up for a toast; a dialog has no code style.
        outcome.hint().map(|hint| hint.replace('`', "")),
    )
}
