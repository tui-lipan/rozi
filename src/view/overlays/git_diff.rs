use super::*;
use crate::ops::git_diff::Message;
use crate::state::git_diff::GitDiff;
use tui_lipan::{DiffView, DiffViewMode};

pub(crate) const GIT_DIFF_CONTENT: &str = "rozi-git-diff-content";

pub(crate) fn git_diff_overlay(ctx: &Context<AppRoot>, diff: &GitDiff) -> Element {
    let theme = &ctx.state.theme;
    let mut content = VStack::new().padding((0, 1));
    let mut actions =
        vec![OverlayAction::new("esc", "close", Msg::GitDiff(Message::Close), true).hide_hint()];
    let body = match diff.result.as_ref() {
        None => message(ctx, "Loading Git diff…"),
        Some(Err(error)) => message(ctx, error),
        Some(Ok(sections)) if sections.is_empty() => message(ctx, "No changes for this file"),
        Some(Ok(sections)) => {
            let tabs = (sections.len() > 1).then(|| {
                OverlayTabs::new(
                    sections
                        .iter()
                        .map(|section| section.label.to_owned())
                        .collect(),
                    diff.active,
                    |index| Msg::GitDiff(Message::Select(index)),
                )
            });
            let section = &sections[diff.active];
            if let Some(tabs) = &tabs {
                content = content.child(tabs.strip(ctx));
            } else {
                content = content.child(Text::new(section.label).style(rozi_chrome(theme).bold()));
            }
            if section.hunks > 1 {
                actions.extend([
                    OverlayAction::new(
                        "n",
                        "next hunk",
                        Msg::GitDiff(Message::Hunk { forward: true }),
                        true,
                    ),
                    OverlayAction::new(
                        "p",
                        "previous hunk",
                        Msg::GitDiff(Message::Hunk { forward: false }),
                        true,
                    ),
                ]);
            }
            let keys = overlay_interceptor(ctx, &actions);
            let tab_keys = tabs.as_ref().map(|tabs| tabs.interceptor(ctx));
            let document = DocumentView::new("")
                .scrollbar_config(modal_scrollbar_config(theme))
                .focusable(true)
                .style(fg_only(&theme.primary))
                .on_key(KeyHandler::new(move |key| {
                    keys.handle(key)
                        || (matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
                            && tab_keys.as_ref().is_some_and(|keys| keys.handle(key)))
                }));
            let view: Element = if section.hunks == 0 {
                document.value(section.metadata.as_str()).into()
            } else {
                if !section.metadata.is_empty() {
                    content = content
                        .child(Text::new(section.metadata.as_str()).style(fg_only(&theme.muted)));
                }
                let mut view = DiffView::new()
                    .with_shared_diff(section.data.clone())
                    .mode(DiffViewMode::Unified)
                    .document_view(document)
                    .diff_style(theme.diff)
                    .line_numbers(true)
                    .panels_border(false);
                if let Some(hunk) = diff.hunk {
                    view = view.scroll_to_hunk(hunk);
                }
                view.into()
            };
            VStack::new()
                .child(view.key(GIT_DIFF_CONTENT))
                .key(section.label)
        }
    };
    super::styled_modal(ctx, &diff.title, 100)
        .width(Length::Percent(85))
        .height(Length::Percent(85))
        .on_close(ctx.link().callback(|()| Msg::GitDiff(Message::Close)))
        .child(content.child(body).child(overlay_hints(ctx, &actions)))
        .key("rozi-git-diff-modal")
}

fn message(ctx: &Context<AppRoot>, text: &str) -> Element {
    VStack::new()
        .child(
            Text::new(text)
                .overflow(Overflow::Wrap)
                .style(fg_only(&ctx.state.theme.muted)),
        )
        .into()
}
