//! The *Pair a phone* dialog: a code to scan, with what to do beside it. It keeps its size from the
//! first look for a way in until the phone is in.

use tui_lipan::style::{EffectOrigin, RippleRadius, VisualEffect};
use tui_lipan::{KeyCapture, TransitionConfig};

use super::*;
use crate::state::{PairedPhone, PairingStage};
use crate::update::phone_pairing::Msg as PairingMsg;
use crate::view::pairing_code::{
    BESIDE, GAP, SOON, Shape, TURNS, code, fitting, smallest, time_left,
};
use crate::view::widget_keys::{phone_pairing_key, phone_pairing_keys_key};

const TITLE: &str = "Pair a phone";
/// The frame, with a column to each side of the words and a row above them, and the hints.
const CHROME: (u16, u16) = (4, 5);
const FRAME: u16 = 2;
/// How wide words without a code are.
const PROSE: u16 = 60;
/// How long the ring of light takes to cross the dialog, in effect ticks of 16 ms.
const LIGHT_TICKS: u32 = 50;

pub(crate) fn phone_pairing_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(pairing) = ctx.state.phone_pairing.as_ref() else {
        return Spacer::new().into();
    };
    let theme = &ctx.state.theme;
    let (strong, plain, muted) = (
        fg_only(&theme.primary).bold(),
        fg_only(&theme.primary),
        fg_only(&theme.muted),
    );
    let green = green(ctx, matches!(pairing.stage, PairingStage::Paired { .. }));
    let what = [
        wrapped("Scan with rozi on your phone", strong),
        wrapped("Hosts, then Add host", muted),
    ];
    match &pairing.stage {
        PairingStage::Opening => {
            // No link is this one, but nearly all are as long.
            let usual = format!("ROZI://PAIR/{}", "A7".repeat(50));
            let looking = match &pairing.host {
                Some(host) => format!("Asking {host}…"),
                None => "Looking for a way in…".to_string(),
            };
            let card = CodeCard {
                link: &usual,
                green: None,
                what,
                standing: [wrapped(&looking, muted), wrapped("", muted)],
                actions: vec![close_action("cancel")],
            };
            card.render(ctx, None)
        }
        PairingStage::Open { open, left } => {
            let soon = *left < SOON;
            let time = if soon {
                Style::new().fg(theme.status.warning)
            } else {
                muted
            };
            let place = Text::new(open.place.clone())
                .overflow(Overflow::Ellipsis)
                .style(plain);
            let copy = Msg::PhonePairing(PairingMsg::CopyLink);
            let card = CodeCard {
                link: &open.link,
                green: Some(green),
                what,
                standing: [place.into(), wrapped(&time_left(*left), time)],
                actions: vec![
                    OverlayAction::new("ctrl-y", "copy link", copy, true),
                    close_action("cancel"),
                ],
            };
            card.render(ctx, None)
        }
        PairingStage::Paired { link, phone } => {
            let good = Style::new().fg(theme.status.success).bold();
            let close = Msg::PhonePairing(PairingMsg::Close);
            let access = format!("It can sign in as {} from now on.", phone.user);
            let card = CodeCard {
                link,
                green: Some(green),
                what: [
                    wrapped(&format!("✓ {} is in", phone.name), good),
                    wrapped(&access, plain),
                ],
                standing: [wrapped("", muted), wrapped("", muted)],
                actions: vec![
                    close_action("close"),
                    OverlayAction::new("enter", "close", close, true).hide_hint(),
                ],
            };
            card.render(ctx, Some(phone))
        }
        PairingStage::RanOut => prose_dialog(
            ctx,
            "No phone answered in time, so the code is no longer valid.",
            false,
        ),
        PairingStage::Failed(why) => {
            prose_dialog(ctx, &crate::view::context_menu::capitalized(why), true)
        }
    }
}

/// How green the code is: all of it soon after a phone got in.
fn green(ctx: &Context<AppRoot>, paired: bool) -> f32 {
    let config = if paired && ctx.state.config.animations.enabled {
        TransitionConfig {
            duration: TURNS,
            ..TransitionConfig::default()
        }
    } else {
        crate::layout::anim::instant_transition()
    };
    let green = if paired { 1.0 } else { 0.0 };
    ctx.transition("rozi-phone-pairing-green", green, config)
}

struct CodeCard<'a> {
    link: &'a str,
    /// How green the code is. A spinner has its place while there is none.
    green: Option<f32>,
    /// The words above and below the code, or one after the other beside it. Always as many lines,
    /// so that the dialog keeps its size.
    what: [Element; 2],
    standing: [Element; 2],
    actions: Vec<OverlayAction>,
}

