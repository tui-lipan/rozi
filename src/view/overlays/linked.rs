use tui_lipan::{KeyCapture, SearchEntry};

use super::*;
use crate::control::LinkedPaneRef;
use crate::msg::{LinkedInput, LinkedMsg};
use crate::ops::linked::{GRID_KEYS, INPUT, PICKER};
use crate::state::{Attachment, LinkedGrid, LinkedWorkspace, Pane, State};

fn session_label(state: &State, source: &Attachment) -> String {
    crate::state::AgentPickerTab::Session {
        session: source
            .session_name
            .clone()
            .unwrap_or_else(|| "Temporary".into()),
        target: source.remote_target.clone(),
    }
    .label(state)
}

pub(crate) fn picker(ctx: &Context<AppRoot>) -> Element {
    let state = &ctx.state;
    let mut sources: Vec<_> = state.background.values().collect();
    sources.sort_by_key(|source| session_label(state, source));
    let groups = std::iter::once(state.current())
        .chain(sources)
        .filter_map(|source| {
            let session = session_label(state, source);
            let instance = source.session_instance.as_ref()?;
            let mut rows = Vec::new();
            for (index, workspace) in source.workspaces.iter().enumerate() {
                for pane in &workspace.panes {
                    let Some(launch) = pane.link_launch.filter(|launch| *launch != 0) else {
                        continue;
                    };
                    let link = LinkedPaneRef {
                        launch,
                        session_instance: instance.clone(),
                        pane_id: pane.id,
                        generation: pane.pty_generation,
                    };
                    if state.linked.links.contains(&link) || state.linked_screen(&link).is_err() {
                        continue;
                    }
                    let title = pane.titlebar_title(source.remote_target.is_some());
                    let label = format!("{} · pane {}", index + 1, pane.id);
                    rows.push(SearchEntry::Item(
                        SearchItem::new(title, link)
                            .aliases(vec![session.clone()])
                            .description(picker_description(label)),
                    ));
                }
            }
            (!rows.is_empty()).then_some((session, rows))
        });
    OverlayPalette::new(
        "Link a pane",
        PICKER,
        Msg::Linked(LinkedMsg::CancelPick),
        80,
    )
    .nested(1)
    .placeholder("Search open sessions and panes…")
    .entries(search_entries_with_groups(groups))
    .preserve_groups(true)
    .empty_text("No matching panes. Open a session with linked pane support or try another search.")
    .item_key(|item| Arc::from(format!("{:?}", item.value)))
    .on_activate(ctx.link().callback(|event: SearchEvent<LinkedPaneRef>| {
        Msg::Linked(LinkedMsg::Add(event.item.value))
    }))
    .render(ctx)
}

pub(crate) fn grid(ctx: &Context<AppRoot>) -> Element {
    let linked = &ctx.state.linked;
    let viewport = ctx.viewport();
    let grid = LinkedGrid::new(linked, viewport.w, viewport.h);
    let actions = actions(&ctx.state, &grid);
    let mut tiles = VStack::new().height(Length::Flex(1));
    if linked.links.is_empty() {
        tiles = tiles.child(
            Text::new("Add panes from open sessions").style(fg_only(&ctx.state.theme.muted)),
        );
    }
    for row in linked.links[grid.first..grid.end].chunks(grid.cols) {
        let mut strip = HStack::new().height(Length::Px(grid.height));
        for link in row {
            strip = strip.child(tile(ctx, &grid, link));
        }
        tiles = tiles.child(strip);
    }
    let typing = linked.typing.is_some();
    let mut body = VStack::new().child(tiles);
    if !typing {
        body = body.child(
            KeyCapture::new()
                .tab_stop(false)
                .on_key(overlay_interceptor(ctx, &actions))
                .key(GRID_KEYS),
        );
    }
    let mut title = if typing {
        "Linked workspace · Typing"
    } else {
        "Linked workspace"
    }
    .to_owned();
    if linked.links.len() > 1 {
        title.push_str(&format!(
            " · {}/{}",
            linked.selected + 1,
            linked.links.len()
        ));
        if !typing && viewport.w >= 52 {
            title.push_str(" · arrows to select");
        }
    }
    let modal = styled_modal(ctx, &title, viewport.w)
        .height(Length::Percent(100))
        .dismiss_on_escape(!typing)
        .on_close(ctx.link().callback(|()| Msg::Linked(LinkedMsg::Close)))
        .child(body.child(overlay_hints(ctx, &actions)));
    crate::view::scripted(modal, "rozi-linked-workspace")
}

