use super::*;
use crate::ops::saved::{KEY, Msg as Event};
use crate::state::{SavedPicker, SavedSource};
use tui_lipan::SearchEntry;

pub(crate) fn overlay(ctx: &Context<AppRoot>, picker: &SavedPicker) -> Element {
    let rows: Vec<_> = picker
        .rows
        .iter()
        .map(|row| {
            SearchItem::new(row.label.clone(), row.id.clone())
                .aliases(vec![row.id.clone()])
                .description(picker_description(&row.detail))
        })
        .collect();
    let visible = rank_search_palette_indices_with_mode(
        &rows,
        &picker.query,
        tui_lipan::SearchMatchMode::Hybrid,
        |_, _, score| score as f64,
    );
    let selected = visible
        .iter()
        .copied()
        .find(|&i| Some(&picker.rows[i].id) == picker.selected.as_ref())
        .or_else(|| visible.first().copied());
    let id = selected.map(|i| picker.rows[i].id.clone());
    let armed = picker
        .armed
        .clone()
        .filter(|armed| Some(armed) == id.as_ref());
    let mut actions = Vec::new();
    let (title, placeholder, empty, remove) = match &picker.source {
        SavedSource::Bookmarks(_) => {
            let replacing = picker.rows.iter().any(|r| r.id == picker.query.trim());
            if let Some(name) = &id {
                actions.push(
                    OverlayAction::new("enter", "go", Msg::Saved(Event::Jump(name.clone())), true)
                        .hint_only(),
                );
            }
            actions.push(OverlayAction::new(
                "ctrl-n",
                if replacing {
                    "update view"
                } else {
                    "save view"
                },
                Msg::Saved(Event::Save),
                true,
            ));
            (
                "Spatial bookmarks",
                "Find or name a view…",
                "Type a name and press Ctrl+N to save this view",
                "delete",
            )
        }
        SavedSource::Devices(_) => (
            "Paired devices",
            "Search names or IDs…",
            "No devices with a rozi pairing marker",
            "revoke",
        ),
    };
    if let Some(id) = id {
        actions.push(OverlayAction::destructive(
            ctx,
            remove,
            Msg::Saved(Event::Remove(id)),
            true,
            armed.is_some(),
        ));
    }
    let palette = OverlayPalette::new(title, KEY, Msg::Saved(Event::Close), 64)
        .entries(rows.into_iter().map(SearchEntry::Item).collect())
        .item_key(|item| item.value.clone().into())
        .selected(selected)
        .armed_row(armed)
        .actions(actions)
        .placeholder(placeholder)
        .preserve_groups(false)
        .initial_query(picker.query.clone())
        .empty_text(if picker.loading.is_some() {
            "Loading…"
        } else if picker.rows.is_empty() {
            empty
        } else {
            "No matches"
        })
        .on_query_change(
            ctx.link()
                .callback(|query: Arc<str>| Msg::Saved(Event::Query(query.to_string()))),
        )
        .on_select(
            ctx.link()
                .callback(|event: SearchEvent<String>| Msg::Saved(Event::Select(event.item.value))),
        );
    match &picker.source {
        SavedSource::Devices(target) => palette.header_right(
            target
                .as_ref()
                .map(|t| t.display_label())
                .unwrap_or_else(|| "Local".into()),
        ),
        SavedSource::Bookmarks(_) => palette.on_activate(
            ctx.link()
                .callback(|event: SearchEvent<String>| Msg::Saved(Event::Jump(event.item.value))),
        ),
    }
    .render(ctx)
}
