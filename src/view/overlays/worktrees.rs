use super::*;
use tui_lipan::{ItemDescription, ListItemGutter, PointerShape, SearchEntry, SearchHighlight};

use crate::state::{PendingWorktreeRemoveKind, WorktreeFormField, WorktreeFormState};

pub(crate) fn worktree_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(picker) = ctx.state.worktree_picker.as_ref() else {
        return Text::new("").into();
    };
    if let Some(form) = picker.form.as_ref() {
        if form.choosing_branch {
            return branch_picker(ctx, form);
        }
        return worktree_form(ctx, form);
    }
    let selected = picker.selected_entry();
    let writable = ctx
        .state
        .current()
        .shared
        .as_ref()
        .is_none_or(|shared| !shared.read_only);
    // A checkout being removed takes no further action; every other row stays usable.
    let idle = selected.is_some_and(|tree| {
        !ctx.state
            .worktree_removing(&tree.path, picker.target.as_ref())
    });
    let armed = picker
        .pending_remove
        .as_ref()
        .filter(|pending| selected.is_some_and(|tree| tree.path == pending.path))
        .map(|pending| pending.kind);
    let (remove_label, confirm) = match armed {
        Some(PendingWorktreeRemoveKind::Force) => ("force remove", "again to force"),
        Some(PendingWorktreeRemoveKind::StaleLock) => (
            "unlock & remove",
            "again to unlock and remove (lock owner gone)",
        ),
        Some(PendingWorktreeRemoveKind::Clean) | None => ("remove", "again to remove"),
    };
    let removable = selected.is_some_and(|tree| {
        tree.linked && !tree.bare && tree.lock.as_ref().is_none_or(|lock| lock.stale)
    });
    let armed = armed.is_some();
    // Nor does one already being unlocked take a second unlock, or a removal on top of it.
    let unchanging = selected.is_some_and(|tree| {
        !ctx.state
            .worktree_changing(&tree.path, picker.target.as_ref())
    });
    let actions = vec![
        OverlayAction::new("enter", "open", Msg::WorktreeOpenSelected, idle).hint_only(),
        OverlayAction::new(
            "ctrl-enter",
            "pane",
            Msg::WorktreeOpenPane,
            idle && crate::ops::worktrees::can_open_pane(&ctx.state),
        ),
        OverlayAction::new(
            "ctrl-c",
            "copy path",
            Msg::WorktreeCopyPath,
            selected.is_some(),
        ),
        OverlayAction::new("ctrl-n", "new", Msg::WorktreeNew, writable),
        OverlayAction::new("ctrl-r", "refresh", Msg::WorktreeRefresh, true),
        OverlayAction::destructive(
            ctx,
            remove_label,
            Msg::WorktreeRemoveSelected,
            writable && unchanging && removable,
            armed,
        )
        .with_confirm_cue(confirm),
        OverlayAction::new(
            "ctrl-u",
            "unlock",
            Msg::WorktreeUnlockSelected,
            writable && unchanging && selected.is_some_and(|tree| tree.lock.is_some()),
        ),
        OverlayAction::new("esc", "close", Msg::CloseWorktrees, true).hide_hint(),
    ];
    let rows: Vec<WorktreeRow> = picker
        .entries
        .iter()
        .map(|tree| {
            let mut row = WorktreeRow::new(tree, picker);
            row.force = ctx.state.worktree_needs_force(&picker.cwd, tree);
            row.removing = ctx
                .state
                .worktree_removing(&tree.path, picker.target.as_ref());
            row
        })
        .collect();
    let widest_row = rows
        .iter()
        .map(|row| {
            use unicode_width::UnicodeWidthStr;
            MARKER_WIDTH + row.branch.width() + row.description().width()
        })
        .max()
        .unwrap_or(0);
    let entries = (0..rows.len())
        .map(|index| {
            // The label is what search ranks; paths still match through the aliases.
            SearchEntry::Item(picker.search_item(index).expect("listed worktree"))
        })
        .collect();
    let theme = &ctx.state.theme;
    let warning = Style::new().fg(theme.status.warning);
    let branch_style = fg_only(&theme.primary).bold();
    let marker_style = fg_only(&theme.accent);
    let muted = fg_only(&theme.muted);
    let status_styles = rows.iter().map(|row| row.styles(theme)).collect::<Vec<_>>();
    let rows = Arc::new(rows);
    // Keep the marker column outside the label, which confirmation rendering replaces.
    let marker_rows = Arc::clone(&rows);
    let render_gutter = Arc::new(move |item: &SearchItem<usize>, _: &SearchHighlight| {
        let row = marker_rows.get(item.value)?;
        Some(ListItemGutter::from_spans([Span::new(if row.current {
            "● "
        } else {
            "  "
        })
        .style(marker_style)]))
    });
    let render_item: OverlayItemRenderer<usize> =
        Arc::new(move |item: &SearchItem<usize>, _highlight| {
            let row = rows.get(item.value)?;
            if row.removing {
                return Some(
                    ListItem::from_spans([Span::new(row.branch.clone()).style(branch_style)])
                        .description(REMOVING)
                        .pointer_shape(PointerShape::Default)
                        .description_style(muted)
                        .description_spinner(crate::view::vocabulary::picker_circle_spinner(muted)),
                );
            }
            if row.force {
                return Some(
                    ListItem::from_spans([Span::new(row.branch.clone()).style(branch_style)])
                        .description(crate::view::vocabulary::NEEDS_FORCE)
                        .description_style(warning)
                        .pointer_shape(PointerShape::Pointer),
                );
            }
            // Status first: what the checkout is, then its pull request.
            let (kind_style, pull_request_style) = status_styles[item.value];
            let mut description = Vec::new();
            if let Some(kind) = row.kind {
                description.push(Span::new(kind.label()).style(kind_style));
            }
            if let Some((text, _)) = &row.pull_request {
                if !description.is_empty() {
                    description.push(Span::new(crate::view::vocabulary::SEPARATOR).style(muted));
                }
                description.push(Span::new(text.clone()).style(pull_request_style));
            }
            Some(
                ListItem::from_spans([Span::new(row.branch.clone()).style(branch_style)])
                    .description_spans(description)
                    .primary_truncate_description_first(false)
                    .primary_min_label_width(Length::Percent(40))
                    .primary_description_gap(PICKER_DESCRIPTION_GAP)
                    .pointer_shape(PointerShape::Pointer),
            )
        });
    let empty = if let Some(error) = picker.error.as_deref() {
        format!("Git: {error}")
    } else if picker.pending_list.is_some() {
        "Loading worktrees…".to_string()
    } else if picker.entries.is_empty() {
        "No Git worktrees".to_string()
    } else {
        "No worktrees match".to_string()
    };
    let repo = ctx.state.worktree_lists.repository_label(
        picker.target.as_ref(),
        &picker.repository,
        &picker.entries,
    );
    let show_host = picker.target.is_some()
        || ctx.state.remote.hosts.iter().any(|host| {
            matches!(
                host.probe,
                crate::state::HostProbe::Reached | crate::state::HostProbe::InFlight
            )
        })
        || ctx.state.background.values().any(|attachment| {
            attachment.remote_target.is_some() && attachment.session_client.is_some()
        });
    let title = if show_host {
        let host = picker.target.as_ref().map_or_else(
            || "local".to_string(),
            |target| ctx.state.remote_target_label(target),
        );
        format!("Worktrees · {repo} · {host}")
    } else {
        format!("Worktrees · {repo}")
    };
    let title = if picker.error.is_some() {
        format!("{title} · Git unavailable")
    } else if picker.statuses.unavailable {
        format!("{title} · PR unavailable")
    } else {
        title
    };
    OverlayPalette::new(
        title,
        crate::view::worktree_picker_key(),
        Msg::CloseWorktrees,
        picker_width(widest_row),
    )
    .entries(entries)
    .item_gutter(render_gutter)
    .render_item(render_item)
    .actions(actions)
    .armed_row(armed.then_some(picker.selected))
    .placeholder("Search branches or paths…")
    .initial_query(picker.input.text().to_string())
    .selected(Some(picker.selected))
    .empty_text(empty)
    .on_query_change(
        ctx.link()
            .callback(|query: Arc<str>| Msg::WorktreeQueryChanged(query.to_string())),
    )
    .on_select(
        ctx.link()
            .callback(|event: SearchEvent<usize>| Msg::WorktreeSelect(event.item.value)),
    )
    .on_activate(
        ctx.link()
            .callback(|event: SearchEvent<usize>| Msg::WorktreeActivate(event.item.value)),
    )
    .render(ctx)
}

