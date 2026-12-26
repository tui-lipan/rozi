use super::*;
use tui_lipan::SearchEntry;

pub(crate) fn layout_picker_overlay(ctx: &Context<AppRoot>) -> Element {
    let workspace_index = ctx.state.current().active_workspace;
    // The real applied layout is the one the picker opened on and will revert to on cancel — not the
    // live-previewed layout under the highlight, which changes as the user browses. `current`
    // therefore tracks `original`, so the "current" badge stays on the row we return to.
    let current = ctx
        .state
        .layout_picker
        .as_ref()
        .map(|picker| picker.original)
        .unwrap_or_else(|| ctx.state.current().workspaces[workspace_index].layout_kind);
    let default = ctx.state.config.layout.default;
    let selected = ctx
        .state
        .layout_picker
        .as_ref()
        .map(|picker| picker.selected);
    let selected_action = selected.unwrap_or_default();
    let entries = crate::layout::model::LayoutKind::all()
        .iter()
        .enumerate()
        .map(|(index, kind)| {
            let mut entry = SearchEntry::item(kind.label(), index);
            let description = match (*kind == current, *kind == default) {
                (true, true) => "current  default",
                (true, false) => "current",
                (false, true) => "default",
                (false, false) => "",
            };
            if !description.is_empty() {
                entry = entry.description(picker_description(description));
            }
            entry
        })
        .collect::<Vec<_>>();
    let actions = vec![
        OverlayAction::new("enter", "switch", Msg::SelectLayout(selected_action), true).hint_only(),
        OverlayAction::new("ctrl-f", "set default", Msg::LayoutPickerSetDefault, true),
    ];

    let mut palette =
        OverlayPalette::new("Layouts", layout_picker_key(), Msg::CloseLayoutPicker, 52)
            .entries(entries);
    if let Some(reason) = crate::ops::control::spatial_unavailable(&ctx.state) {
        let style = fg_only(&ctx.state.theme.border);
        palette = palette.render_item(Arc::new(move |item, _| {
            (item.label.as_ref() == crate::layout::model::LayoutKind::Spatial.label()).then(|| {
                super::palette::picker_row(
                    [Span::new(item.label.as_ref()).style(style)],
                    reason.as_str(),
                    style,
                )
                .pointer_shape(tui_lipan::PointerShape::Default)
            })
        }));
    }
    palette
        .actions(actions)
        .placeholder("Search layouts…")
        .preserve_groups(false)
        .selected(selected)
        .initial_query(
            ctx.state
                .layout_picker
                .as_ref()
                .map(|picker| picker.query.clone())
                .unwrap_or_default(),
        )
        .on_query_change(
            ctx.link()
                .callback(|query: Arc<str>| Msg::LayoutPickerQueryChanged(query.to_string())),
        )
        .on_select(
            ctx.link()
                .callback(|event: SearchEvent<usize>| Msg::LayoutPickerSelect(event.item.value)),
        )
        .on_activate(
            ctx.link()
                .callback(|event: SearchEvent<usize>| Msg::SelectLayout(event.item.value)),
        )
        .render(ctx)
}
