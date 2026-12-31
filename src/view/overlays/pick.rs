use super::*;
use tui_lipan::{PointerShape, SearchEntry};

/// Room the modal frame and its padding take before a row's own text starts.
const PICK_ROW_CHROME: usize = 4;
/// Blank cells kept between a label and the description right-aligned after it. The description is
/// right-aligned, so this is what the reader actually sees between the two.
const PICK_DESCRIPTION_GAP: usize = 2;
/// A description shorter than this says nothing worth crowding the label for.
const PICK_MIN_DESCRIPTION: usize = 8;

/// A row as the palette holds it: the search answer it came with, its id, and its index in the
/// page.
///
/// The palette keeps its highlight on the same row when the list changes, which is right for a
/// refreshed list. A new search answer is a different, ranked list: [`pick_item_key`] keys each
/// row by its answer too, so the highlight keeps its place there, on the best match unless the
/// user moved it, instead of following one row down the new ranking.
#[derive(Clone, PartialEq)]
struct PickItem {
    answer: u64,
    id: Arc<str>,
    index: usize,
}

/// Fit a producer-supplied description into what the label leaves behind.
///
/// Every other picker in rozi puts a short fixed token in this slot — `busy`, `restorable`, a
/// marker list — so none of them can overflow it. `pick` is the only one relaying arbitrary text
/// from another program, and a long enough description pushed the label out of its own row
/// entirely. The label is the thing being chosen between, so it is served first; the description
/// takes what is left, loses its tail to an ellipsis, and is dropped outright when the remainder is
/// too small to carry meaning.
pub(crate) fn fit_description(label: &str, description: &str, width: u16) -> String {
    let available = usize::from(width).saturating_sub(PICK_ROW_CHROME);
    let budget = available
        .saturating_sub(label.chars().count())
        .saturating_sub(PICK_DESCRIPTION_GAP);
    if budget < PICK_MIN_DESCRIPTION {
        return String::new();
    }
    if description.chars().count() <= budget {
        return description.to_string();
    }
    let mut fitted: String = description.chars().take(budget.saturating_sub(1)).collect();
    fitted.push('…');
    fitted
}

fn pick_item_key(item: &SearchItem<PickItem>) -> Arc<str> {
    Arc::from(format!("{}\0{}", item.value.answer, item.value.id))
}

