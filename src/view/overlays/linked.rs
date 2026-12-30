use tui_lipan::SearchEntry;

use super::*;
use crate::control::LinkedPaneRef;
use crate::msg::LinkedMsg;
use crate::ops::linked::{PICKER, native_here, session_label, tile_here};
use crate::pane::id::PaneId;

const UNLINK_HINT: &str = "✓ Linked · Enter to unlink";

pub(crate) fn picker(ctx: &Context<AppRoot>) -> Element {
    let state = &ctx.state;
    let epoch = state.runtime_epoch;
    let workspace = state.current().active_workspace;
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
                    let tile = tile_here(state, &link);
                    if (tile.is_none() && native_here(state, &link))
                        || state.linked_screen(&link).is_err()
                    {
                        continue;
                    }
                    let title = pane.titlebar_title(source.remote_target.is_some());
                    let location = format!("{} · pane {}", index + 1, pane.id);
                    let (title, label) = if tile.is_some() {
                        (format!("{title} · {location}"), UNLINK_HINT.to_owned())
                    } else {
                        (title, location)
                    };
                    rows.push(SearchEntry::Item(
                        SearchItem::new(title, (link, tile))
                            .aliases(vec![session.clone()])
                            .description(picker_description(label)),
                    ));
                }
            }
            (!rows.is_empty()).then_some((session, rows))
        });
    // A disconnected or restarted source has no live row above. Keep the placement
    // actionable without associating it with a new launch that reused its pane ID.
    let unavailable: Vec<_> = state
        .current()
        .active_workspace_ref()
        .panes
        .iter()
        .filter(|tile| !tile.closing)
        .filter_map(|tile| {
            let link = tile.linked.as_ref()?;
            if state.linked_screen(link).is_ok() {
                return None;
            }
            let title = format!("{} · pane {}", tile.titlebar_title(false), link.pane_id);
            Some(SearchEntry::Item(
                SearchItem::new(title, (link.clone(), Some(tile.id)))
                    .description(picker_description(UNLINK_HINT)),
            ))
        })
        .collect();
    let groups =
        groups.chain((!unavailable.is_empty()).then_some(("Unavailable".into(), unavailable)));
    OverlayPalette::new(
        "Link a pane",
        PICKER,
        Msg::Linked(LinkedMsg::CancelPick),
        80,
    )
    .placeholder("Search open sessions and panes…")
    .entries(search_entries_with_groups(groups))
    .preserve_groups(true)
    .description_wins(Length::Percent(35))
    .empty_text("Open another session or workspace to link one of its panes.")
    .item_key(|item| Arc::from(format!("{:?}", item.value)))
    .on_activate(
        ctx.link()
            .callback(move |event: SearchEvent<(LinkedPaneRef, Option<PaneId>)>| {
                let (link, unlink) = event.item.value;
                Msg::Linked(LinkedMsg::Pick {
                    epoch,
                    workspace,
                    link,
                    unlink,
                })
            }),
    )
    .render(ctx)
}
