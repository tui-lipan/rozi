use tui_lipan::SearchEntry;

use super::*;
use crate::control::LinkedPaneRef;
use crate::msg::LinkedMsg;
use crate::ops::linked::{PICKER, already_here, session_label};

pub(crate) fn picker(ctx: &Context<AppRoot>) -> Element {
    let state = &ctx.state;
    let mut sources: Vec<_> = state.background.values().collect();
    sources.sort_by_key(|source| session_label(state, source));
    let groups = sources
        .into_iter()
        .chain(std::iter::once(state.current()))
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
                    if already_here(state, &link) || state.linked_screen(&link).is_err() {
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
    .placeholder("Search open sessions and panes…")
    .entries(search_entries_with_groups(groups))
    .preserve_groups(true)
    .empty_text("Open another session or workspace to link one of its panes.")
    .item_key(|item| Arc::from(format!("{:?}", item.value)))
    .on_activate(ctx.link().callback(|event: SearchEvent<LinkedPaneRef>| {
        Msg::Linked(LinkedMsg::Add(event.item.value))
    }))
    .render(ctx)
}