pub(crate) fn pick_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(pick) = ctx.state.pick.as_ref() else {
        return Text::new("").into();
    };

    let page = pick.page();
    let title = pick.title.clone();
    let placeholder = pick.placeholder.clone();
    let width = pick.width;
    let restore_query = page.restore_query.clone();
    let rows = page.rows.clone();
    let has_groups = rows.iter().any(|r| r.group.is_some());
    let answer = page.rows_seq;
    let item_value = |index: usize, row: &crate::control::pick::PickRow| PickItem {
        answer,
        id: Arc::from(row.id.as_deref().unwrap_or(&row.label)),
        index,
    };
    // A caller that hears the search text sends its rows ranked for it; ranking them again here,
    // by match or by priority, would reorder the list a moment after each keystroke.
    let rank = !pick.report_query;

    let entries = if has_groups {
        let mut groups: Vec<(String, Vec<SearchEntry<PickItem>>)> = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let group_name = row.group.as_deref().unwrap_or("Other").to_string();
            let mut item =
                SearchItem::new(row.label.clone(), item_value(index, row)).active(row.active);
            if let Some(priority) = row.priority.filter(|_| rank) {
                item = item.priority(priority);
            }
            let description = fit_description(
                &row.label,
                row.disabled
                    .as_deref()
                    .or(row.description.as_deref())
                    .unwrap_or(""),
                width,
            );
            if !description.is_empty() {
                item = item.description(picker_description(description));
            }
            let entry = SearchEntry::Item(item);
            // A reporting caller sent its rows ranked, so a group gathers only the rows that
            // follow one another; gathering a later row under an earlier heading would reorder
            // them.
            let existing = if rank {
                groups.iter_mut().find(|(name, _)| *name == group_name)
            } else {
                groups.last_mut().filter(|(name, _)| *name == group_name)
            };
            if let Some((_, items)) = existing {
                items.push(entry);
            } else {
                groups.push((group_name, vec![entry]));
            }
        }
        search_entries_with_groups(groups)
    } else {
        rows.iter()
            .enumerate()
            .map(|(index, row)| {
                let mut item =
                    SearchItem::new(row.label.clone(), item_value(index, row)).active(row.active);
                if let Some(priority) = row.priority.filter(|_| rank) {
                    item = item.priority(priority);
                }
                let description = fit_description(
                    &row.label,
                    row.disabled
                        .as_deref()
                        .or(row.description.as_deref())
                        .unwrap_or(""),
                    width,
                );
                if !description.is_empty() {
                    item = item.description(picker_description(description));
                }
                SearchEntry::Item(item)
            })
            .collect::<Vec<_>>()
    };

    // Groups can put rows in a different order from the page's, and the palette counts its
    // selection in its own order.
    let selected_index = entries
        .iter()
        .filter_map(|entry| match entry {
            SearchEntry::Item(item) => Some(item.value.index),
            _ => None,
        })
        .position(|index| index == page.selected);

    let disabled_style = fg_only(&ctx.state.theme.muted);
    let item_style = fg_only(&ctx.state.theme.primary);
    let description_style = fg_only(&ctx.state.theme.muted);
    let error_bg = ctx.state.theme.status.error;
    let armed_row = pick.pending_action.as_ref().and_then(|(_, armed)| {
        rows.iter()
            .enumerate()
            .find(|(_, row)| row.id.as_ref().unwrap_or(&row.label) == armed)
            .map(|(index, row)| item_value(index, row))
    });
    let mut actions = vec![if !page.marked.is_empty() {
        OverlayAction::new("enter", "select", Msg::PickSubmitMarks, true)
    } else {
        OverlayAction::new(
            "enter",
            "select",
            Msg::PickActivate(page.selected),
            page.rows
                .get(page.selected)
                .is_some_and(|row| row.disabled.is_none()),
        )
        .hint_only()
    }];
    actions.extend(
        pick.actions
            .iter()
            .enumerate()
            .filter_map(|(index, action)| {
                OverlayAction::try_new(
                    &action.key,
                    action.label.clone(),
                    Msg::PickActionKey(index),
                    true,
                )
                .map(|overlay_action| {
                    overlay_action.confirm_if(
                        pick.pending_action
                            .as_ref()
                            .is_some_and(|(pending, _)| *pending == index),
                        format!("again to {}", action.label),
                        error_bg,
                        true,
                    )
                })
            }),
    );

    if pick.multi
        && !actions.iter().any(|a| {
            a.key
                .matches_sequence(&[KeyEvent::new(KeyCode::Char('t'), KeyMods::CTRL)])
        })
    {
        // Advance in display order, which can differ from both snapshot and search order.
        let items: Vec<_> = entries
            .iter()
            .filter_map(|entry| match entry {
                SearchEntry::Item(item) => Some(item.clone()),
                _ => None,
            })
            .collect();
        let mut order = tui_lipan::rank_search_palette_indices_with_mode(
            &items,
            &page.query,
            tui_lipan::SearchMatchMode::Hybrid,
            |_, _, score| score as f64,
        );
        if has_groups || !rank {
            order.sort_unstable();
        } else {
            order.sort_by_key(|&i| std::cmp::Reverse(items[i].priority));
        }
        let next = order
            .windows(2)
            .find(|pair| items[pair[0]].value.index == page.selected)
            .map(|pair| items[pair[1]].value.index);
        actions.push(OverlayAction::new(
            "ctrl-t",
            "mark",
            Msg::PickMark(next),
            true,
        ));
    }

    let mut palette = OverlayPalette::new(title, pick_key(), Msg::ClosePick, width)
        .entries(entries)
        .placeholder(placeholder)
        // Rebuilt, not un-hidden: the picker unmounts while a prompt is up, so it comes back
        // seeded with the filter that was typed before.
        .initial_query(restore_query)
        .on_query_change(
            ctx.link()
                .callback(|query: std::sync::Arc<str>| Msg::PickQueryChanged(query.to_string())),
        )
        .preserve_groups(has_groups)
        .preserve_item_order(!rank)
        .item_key(pick_item_key)
        .selected(selected_index)
        .actions(actions)
        .armed_row(armed_row)
        .render_item(Arc::new(move |item: &SearchItem<PickItem>, _highlight| {
            let row = &rows[item.value.index];
            let disabled_reason = row.disabled.as_deref();
            // Fitted here as well as on the entry: this custom renderer is what the palette
            // actually draws, and it reads the row out of state rather than using the
            // description the entry was built with.
            let status = fit_description(
                item.label.as_ref(),
                disabled_reason.or(row.description.as_deref()).unwrap_or(""),
                width,
            );
            let style = if disabled_reason.is_some() {
                disabled_style
            } else {
                item_style
            };
            picker_row(
                [Span::new(item.label.as_ref()).style(style)],
                status,
                if disabled_reason.is_some() {
                    disabled_style
                } else {
                    description_style
                },
            )
            .pointer_shape(if disabled_reason.is_some() {
                PointerShape::Default
            } else {
                PointerShape::Pointer
            })
            .into()
        }))
        .on_select(
            ctx.link()
                .callback(|event: SearchEvent<PickItem>| Msg::PickSelect(event.item.value.index)),
        )
        .on_activate(
            ctx.link()
                .callback(|event: SearchEvent<PickItem>| Msg::PickActivate(event.item.value.index)),
        );
    if pick.multi {
        let marks = page.marked.clone();
        let accent = fg_only(&ctx.state.theme.accent);
        // Keep the same modal tree as the first mark appears and the last disappears.
        let count = match marks.len() {
            0 => String::new(),
            n => format!("{n} marked"),
        };
        palette = palette
            .header_right(count)
            .item_gutter(Arc::new(move |item, _| {
                let marked = marks.iter().any(|id| id == item.value.id.as_ref());
                Some(tui_lipan::ListItemGutter::from_spans([Span::new(
                    if marked { "● " } else { "  " },
                )
                .style(accent)]))
            }));
    }
    if let Some(text) = pick_empty_text(pick) {
        palette = palette.empty_text(text);
    }
    if pick.tabbed() {
        palette = palette.tabs(OverlayTabs::new(
            pick.pages.iter().map(|page| page.label.clone()).collect(),
            pick.active,
            Msg::PickTabSelected,
        ));
    }
    if let Some(preview) = &pick.preview {
        let Some(extra) = pick.preview_width(ctx.viewport().w) else {
            return palette.render_with_preview(ctx, Some((0, Text::new("").into())));
        };
        let offset = preview.offset;
        palette = palette.fallback_interceptor(ctx.link().key_handler(move |key| {
            if key.mods != KeyMods::ALT {
                return None;
            }
            match key.code {
                KeyCode::Up => Some(Msg::PickPreviewScroll(offset.saturating_sub(1))),
                KeyCode::Down => Some(Msg::PickPreviewScroll(offset.saturating_add(1))),
                _ => None,
            }
        }));
        return palette.render_with_preview(ctx, Some((extra, preview_panel(ctx, preview))));
    }
    palette.render(ctx)
}