impl CodeCard<'_> {
    /// `paired` is the phone that got in by this code.
    fn render(self, ctx: &Context<AppRoot>, paired: Option<&PairedPhone>) -> Element {
        let viewport = ctx.viewport();
        let room = |(columns, rows): (u16, u16)| {
            (
                viewport.w.saturating_sub(columns),
                viewport.h.saturating_sub(rows),
            )
        };
        let found = fitting(self.link, room(CHROME), &[Shape::Beside, Shape::Stacked])
            .or_else(|| fitting(self.link, room((FRAME, FRAME)), &[Shape::Alone]));
        let padded = || VStack::new().height(Length::Auto).padding((1, 1, 0, 1));
        let Some((margin, shape)) = found else {
            let body = if paired.is_some() {
                padded().children(self.what.into_iter().chain(self.standing))
            } else {
                padded().child(self.no_room(ctx))
            };
            return dialog(ctx, prose_width(ctx), body, &self.actions, paired);
        };
        let picture = code(self.link, margin, self.green.unwrap_or_default());
        let (columns, rows) = picture.size().unwrap_or_default();
        let picture: Element = match self.green {
            Some(_) => picture.into(),
            None => {
                let spinner = Spinner::new().style(fg_only(&ctx.state.theme.accent));
                HStack::new()
                    .width(Length::Px(columns))
                    .height(Length::Px(rows))
                    .child(Center::new().child(spinner))
                    .into()
            }
        };
        let gap = || Element::from(Text::new(""));
        match shape {
            Shape::Beside => {
                let words = self.what.into_iter().chain([gap()]).chain(self.standing);
                let words = VStack::new().height(Length::Auto).children(words);
                let row = HStack::new()
                    .height(Length::Auto)
                    .align(Align::Center)
                    .gap(GAP)
                    .children([fixed(columns, picture), fixed(BESIDE, words.into())]);
                let width = columns + GAP + BESIDE + CHROME.0;
                dialog(ctx, width, padded().child(row), &self.actions, paired)
            }
            Shape::Stacked => {
                let around = [gap(), picture, gap()];
                let body = padded()
                    .align(Align::Center)
                    .children(self.what.into_iter().chain(around).chain(self.standing));
                let width = columns.max(BESIDE) + CHROME.0;
                dialog(ctx, width, body, &self.actions, paired)
            }
            // The keys work without their hints.
            Shape::Alone => {
                let actions: Vec<_> = self
                    .actions
                    .into_iter()
                    .map(OverlayAction::hide_hint)
                    .collect();
                let body = VStack::new().height(Length::Auto).child(picture);
                dialog(ctx, columns + FRAME, body, &actions, paired)
            }
        }
    }

    fn no_room(&self, ctx: &Context<AppRoot>) -> Element {
        let (columns, rows) = smallest(self.link);
        let viewport = ctx.viewport();
        let why = format!(
            "The code needs a window of {} by {} cells, and this one has {} by {}. Make it larger \
             or its text smaller, or copy the link.",
            columns + FRAME,
            rows + FRAME,
            viewport.w,
            viewport.h
        );
        wrapped(&why, Style::new().fg(ctx.state.theme.status.warning))
    }
}

/// Once a phone is in, light runs out from the words that say so.
fn light(ctx: &Context<AppRoot>, body: VStack, phone: &PairedPhone) -> Element {
    if !ctx.state.config.animations.enabled {
        return body.into();
    }
    let ring = |ring_width, strength| VisualEffect::Ripple {
        origin: EffectOrigin::CENTER,
        radius: RippleRadius::once(70.0, LIGHT_TICKS, phone.at),
        ring_width,
        tint: ctx.state.theme.status.success,
        strength,
    };
    EffectScope::new()
        .effect(ring(12.0, 1.0).foreground_only())
        .effect(ring(16.0, 0.16).background_only())
        .child(body)
        .into()
}

fn prose_dialog(ctx: &Context<AppRoot>, why: &str, failed: bool) -> Element {
    let theme = &ctx.state.theme;
    let actions = vec![
        OverlayAction::new(
            "enter",
            if failed { "try again" } else { "new code" },
            Msg::PhonePairing(PairingMsg::Again),
            true,
        ),
        close_action("close"),
    ];
    let body = VStack::new()
        .height(Length::Auto)
        .padding((1, 1, 0, 1))
        .child(wrapped(why, fg_only(&theme.primary)));
    let modal = modal(ctx, TITLE, prose_width(ctx), body.into(), &actions);
    let modal = if failed {
        crate::view::error_modal_chrome(theme, modal)
    } else {
        modal
    };
    crate::view::scripted(modal, phone_pairing_key())
}

fn prose_width(ctx: &Context<AppRoot>) -> u16 {
    PROSE.min(ctx.viewport().w)
}

fn close_action(label: &str) -> OverlayAction {
    OverlayAction::new("esc", label, Msg::PhonePairing(PairingMsg::Close), true)
}

fn dialog(
    ctx: &Context<AppRoot>,
    width: u16,
    body: VStack,
    actions: &[OverlayAction],
    paired: Option<&PairedPhone>,
) -> Element {
    let modal = match paired {
        Some(phone) => {
            let modal = modal(ctx, "Phone paired", width, light(ctx, body, phone), actions);
            let theme = &ctx.state.theme;
            crate::view::status_modal_chrome(theme, modal, theme.status.success)
        }
        None => modal(ctx, TITLE, width, body.into(), actions),
    };
    crate::view::scripted(modal, phone_pairing_key())
}

fn modal(
    ctx: &Context<AppRoot>,
    title: &str,
    width: u16,
    body: Element,
    actions: &[OverlayAction],
) -> Modal {
    let mut body = VStack::new().height(Length::Auto).child(body).child(
        KeyCapture::new()
            .tab_stop(false)
            .on_key(overlay_interceptor(ctx, actions))
            .key(phone_pairing_keys_key()),
    );
    if actions.iter().any(OverlayAction::shows_hint) {
        body = body.child(overlay_hints(ctx, actions));
    }
    let close = || Msg::PhonePairing(PairingMsg::Close);
    styled_modal(ctx, title, width)
        .animation(crate::view::animation::picker_animation_for_ctx(ctx))
        .height(Length::Auto)
        .on_close(ctx.link().callback(move |_| close()))
        .child(body)
}

/// Long words would otherwise take columns from the code.
fn fixed(columns: u16, child: Element) -> Element {
    let width = Length::Px(columns);
    let column = VStack::new().width(width).height(Length::Auto);
    column.child(child).min_width(width).max_width(width)
}

fn wrapped(text: &str, style: Style) -> Element {
    Text::new(text.to_string())
        .overflow(Overflow::Wrap)
        .style(style)
        .into()
}