fn actions(state: &State, grid: &LinkedGrid) -> Vec<OverlayAction> {
    use LinkedMsg::*;
    let linked = &state.linked;
    if linked.typing.is_some() {
        return vec![OverlayAction::new(
            "ctrl-g",
            "back to grid",
            Msg::Linked(Browse),
            true,
        )];
    }
    let screen = linked
        .selected()
        .and_then(|link| state.linked_screen(link).ok());
    let mut actions = vec![
        OverlayAction::new(
            "a",
            "add",
            Msg::Linked(Pick),
            linked.links.len() < crate::control::MAX_LINKED_PANES,
        ),
        OverlayAction::new("enter", "go to", Msg::Linked(Jump), screen.is_some()),
        OverlayAction::new(
            "i",
            "type",
            Msg::Linked(Type),
            screen.is_some_and(|(_, source, pane)| LinkedWorkspace::can_type(source, pane)),
        ),
        OverlayAction::new(
            "f",
            if linked.fit.is_some() {
                "restore"
            } else {
                "fit"
            },
            Msg::Linked(Fit),
            linked.fit.is_some()
                || screen.is_some_and(|(_, source, pane)| {
                    LinkedWorkspace::can_fit(source, pane) && pane.terminal.borrowed.is_none()
                }),
        ),
        OverlayAction::new("u", "unlink", Msg::Linked(Unlink), !linked.links.is_empty()),
        OverlayAction::new("esc", "close", Msg::Linked(Close), true).hide_hint(),
    ];
    let count = linked.links.len() as isize;
    if count > 1 {
        for (key, step) in [
            ("left", -1),
            ("right", 1),
            ("up", -(grid.cols as isize)),
            ("down", grid.cols as isize),
        ] {
            let at = (linked.selected as isize + step).rem_euclid(count) as usize;
            actions.push(
                OverlayAction::new(key, "", Msg::Linked(Select(linked.links[at].clone())), true)
                    .hide_hint(),
            );
        }
    }
    actions
}

fn tile(ctx: &Context<AppRoot>, grid: &LinkedGrid, link: &LinkedPaneRef) -> Element {
    let state = &ctx.state;
    let theme = &state.theme;
    let selected = state.linked.selected() == Some(link);
    let typing = selected && state.linked.typing.is_some();
    let style = if typing {
        Style::new().fg(theme.status.success)
    } else if selected {
        Style::new().fg(theme.border_active)
    } else {
        fg_only(&theme.border)
    }
    .bg(theme.surface.backdrop);
    let (title, body): (String, Element) = match state.linked_screen(link) {
        Err(reason) => (
            format!("Pane {}", link.pane_id),
            Text::new(reason).style(fg_only(&theme.muted)).into(),
        ),
        Ok((_, source, pane)) => {
            let session = session_label(state, source);
            let name = pane.titlebar_title(source.remote_target.is_some());
            let status = if !pane.terminal.is_running() {
                "Exited · "
            } else if !LinkedWorkspace::can_type(source, pane) {
                "Read-only · "
            } else if typing {
                "Typing · "
            } else {
                ""
            };
            let (w, h) = grid.inner();
            // A full-size terminal clipped to a smaller tile hides the shell prompt.
            // Keep the preview centered on the cursor until the program fits, and reserve
            // pointer forwarding for a one-to-one mapping between mouse and terminal cells.
            let screen = if typing && pane.terminal.cols <= w && pane.terminal.rows <= h {
                interactive(ctx, pane, link).key(INPUT)
            } else {
                let preview = crate::view::workspace::terminal_preview(
                    pane,
                    f32::from(w),
                    f32::from(h),
                    theme.primary.patch(Style::new().bg(theme.surface.backdrop)),
                );
                if typing {
                    VStack::new()
                        .child(preview)
                        .child(
                            KeyCapture::new()
                                .tab_stop(false)
                                .on_key(type_keys(ctx, link))
                                .key(INPUT),
                        )
                        .into()
                } else {
                    preview.into()
                }
            };
            (format!("{session} · {status}{name}"), screen)
        }
    };
    let frame = Frame::new()
        .border(true)
        .style(style)
        .title_style(
            if selected {
                style
            } else {
                fg_only(&theme.muted)
            }
            .bold(),
        )
        .title(title)
        .width(Length::Px(grid.width))
        .child(body);
    let key = format!("linked-{link:?}");
    if typing {
        frame.key(key)
    } else {
        let link = link.clone();
        MouseRegion::new()
            .capture_click(true)
            .on_mouse_down(
                ctx.link()
                    .callback(move |_| Msg::Linked(LinkedMsg::Select(link.clone()))),
            )
            .child(frame)
            .key(key)
    }
}

fn type_keys(ctx: &Context<AppRoot>, target: &LinkedPaneRef) -> KeyHandler {
    let sink = ctx.link().clone();
    let key = target.clone();
    KeyHandler::every_key_event(move |event| {
        if ctrl_letter(&event, 'g') {
            if event.is_dispatched() {
                sink.send(Msg::Linked(LinkedMsg::Browse));
            }
        } else {
            sink.send(Msg::Linked(LinkedMsg::Input(
                key.clone(),
                LinkedInput::Key(event),
            )));
        }
        true
    })
}

fn interactive(ctx: &Context<AppRoot>, pane: &Pane, target: &LinkedPaneRef) -> Terminal {
    let input = target.clone();
    let mouse = target.clone();
    let scroll = target.clone();
    Terminal::new()
        .screen(pane.terminal.screen_handle())
        .style(
            ctx.state
                .theme
                .primary
                .patch(Style::new().bg(ctx.state.theme.surface.backdrop)),
        )
        .focus_style(Style::default())
        .scrollbar(false)
        .h_scrollbar(false)
        .encode_keys(false)
        .on_key(type_keys(ctx, target))
        .on_input(ctx.link().callback(move |event| {
            Msg::Linked(LinkedMsg::Input(input.clone(), LinkedInput::Text(event)))
        }))
        .on_scroll_to(ctx.link().callback(move |offset| {
            Msg::Linked(LinkedMsg::Input(
                scroll.clone(),
                LinkedInput::Scroll(offset),
            ))
        }))
        .mouse_input_target(format!("linked-{target:?}"))
        .on_mouse_forward(ctx.link().callback(move |bytes| {
            Msg::Linked(LinkedMsg::Input(mouse.clone(), LinkedInput::Mouse(bytes)))
        }))
}
