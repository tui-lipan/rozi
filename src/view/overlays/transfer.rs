use super::*;
use crate::update::transfer::Msg as Transfer;
use tui_lipan::SearchEntry;

pub(crate) fn transfer_overlay(
    ctx: &Context<AppRoot>,
    picker: &crate::state::TransferPicker,
) -> Element {
    let close = Msg::Transfer(Transfer::Close);
    let key = crate::ops::transfer::KEY;
    if let Some(session) = &picker.destination {
        let entries = (1..=crate::layout::model::WORKSPACE_COUNT)
            .map(|index| SearchEntry::item(format!("Workspace {index}"), index))
            .collect();
        return OverlayPalette::new(format!("Move pane to {session}"), key, close, 54)
            .entries(entries)
            .reset_key("workspace")
            .placeholder("Choose workspace…")
            .actions(vec![
                OverlayAction::new(
                    "enter",
                    if picker.follow {
                        "move and follow"
                    } else {
                        "move"
                    },
                    Msg::Transfer(Transfer::Move(1)),
                    true,
                )
                .hint_only(),
                OverlayAction::new(
                    "ctrl-f",
                    if picker.follow { "stay here" } else { "follow" },
                    Msg::Transfer(Transfer::Follow),
                    true,
                ),
            ])
            .on_activate(ctx.link().callback(|event: SearchEvent<usize>| {
                Msg::Transfer(Transfer::Move(event.item.value))
            }))
            .render(ctx);
    }
    let entries = picker
        .sessions
        .iter()
        .flatten()
        .map(|(name, count)| {
            let description = if *count == 1 {
                "1 pane".to_owned()
            } else {
                format!("{count} panes")
            };
            SearchEntry::item(name.clone(), name.clone())
                .description(picker_description(description))
        })
        .collect();
    OverlayPalette::new("Move pane to session", key, close, 60)
        .entries(entries)
        .reset_key("session")
        .placeholder("Search sessions or type a new name…")
        .empty_text(if picker.sessions.is_none() {
            "Finding sessions…"
        } else {
            "No matching sessions"
        })
        .actions(vec![
            OverlayAction::new("enter", "choose", Msg::Transfer(Transfer::Close), true).hint_only(),
            OverlayAction::new(
                "ctrl-n",
                if picker.creating {
                    "starting…"
                } else {
                    "new session"
                },
                Msg::Transfer(Transfer::New),
                !picker.creating,
            ),
        ])
        .initial_query(picker.query.clone())
        .on_query_change(
            ctx.link()
                .callback(|query: Arc<str>| Msg::Transfer(Transfer::Query(query.to_string()))),
        )
        .on_activate(ctx.link().callback(|event: SearchEvent<String>| {
            Msg::Transfer(Transfer::Choose(event.item.value))
        }))
        .render(ctx)
}
