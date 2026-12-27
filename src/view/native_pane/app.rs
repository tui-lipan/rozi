use tui_lipan::prelude::*;

use crate::{
    AppRoot,
    config::SidebarPosition,
    ops::native_app::{
        Slot,
        wire::{Ink, Input},
    },
};

pub(crate) fn scroll(ctx: &Context<AppRoot>, event: tui_lipan::UnhandledScrollEvent) -> bool {
    let Some(app) = &ctx.state.native_app else {
        return false;
    };
    let viewport = ctx.viewport();
    let width = ctx.state.native_pane_width(viewport);
    let right = viewport.w.saturating_sub(
        ctx.state
            .dock_reserved_width(viewport, SidebarPosition::Right),
    );
    let left = right.saturating_sub(width);
    if !(left..right).contains(&event.x) || event.y == 0 || !super::can_interact(&ctx.state) {
        return false;
    }
    let _ = app.input.try_send(Input::Scroll {
        x: event.x - left,
        y: event.y - 1,
        dx: event.delta_x,
        dy: event.delta_y,
    });
    true
}

fn style(ink: &Ink) -> Style {
    let mut style = Style::new().fg(ink.fg).bg(ink.bg);
    if ink.bold {
        style = style.bold();
    }
    if ink.dim {
        style = style.dim();
    }
    if ink.italic {
        style = style.italic();
    }
    if ink.underline {
        style = style.underline();
    }
    if ink.reverse {
        style = style.reverse();
    }
    if ink.strike {
        style = style.strikethrough();
    }
    style
}

pub(super) fn pane(ctx: &Context<AppRoot>, app: &Slot, width: u16) -> Element {
    let height = ctx.viewport().h - 1;
    app.resize(width, height);
    let interactive = super::can_interact(&ctx.state);
    let focused = interactive && ctx.has_focus_within_key(super::BODY);
    let hint = if !interactive {
        ""
    } else if focused {
        "  ·  Esc to return"
    } else {
        "  ·  F6 to focus"
    };
    let theme = ctx.theme();
    let title = Text::new(format!("  {}{hint}", app.name))
        .style(
            Style::new()
                .fg(if focused {
                    theme.surface.element
                } else {
                    theme.border_active
                })
                .bg(if focused {
                    theme.border_active
                } else {
                    theme.surface.element
                })
                .bold(),
        )
        .width(Length::Flex(1))
        .height(Length::Px(1));
    let frame = app.display.clone();
    let keys = app.input.clone();
    let mut surface = CustomWidget::new(move |canvas| {
        if let Some(frame) = &frame {
            for run in &frame.screen.runs {
                canvas.text(run.x, run.y, &run.text, style(&run.ink));
            }
        } else {
            canvas.text(1, 1, "Starting…", Style::new());
        }
    })
    .revision(app.revision)
    .width(Length::Flex(1))
    .height(Length::Flex(1))
    .semantic_name(app.name.clone())
    .tab_stop(false)
    .focusable(interactive)
    .on_key(KeyHandler::new(move |key| {
        if !interactive || key.is(KeyCode::F(6)) || key.is(KeyCode::Esc) {
            return false;
        }
        let character = match key.code {
            KeyCode::Char(ch) => Some(ch),
            _ => None,
        };
        let _ = keys.try_send(Input::Key {
            binding: KeyBinding::from_key_event(key).to_source(),
            character,
        });
        true
    }));
    if interactive {
        let button = |down| {
            let tx = app.input.clone();
            Callback::new(move |event: MouseRegionEvent| {
                let _ = tx.try_send(Input::Button {
                    down,
                    x: event.local_x,
                    y: event.local_y,
                });
            })
        };
        let motion = app.input.clone();
        surface = surface
            .on_mouse_move(Callback::new(move |event: MouseMoveEvent| {
                let _ = motion.try_send(Input::Move(event.local_x, event.local_y));
            }))
            .on_mouse_down(button(true))
            .on_mouse_up(button(false));
    }
    if let Some(frame) = &app.display {
        let mut text = String::new();
        let mut row = 0;
        for run in &frame.screen.runs {
            if run.y != row {
                text.push('\n');
                row = run.y;
            }
            text.push_str(&run.text);
        }
        surface = surface.semantic_value(text);
    }
    let mut body = ZStack::new()
        .passthrough(true)
        .child(surface.key(super::BODY));
    if let Some(frame) = &app.display
        && (frame.screen.columns, frame.screen.rows) == (width, height)
    {
        for (picture, bytes) in frame.screen.pictures.iter().zip(&frame.images) {
            let image = Image::from_bytes(bytes.clone())
                .fit(ImageFit::Scale)
                .width(Length::Px(picture.columns))
                .height(Length::Px(picture.rows));
            body = body.child(
                Frame::new()
                    .border(false)
                    .padding((
                        picture.y,
                        width - picture.x - picture.columns,
                        height - picture.y - picture.rows,
                        picture.x,
                    ))
                    .child(image),
            );
        }
    }
    VStack::new()
        .child(
            Frame::new()
                .border(false)
                .height(Length::Px(1))
                .style(Style::new().bg(if focused {
                    theme.border_active
                } else {
                    theme.surface.element
                }))
                .child(title),
        )
        .child(
            Frame::new()
                .border(false)
                .height(Length::Flex(1))
                .child(body),
        )
        .into()
}