fn preview_panel(ctx: &Context<AppRoot>, preview: &crate::state::PickPreviewState) -> Element {
    use crate::control::pick::PickPreviewKind;
    use tui_lipan::{DiffView, DiffViewMode, ScrollEvent};

    let theme = &ctx.state.theme;
    let document = DocumentView::new("")
        .focusable(false)
        .tab_stop(false)
        .wrap(true)
        .style(fg_only(&theme.primary));
    let Some(content) = &preview.content else {
        return document.into();
    };
    // A single viewport owns scrolling in both modes and reports a clamped offset
    // when the user reaches the end or the producer sends a shorter answer.
    let scroll = match content.kind {
        PickPreviewKind::Text => ScrollView::new().child(
            document
                .value(content.text.as_str())
                .padding((0, 1))
                .height(Length::Auto)
                .scrollbar(false)
                .scroll_wheel(false),
        ),
        PickPreviewKind::Diff => DiffView::from_patch(content.text.as_str())
            .mode(DiffViewMode::Unified)
            .document_view(document)
            .diff_style(theme.diff)
            .line_numbers(true)
            .panels_border(false)
            .into_scroll_view(),
    };
    scroll
        .border(false)
        .offset(preview.offset)
        .scrollbar_config(modal_scrollbar_config(theme))
        .on_scroll(
            ctx.link()
                .callback(|event: ScrollEvent| Msg::PickPreviewScroll(event.offset)),
        )
        .into()
}

fn pick_empty_text(pick: &crate::state::PickState) -> Option<&str> {
    if pick.page().query.trim().is_empty() {
        pick.empty.as_deref()
    } else {
        Some("No matches")
    }
}

/// The text prompt an action raised. Dismissing it restores the picker.
pub(crate) fn pick_prompt_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(prompt) = ctx
        .state
        .pick
        .as_ref()
        .and_then(|pick| pick.prompt.as_ref())
    else {
        return Text::new("").into();
    };
    let mut chrome = PromptChrome::new(&prompt.title, &prompt.placeholder, &[("submit", "enter")]);
    if prompt.masked {
        chrome = chrome.mask('•');
    }
    prompt_overlay(
        ctx,
        chrome,
        &prompt.input,
        pick_prompt_input_key(),
        Msg::PickPromptChanged,
        Msg::PickPromptCancel,
        Msg::PickPromptSubmit,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The row is a choice between labels, so a description never costs the label a cell.
    #[test]
    fn a_long_description_yields_to_its_label() {
        let long = "wasm-pack build wasm/showcase --target web --out-dir pkg";

        // Short label, wide picker: room for both, nothing is touched.
        assert_eq!(fit_description("dev", "npm run build", 60), "npm run build");

        // The overflowing case from a real project: the label survives whole and the description
        // gives up its tail.
        let fitted = fit_description("build:wasm", long, 60);
        assert!(fitted.ends_with('…'));
        assert!(fitted.chars().count() <= 60 - PICK_ROW_CHROME - "build:wasm".chars().count());
        assert!(long.starts_with(&fitted[..fitted.len() - '…'.len_utf8()]));

        // A label that fills the row leaves nothing worth saying, so the description goes.
        assert_eq!(fit_description(&"x".repeat(50), long, 60), "");
        // A narrow picker clips hard but still never spends a cell the label needs.
        let narrow = fit_description("build:wasm", long, 30);
        assert!(narrow.chars().count() <= 30 - PICK_ROW_CHROME - "build:wasm".chars().count());
    }
}