fn branch_picker(ctx: &Context<AppRoot>, form: &WorktreeFormState) -> Element {
    let mut entries: Vec<_> = form
        .branches
        .iter()
        .enumerate()
        .map(|(index, branch)| {
            SearchEntry::Item(SearchItem::new(branch.name.clone(), index).description(
                ItemDescription::new().right(if branch.checkout.is_some() {
                    "Checked out"
                } else {
                    "Existing branch"
                }),
            ))
        })
        .collect();
    let query = form.branch_query.text().trim();
    if !query.is_empty() && !form.branches.iter().any(|branch| branch.name == query) {
        entries.push(SearchEntry::Item(
            SearchItem::new(query.to_string(), form.branches.len())
                .description(ItemDescription::new().right("create branch")),
        ));
    }
    let branches = form.branches.clone();
    let muted = fg_only(&ctx.state.theme.muted);
    let primary = fg_only(&ctx.state.theme.primary);
    let empty = form
        .error
        .as_deref()
        .unwrap_or(if form.pending_branches.is_some() {
            "Loading branches…"
        } else {
            "Type a new branch name"
        });
    OverlayPalette::new(
        "New worktree · Branch",
        crate::view::worktree_picker_key(),
        Msg::WorktreeBranchesClose,
        72,
    )
    .entries(entries)
    .placeholder("Search or create a branch…")
    .initial_query(form.branch_query.text().to_string())
    .selected(Some(form.branch_selected))
    .empty_text(empty.to_string())
    .actions(vec![
        OverlayAction::new(
            "enter",
            "choose",
            Msg::WorktreeBranchActivate(form.branch_selected),
            true,
        )
        .hint_only(),
    ])
    .render_item(Arc::new(move |item: &SearchItem<usize>, _| {
        let checked_out = branches
            .get(item.value)
            .is_some_and(|branch| branch.checkout.is_some());
        Some(
            ListItem::from_spans([Span::new(item.label.to_string()).style(if checked_out {
                muted
            } else {
                primary
            })])
            .description_spans([Span::new(if checked_out {
                "Checked out"
            } else if item.value == branches.len() {
                "create branch"
            } else {
                "Existing branch"
            })
            .style(muted)])
            .pointer_shape(if checked_out {
                PointerShape::Default
            } else {
                PointerShape::Pointer
            }),
        )
    }))
    .on_query_change(
        ctx.link()
            .callback(|query: Arc<str>| Msg::WorktreeBranchQuery(query.to_string())),
    )
    .on_select(
        ctx.link()
            .callback(|event: SearchEvent<usize>| Msg::WorktreeBranchSelect(event.item.value)),
    )
    .on_activate(
        ctx.link()
            .callback(|event: SearchEvent<usize>| Msg::WorktreeBranchActivate(event.item.value)),
    )
    .render(ctx)
}

