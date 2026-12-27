//! A client-local child of the desktop HostedApp. The session only sees the updated PTY sizes.

use std::sync::Arc;

use tui_lipan::prelude::*;

use crate::{AppRoot, state::State};

mod app;
pub(crate) use app::scroll;

pub(crate) const BODY: &str = "rozi-native-guide";

pub(crate) fn can_interact(state: &State) -> bool {
    state.native_pane
        && crate::commands::normal_input_available(state)
        && state.focused_pane().is_some()
        && state.current().connection != crate::state::ConnectionState::Unreachable
        && !state.popup_is_present()
        && !state.scratch_visible
}

pub(super) fn compose(ctx: &Context<AppRoot>, workspace: Element) -> Element {
    if !ctx.state.native_pane {
        return workspace;
    }
    // Keep the workspace under the same keyed parent when the window crosses the cutoff.
    let mut row = HStack::new().child(workspace.key("rozi-native-workspace"));
    let width = ctx.state.native_pane_width(ctx.viewport());
    if width > 0 {
        let pane = if let Some(slot) = &ctx.state.native_app {
            app::pane(ctx, slot, width)
        } else {
            let props = GuideProps {
                commands: ctx.command_registry().generation(),
                interactive: can_interact(&ctx.state),
                motion: ctx.state.config.animations.enabled
                    && super::animation::desktop_effects(ctx),
            };
            tui_lipan::child(
                || Guide {
                    logo: Arc::from(include_bytes!("../../assets/logo.png").as_slice()),
                },
                props,
            )
        };
        row = row.child(
            Frame::new()
                .border(false)
                .width(Length::Px(width))
                .child(pane)
                .key("rozi-native-pane"),
        );
    }
    row.into()
}

#[derive(Clone, PartialEq)]
struct GuideProps {
    commands: u64,
    interactive: bool,
    motion: bool,
}

struct Guide {
    logo: Arc<[u8]>,
}

impl Component for Guide {
    type Properties = GuideProps;
    type State = bool;
    type Message = bool;

    fn create_state(&self, _: &GuideProps) -> bool {
        false
    }

    fn update(&mut self, focused: bool, ctx: &mut Context<Self>) -> Update {
        ctx.state = focused;
        Update::full()
    }

    fn memo_key(&self, props: &GuideProps, _: &Context<Self>) -> Option<u64> {
        Some(props.commands)
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let theme = ctx.theme();
        let focus = ctx.state && ctx.props.interactive;
        let accent = theme.border_active;
        let label = if !ctx.props.interactive {
            "  Shortcuts"
        } else if focus {
            "  Shortcuts  ·  Esc to return"
        } else {
            "  Shortcuts  ·  F6 to focus"
        };
        let title = Text::new(label)
            .style(
                Style::new()
                    .fg(if focus { theme.surface.element } else { accent })
                    .bg(if focus { accent } else { theme.surface.element })
                    .bold(),
            )
            .width(Length::Flex(1))
            .height(Length::Px(1));
        let logo = Image::from_bytes(self.logo.clone())
            .alt("rozi")
            .width(Length::Percent(100))
            .height(Length::Px(5));
        let mut body = ScrollView::new()
            .focusable(ctx.props.interactive)
            .tab_stop(false)
            .on_focus(ctx.link().callback(|_| true))
            .on_blur(ctx.link().callback(|_| false))
            .scroll_wheel(ctx.props.interactive)
            .smooth_wheel_scroll(ctx.props.motion)
            .scrollbar(ctx.props.interactive)
            .height(Length::Flex(1))
            .padding((0, 1))
            .child(logo);
        let mut groups = std::collections::BTreeMap::new();
        for entry in ctx.command_registry().entries() {
            // Help hints abbreviate prefix chords. Show one complete sequence.
            if let Some(keys) = entry.shortcuts.iter().next()
                && !entry.label.is_empty()
                && entry.id.as_str() != crate::commands::FORWARD_PREFIX_COMMAND_ID
                && !entry.id.as_str().starts_with("workspace.")
                && !entry.id.as_str().starts_with("app.")
            {
                groups
                    .entry(entry.category)
                    .or_insert_with(Vec::new)
                    .push((entry.label, keys.label()));
            }
        }
        for (category, mut commands) in groups {
            commands.sort_unstable();
            body = body.child(Text::new("")).child(
                Text::new(category.as_deref().unwrap_or("Other").to_uppercase())
                    .style(Style::new().fg(accent).bold()),
            );
            for (name, keys) in commands {
                let shortcut = Text::new(keys)
                    .style(super::fg_only(&theme.muted))
                    .width(Length::Percent(40))
                    .overflow(Overflow::Wrap);
                let label = Text::new(name)
                    .style(super::fg_only(&theme.primary))
                    .width(Length::Flex(1))
                    .overflow(Overflow::Wrap);
                body = body.child(
                    HStack::new()
                        .height(Length::Auto)
                        .gap(1)
                        .child(shortcut)
                        .child(label),
                );
            }
        }
        let content = VStack::new()
            .style(Style::new().bg(theme.surface.element))
            .child(title)
            .child(body.key(BODY));
        let mut pane = Animated::new(content).height(Length::Flex(1));
        if ctx.props.motion {
            pane = pane
                .promote_surface(true)
                .opacity(if focus { 1.0 } else { 0.88 })
                .transition(crate::layout::anim::slide_transition(
                    std::time::Duration::from_millis(150),
                ));
        }
        pane.into()
    }
}