fn form_row(ctx: &Context<AppRoot>, form: &WorktreeFormState, field: WorktreeFormField) -> Element {
    let theme = &ctx.state.theme;
    let focused = form.focus == field;
    let input: Element = if focused {
        Input::bound(form.input(field))
            .placeholder(match field {
                WorktreeFormField::Branch => "feat/my-task",
                WorktreeFormField::Base => "HEAD",
                WorktreeFormField::Path => "server default",
            })
            .style(theme.primary.patch(Style::new().bg(theme.surface.element)))
            .focus_style(
                Style::new()
                    .bg(theme.surface.element)
                    .patch(input_focus_style(theme)),
            )
            .selection_style(theme.text_selection)
            .width(Length::Flex(1))
            .border(false)
            .padding((0, 0))
            .on_change(
                ctx.link()
                    .callback(move |event: InputEvent| Msg::WorktreeFormChanged(field, event)),
            )
            .on_key(ctx.link().key_handler(|key| {
                if key.is(KeyCode::Esc) {
                    Some(Msg::WorktreeFormClose)
                } else if key.code == KeyCode::Enter && !key.mods.ctrl && !key.mods.alt {
                    Some(Msg::WorktreeFormSubmit)
                } else if key.code == KeyCode::Char('b') && key.mods.ctrl && !key.mods.alt {
                    Some(Msg::WorktreeBranchesOpen)
                } else if key.code == KeyCode::Char('e') && key.mods.ctrl && !key.mods.alt {
                    Some(Msg::WorktreeExclude)
                } else {
                    None
                }
            }))
            .key(crate::view::worktree_form_input_key())
    } else {
        let value = form.input(field).text();
        let empty = value.is_empty();
        Text::new(if empty {
            match field {
                WorktreeFormField::Branch => "feat/my-task",
                WorktreeFormField::Base => "HEAD",
                WorktreeFormField::Path => "server default",
            }
        } else {
            value
        })
        .overflow(Overflow::Clip)
        .width(Length::Flex(1))
        .style(if empty {
            fg_only(&theme.muted).italic()
        } else {
            fg_only(&theme.primary)
        })
        .into()
    };
    HStack::new()
        .height(Length::Auto)
        .padding((0, 1, 0, 0))
        .child(
            Text::new(if focused { "› " } else { "  " })
                .width(Length::Px(2))
                .style(fg_only(&theme.accent)),
        )
        .child(
            Text::new(field.label())
                .width(Length::Px(8))
                .style(if focused {
                    fg_only(&theme.primary).bold()
                } else {
                    fg_only(&theme.muted)
                }),
        )
        .child(input)
        .into()
}

fn worktree_form(ctx: &Context<AppRoot>, form: &WorktreeFormState) -> Element {
    let theme = &ctx.state.theme;
    let mut body = VStack::new().height(Length::Auto).padding((1, 0, 0, 0));
    for field in WorktreeFormField::ORDER {
        body = body.child(form_row(ctx, form, field));
    }
    if let Some(error) = form.error.as_deref() {
        body = body.child(Text::new(error).style(Style::new().fg(theme.status.warning)));
    }
    if let Some(directory) = form.unignored.as_deref() {
        body = body.child(
            HStack::new()
                .height(Length::Auto)
                .padding((0, 1, 0, 2))
                .child(
                    Text::new(format!("{directory}/ is not ignored by Git"))
                        .style(Style::new().fg(theme.status.warning)),
                ),
        );
    }
    let mut hints = hint_row()
        .child(hint_button(ctx, "create", "enter", Msg::WorktreeFormSubmit))
        .child(hint_pill(theme, "next field", "tab"))
        .child(hint_button(
            ctx,
            "branches",
            "ctrl+b",
            Msg::WorktreeBranchesOpen,
        ));
    if form.unignored.is_some() && form.pending_exclude.is_none() {
        hints = hints.child(hint_button(ctx, "exclude", "ctrl+e", Msg::WorktreeExclude));
    }
    body = body.child(hints);
    action_palette_modal(ctx, "New worktree")
        .on_close(ctx.link().callback(|_| Msg::WorktreeFormClose))
        .child(body)
        .key("rozi-worktree-form-modal")
}

/// Cells before the branch: the current-checkout marker.
const MARKER_WIDTH: usize = 2;

const REMOVING: &str = "Removing…";

/// The path remains an alias, while the right edge carries checkout and work status.
struct WorktreeRow {
    branch: String,
    kind: Option<crate::view::vocabulary::CheckoutKind>,
    pull_request: Option<(String, Option<crate::git::pull_requests::WorkStatus>)>,
    current: bool,
    removing: bool,
    force: bool,
}

impl WorktreeRow {
    fn new(
        tree: &crate::git::worktrees::WorktreeInfo,
        picker: &crate::state::WorktreePickerState,
    ) -> Self {
        Self {
            branch: crate::view::vocabulary::checkout_branch(tree).to_string(),
            kind: crate::view::vocabulary::CheckoutKind::of(tree),
            pull_request: crate::view::vocabulary::pull_request_text(tree, &picker.statuses),
            current: tree.path == picker.cwd,
            removing: false,
            force: false,
        }
    }

    fn description(&self) -> String {
        if self.removing {
            return format!("  {REMOVING}");
        }
        if self.force {
            return crate::view::vocabulary::NEEDS_FORCE.into();
        }
        crate::view::vocabulary::fields([
            self.kind.map_or("", |kind| kind.label()),
            self.pull_request
                .as_ref()
                .map_or("", |(text, _)| text.as_str()),
        ])
    }

    /// Each part's colour: the kind's, then the pull request's.
    fn styles(&self, theme: &Theme) -> (Style, Style) {
        let muted = fg_only(&theme.muted);
        (
            self.kind.map_or(muted, |kind| kind.style(theme)),
            self.pull_request
                .as_ref()
                .and_then(|(_, status)| *status)
                .map_or(muted, |status| {
                    crate::view::vocabulary::work_status_style(theme, status)
                }),
        )
    }
}

/// Wide enough for the widest branch and status, within a
/// range that keeps a short list compact and a long one from spanning an ultrawide screen. The
/// modal is clamped to the viewport either way.
fn picker_width(widest_row: usize) -> u16 {
    // Frame border, row padding, and the gap between a label and its description.
    const CHROME: usize = 8;
    (widest_row + CHROME).clamp(72, 160) as u16
}

#[cfg(test)]
mod tests {
    use super::picker_width;

    #[test]
    fn the_picker_grows_with_its_widest_row_within_bounds() {
        assert_eq!(picker_width(20), 72);
        assert_eq!(picker_width(90), 98);
        assert_eq!(picker_width(400), 160);
    }
}
