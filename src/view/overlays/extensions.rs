use super::*;
use crate::config::{ReportKind, ReportRow, ReportSection, ReportTone};
use crate::view::vocabulary::SEPARATOR;
use tui_lipan::utils::spans::{line_text, line_width};
use tui_lipan::{ContentFormatter, FormatInput, FormattedBlock, FormattedDocument, FormattedLine};
use unicode_width::UnicodeWidthStr;

const EXTENSIONS_WIDTH: u16 = 84;
// Frame, search, divider, tabs, spacer and hints.
const EXTENSIONS_CHROME_ROWS: u16 = 8;
/// The description's rows, then the status with the gap above it, in a window with room for both.
const EXTENSIONS_FOOT_ROWS: u16 = 3 + 2;
/// Frame, horizontal padding and scrollbar.
const REPORT_CHROME_COLUMNS: u16 = 5;
/// Leave a cell free so a hanging value doesn't wrap again inside the document.
const REPORT_WRAP_SLACK: usize = 1;
/// Below this many columns, put a value under its label.
const REPORT_MIN_WRAP_WIDTH: usize = 20;
/// Columns one step of a report line's `indent` moves it.
const REPORT_INDENT_COLUMNS: usize = 2;
/// Indent of a list item's detail lines, under its bullet.
const REPORT_ITEM_INDENT: u16 = 2;
const EXTENSION_PROGRESS_MIN_WIDTH: u16 = 36;
const EXTENSION_PROGRESS_MAX_WIDTH: u16 = 64;

/// The Extensions manager with one searchable list for each tab.
pub(crate) fn extensions_overlay(ctx: &Context<AppRoot>) -> Element {
    use crate::ops::extensions_manager as manager;
    use crate::state::{ExtensionPickerRow, ExtensionsTab};

    let Some(state) = ctx.state.extensions.as_ref() else {
        return Text::new("").into();
    };
    let theme = &ctx.state.theme;
    let searching = !state.query.text().trim().is_empty();
    let installed_groups = manager::installed_groups(state);
    let installed_matches: usize = installed_groups.iter().map(|(_, rows)| rows.len()).sum();
    let catalog_rows = manager::visible_catalog(state);
    let installed_total = state.entries.len();
    let available_total = manager::available_catalog(state).count();
    let all_total = installed_total + available_total;
    let armed_accent = theme.status.error;
    let armed = state.pending_remove.as_deref();
    let (matches, total) = match state.tab {
        ExtensionsTab::All => (installed_matches + catalog_rows.len(), all_total),
        ExtensionsTab::Installed => (installed_matches, installed_total),
        ExtensionsTab::Available => (catalog_rows.len(), available_total),
    };

    let (items, targets) = extension_rows(ctx, state, installed_groups, &catalog_rows);

    let current = manager::selected_row(
        state,
        targets.contains(&Some(ExtensionPickerRow::Installed(state.selected))),
        state
            .catalog_selected
            .is_some_and(|index| targets.contains(&Some(ExtensionPickerRow::Catalog(index)))),
    );
    let selected_index =
        current.and_then(|row| targets.iter().position(|target| *target == Some(row)));
    let (selected_installed, description) = match current {
        Some(ExtensionPickerRow::Installed(index)) => {
            let entry = &state.entries[index];
            (Some(entry), entry.description.as_deref())
        }
        Some(ExtensionPickerRow::Catalog(index)) => (
            None,
            Some(state.catalog_entries[index].description.as_str()),
        ),
        None => (None, None),
    };
    let row_armed = selected_installed.is_some_and(|entry| armed == Some(entry.path.as_str()));
    let activate = if state.tab == ExtensionsTab::Installed {
        Msg::ExtensionsToggleSelected
    } else {
        Msg::ExtensionsOpenDetail
    };
    let actions = if state.tab == ExtensionsTab::Installed || selected_installed.is_some() {
        installed_actions(ctx, state, selected_installed, row_armed)
    } else {
        vec![
            OverlayAction::new("enter", "details", activate.clone(), current.is_some()),
            OverlayAction::new(
                "ctrl-i",
                "install from source",
                Msg::ExtensionsOpenInstall,
                true,
            ),
            OverlayAction::new("ctrl-r", "refresh", Msg::ExtensionsReload, true),
        ]
    };

    let targets: Arc<[Option<ExtensionPickerRow>]> = targets.into();
    let select_targets = targets.clone();
    let (mut list_rows, description) = super::palette::picker_list_layout(
        ctx,
        EXTENSIONS_WIDTH,
        EXTENSIONS_CHROME_ROWS,
        targets.len(),
        description,
    );
    let described = description.is_some();
    if described {
        let card = ctx.viewport().h * ACTION_PALETTE_MAX_HEIGHT_PERCENT / 100;
        list_rows =
            list_rows.min(card.saturating_sub(EXTENSIONS_CHROME_ROWS + EXTENSIONS_FOOT_ROWS));
    }
    let page = isize::from(i16::try_from(list_rows.saturating_sub(1).max(1)).unwrap_or(i16::MAX));
    let keys = key_handler(ctx, state.tab, targets, selected_index, page, &actions);
    let search = Input::bound(&state.query)
        .placeholder(match state.tab {
            ExtensionsTab::All => "Search extensions…",
            ExtensionsTab::Installed => "Search installed extensions…",
            ExtensionsTab::Available => "Search available extensions…",
        })
        .suffix(format!("{matches}/{total}"))
        .style(fg_only(&theme.muted))
        .focus_style(input_focus_style(theme))
        .placeholder_style(fg_only(&theme.muted))
        .suffix_style(fg_only(&theme.primary))
        .focus_suffix_style(fg_only(&theme.primary))
        .selection_style(theme.text_selection)
        .width(Length::Flex(1))
        .height(Length::Px(1))
        .border(false)
        .padding((0, 1))
        .on_change(ctx.link().callback(Msg::ExtensionsQueryChanged))
        .key_interceptor(keys)
        .key(extensions_key());
    let tab_labels = ExtensionsTab::ORDER.map(|tab| match tab {
        ExtensionsTab::All => format!("All {all_total}"),
        ExtensionsTab::Installed => manager::installed_tab_label(state),
        ExtensionsTab::Available => format!("Available {available_total}"),
    });
    let tabs = super::palette::picker_tabs(
        ctx,
        &tab_labels.each_ref().map(String::as_str),
        state.tab.index(),
        ctx.link()
            .callback(|event: TabsEvent| Msg::ExtensionsTabSelected(event.index)),
    );
    let (selection_left, selection_right) =
        crate::view::picker_selection_cap_glyphs(&ctx.state.config);
    let selection = picker_selection(theme, row_armed.then_some(armed_accent));
    let placeholder = empty_text(state, searching, available_total);
    let show_list = !items.is_empty() || !placeholder.is_empty();
    let list = List::new()
        .items(items)
        .selected(selected_index)
        .border(false)
        .selection_symbol(Some(selection_left))
        .selection_symbol_right(Some(selection_right))
        .selection_symbol_style(selection.cap)
        .unselected_symbol(Some(""))
        .selection_full_width(true)
        .selection_style(selection.row)
        .unfocused_selection_style(selection.row)
        .item_hover_style(Style::new().bg(theme.surface.element.elevate_by(0.08)))
        .item_horizontal_padding((0, 1))
        .header_horizontal_padding((0, 1))
        .scroll_wheel(true)
        .scrollbar(true)
        .scrollbar_config(modal_scrollbar_config(theme))
        .empty_text(placeholder)
        .empty_text_style(fg_only(&theme.muted))
        .height(Length::Px(list_rows))
        // Keyboard input stays in the search field; the list only takes clicks and the wheel.
        .focusable(false)
        .on_select(ctx.link().callback_opt(move |event: ListEvent| {
            let row = (*select_targets.get(event.index)?)?;
            Some(Msg::ExtensionsSelect(row))
        }))
        .on_activate(ctx.link().callback(move |_: ListEvent| activate.clone()));
    let mut body = VStack::new()
        .height(Length::Auto)
        .child(search)
        .child(super::palette::picker_divider(theme))
        .child(tabs)
        .child(Spacer::new().height(Length::Px(1)));
    if show_list {
        body = body.child(list);
        if let Some(description) = description {
            body = body.child(description);
        }
    }
    if let Some(status) = catalog_status(ctx, state, described) {
        body = body.child(status);
    }
    body = body.child(overlay_hints(ctx, &actions));
    with_desktop_modal_backdrop(
        ctx,
        Modal::new()
            .animation(crate::view::animation::picker_animation_for_ctx(ctx))
            .width(Length::Px(EXTENSIONS_WIDTH))
            // Content-sized and capped, with the top edge pinned so filtering shrinks it downward. The
            // reserve matches the install prompt's, which stacks one row below this frame.
            .height(Length::Auto)
            .max_height(Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT))
            .reserve_height(Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT))
            .border(false)
            .padding(0)
            .frame_style(Style::new().bg(theme.surface.element))
            .on_close(ctx.link().callback(|_| Msg::CloseExtensions))
            .child(super::palette::tabbed_picker_panel(
                ctx,
                "Extensions",
                Length::Auto,
                body.into(),
            )),
    )
    .key("rozi-extensions-modal")
    .semantic_name("Extensions")
}

fn extension_rows(
    ctx: &Context<AppRoot>,
    state: &crate::state::ExtensionsState,
    installed_groups: Vec<(&'static str, Vec<usize>)>,
    catalog_rows: &[usize],
) -> (Vec<ListItem>, Vec<Option<crate::state::ExtensionPickerRow>>) {
    use crate::state::{ExtensionPickerRow, ExtensionsTab};

    let theme = &ctx.state.theme;
    let mut items = Vec::new();
    let mut targets = Vec::new();
    if state.tab != ExtensionsTab::Installed && !catalog_rows.is_empty() {
        if state.tab == ExtensionsTab::All {
            items.push(section_item("Available", theme));
            targets.push(None);
        }
        for &index in catalog_rows {
            items.push(catalog_row(ctx, &state.catalog_entries[index]));
            targets.push(Some(ExtensionPickerRow::Catalog(index)));
        }
    }
    let installed_groups = match state.tab {
        ExtensionsTab::Available => Vec::new(),
        ExtensionsTab::All if !installed_groups.is_empty() => vec![(
            "Installed",
            installed_groups
                .into_iter()
                .flat_map(|(_, rows)| rows)
                .collect(),
        )],
        _ => installed_groups,
    };
    for (title, rows) in installed_groups {
        if !items.is_empty() {
            items.push(ListItem::spacer());
            targets.push(None);
        }
        items.push(section_item(title, theme));
        targets.push(None);
        for index in rows {
            let entry = &state.entries[index];
            items.push(installed_row(ctx, state, entry));
            targets.push(Some(ExtensionPickerRow::Installed(index)));
        }
    }
    (items, targets)
}

fn empty_text(
    state: &crate::state::ExtensionsState,
    searching: bool,
    available_total: usize,
) -> &'static str {
    use crate::state::ExtensionsTab;

    if state.tab != ExtensionsTab::Installed
        && state.catalog_entries.is_empty()
        && (state.catalog_loading || state.catalog_error.is_some())
    {
        return "";
    }
    match state.tab {
        _ if searching => "No matches",
        ExtensionsTab::Installed => "No extensions installed",
        ExtensionsTab::Available if available_total == 0 && !state.catalog_entries.is_empty() => {
            "All catalog extensions are installed"
        }
        ExtensionsTab::Available => "No extensions available",
        ExtensionsTab::All => "No extensions",
    }
}

fn section_item(title: &str, theme: &Theme) -> ListItem {
    ListItem::header(title).style(rozi_fg(theme).bold())
}

fn installed_row(
    ctx: &Context<AppRoot>,
    state: &crate::state::ExtensionsState,
    entry: &crate::config::ExtensionInfo,
) -> ListItem {
    let theme = &ctx.state.theme;
    if state.pending_remove.as_deref() == Some(entry.path.as_str()) {
        return super::palette::render_pending_confirm_item(
            entry.display_name(),
            theme.status.error,
            "again to remove",
            true,
        );
    }
    let problem = !matches!(
        entry.status,
        crate::config::ExtensionStatus::Loaded | crate::config::ExtensionStatus::Disabled
    );
    let style = fg_only(if problem {
        &theme.muted
    } else {
        &theme.primary
    });
    let label = entry.display_name();
    let id = entry.id.as_deref();
    let updating = id.is_some_and(|id| state.updating.contains(id));
    let checking = id.is_some_and(|id| {
        state.update_checks.get(id) == Some(&crate::state::ExtensionUpdateCheck::Checking)
    });
    let description = crate::ops::extensions_manager::extension_description(entry, state);
    let description = if state.tab == crate::state::ExtensionsTab::All
        && entry.status == crate::config::ExtensionStatus::Disabled
    {
        format!("Disabled · {description}")
    } else {
        description
    };
    let trusted = state.trusted_paths.contains(entry.path.as_str());
    let description = fit_description(label, &description, extension_row_width(trusted));
    let spans = extension_label(ctx, label, style, trusted);
    let row = picker_row(spans, description.as_str(), style);
    if updating {
        row.description(crate::ops::extensions_manager::EXTENSION_UPDATING_LABEL)
            .description_style(style)
            .description_spinner(crate::view::vocabulary::picker_circle_spinner(
                Style::new().fg(theme.status.info),
            ))
    } else if checking {
        // The spinner's slot replaces picker_row's leading separator, keeping the row's width and
        // sitting one cell from the version.
        row.description(description).description_spinner(
            crate::view::vocabulary::picker_circle_spinner(fg_only(&theme.muted)),
        )
    } else {
        row
    }
}

fn extension_row_width(trusted: bool) -> u16 {
    // The marker takes one cell and is separated from the name by a space.
    EXTENSIONS_WIDTH - u16::from(trusted) * 2
}

fn extension_label(ctx: &Context<AppRoot>, label: &str, style: Style, trusted: bool) -> Vec<Span> {
    let mut spans = vec![Span::new(label).style(style)];
    if trusted {
        let marker = crate::view::vocabulary::extension_trust_marker(ctx.state.config.nerd_icons);
        spans.push(Span::new(format!(" {marker}")).style(fg_only(&ctx.state.theme.muted)));
    }
    spans
}

fn catalog_row(ctx: &Context<AppRoot>, entry: &crate::extension_catalog::CatalogEntry) -> ListItem {
    let theme = &ctx.state.theme;
    let reason = entry.incompatibility();
    let style = fg_only(if reason.is_some() {
        &theme.muted
    } else {
        &theme.primary
    });
    let trusted = entry.is_trusted();
    let label = extension_label(ctx, &entry.title, style, trusted);
    match reason {
        Some(reason) => picker_row(
            label,
            fit_description(&entry.title, &reason, extension_row_width(trusted)),
            Style::new().fg(theme.status.warning),
        ),
        None => ListItem::from_spans(label),
    }
}

/// `update` on a row a check found a newer revision for, otherwise `check`, which asks every Git
/// installation's remote again. Nothing starts while an update runs, and `check` waits until some
/// installation is not already being checked.
fn update_busy(ctx: &Context<AppRoot>) -> bool {
    ctx.state.extension_update.is_some()
}

fn update_action(
    ctx: &Context<AppRoot>,
    state: &crate::state::ExtensionsState,
    id: Option<&str>,
) -> OverlayAction {
    let available = matches!(
        id.and_then(|id| state.update_checks.get(id)),
        Some(crate::state::ExtensionUpdateCheck::Available { .. })
    );
    let checkable = state.installation_kinds.iter().any(|(id, kind)| {
        *kind == crate::extension_installation::InstallKind::Git
            && state.update_checks.get(id) != Some(&crate::state::ExtensionUpdateCheck::Checking)
    });
    OverlayAction::new(
        "ctrl-u",
        if available { "update" } else { "check" },
        Msg::ExtensionsUpdateSelected,
        !update_busy(ctx) && (available || checkable),
    )
}

/// Shown only when there is more than one update to run; a single one is `Ctrl+U` on its row.
fn update_all_action(
    ctx: &Context<AppRoot>,
    state: &crate::state::ExtensionsState,
) -> OverlayAction {
    OverlayAction::new(
        "ctrl-y",
        "update all",
        Msg::ExtensionsUpdateAll,
        !update_busy(ctx) && crate::ops::extensions_manager::updatable_ids(state).len() > 1,
    )
}

fn installed_actions(
    ctx: &Context<AppRoot>,
    state: &crate::state::ExtensionsState,
    selected: Option<&crate::config::ExtensionInfo>,
    armed: bool,
) -> Vec<OverlayAction> {
    let toggle = selected.is_some_and(|entry| {
        matches!(
            entry.status,
            crate::config::ExtensionStatus::Loaded | crate::config::ExtensionStatus::Disabled
        )
    });
    let manifest =
        selected.is_some_and(|entry| state.manifest_entries.contains(entry.path.as_str()));
    let removable = !update_busy(ctx)
        && selected.is_some_and(|entry| state.removable_entries.contains(entry.path.as_str()));
    let selected_id = selected.and_then(|entry| entry.id.as_deref());
    let update = update_action(ctx, state, selected_id);
    let on_all = state.tab == crate::state::ExtensionsTab::All;
    vec![
        if on_all {
            OverlayAction::new(
                "enter",
                "details",
                Msg::ExtensionsOpenDetail,
                selected.is_some(),
            )
        } else {
            OverlayAction::new(
                "enter",
                if selected
                    .is_some_and(|entry| entry.status == crate::config::ExtensionStatus::Disabled)
                {
                    "enable"
                } else {
                    "disable"
                },
                Msg::ExtensionsToggleSelected,
                toggle,
            )
        },
        OverlayAction::new(
            "ctrl-d",
            "details",
            Msg::ExtensionsOpenDetail,
            !on_all && selected.is_some(),
        ),
        OverlayAction::new(
            "ctrl-i",
            if on_all {
                "install from source"
            } else {
                "install"
            },
            Msg::ExtensionsOpenInstall,
            true,
        ),
        update,
        update_all_action(ctx, state),
        OverlayAction::new(
            "ctrl-r",
            if on_all { "refresh" } else { "reload" },
            Msg::ExtensionsReload,
            true,
        ),
        OverlayAction::new(
            "ctrl-o",
            "open manifest",
            Msg::ExtensionsOpenManifest,
            manifest,
        ),
        OverlayAction::destructive(
            ctx,
            "remove",
            Msg::ExtensionsRemoveSelected,
            removable,
            armed,
        ),
    ]
}

/// Keys for the search field, which keeps focus: the arrows and Page keys move the selection,
/// `Tab`, `Shift+Tab`, `Left`, and `Right` switch tabs, and the footer actions take their keys.
fn key_handler(
    ctx: &Context<AppRoot>,
    tab: crate::state::ExtensionsTab,
    targets: Arc<[Option<crate::state::ExtensionPickerRow>]>,
    selected: Option<usize>,
    page: isize,
    actions: &[OverlayAction],
) -> KeyHandler {
    let actions = actions
        .iter()
        .filter(|action| action.enabled && action.intercept)
        .map(|action| (action.key.clone(), action.msg.clone()))
        .collect::<Vec<_>>();
    let switch = move |steps: isize| Msg::ExtensionsTabSelected(tab.stepped(steps).index());
    ctx.link().key_handler(move |key| {
        let direction = key.left_alt_arrow();
        let plain = direction.is_some() || (!key.mods.ctrl && !key.mods.alt && !key.mods.super_key);
        let navigation = match direction.unwrap_or(key.code) {
            KeyCode::Tab if plain && !key.mods.shift => Some(switch(1)),
            KeyCode::BackTab | KeyCode::Tab if plain => Some(switch(-1)),
            KeyCode::Left if plain && !key.mods.shift => Some(switch(-1)),
            KeyCode::Right if plain && !key.mods.shift => Some(switch(1)),
            code if plain && !key.mods.shift => {
                let step = match code {
                    KeyCode::Up => Some((-1, true)),
                    KeyCode::Down => Some((1, true)),
                    KeyCode::PageUp => Some((-page, false)),
                    KeyCode::PageDown => Some((page, false)),
                    KeyCode::Home => Some((isize::MIN, false)),
                    KeyCode::End => Some((isize::MAX, false)),
                    _ => None,
                };
                step.and_then(|(delta, wrap)| {
                    let index =
                        super::palette::stepped_selectable_row(&targets, selected, delta, wrap)?;
                    targets[index].map(Msg::ExtensionsSelect)
                })
            }
            _ => None,
        };
        navigation.or_else(|| {
            actions
                .iter()
                .find(|(binding, _)| binding.matches_sequence(&[key]))
                .map(|(_, msg)| msg.clone())
        })
    })
}

/// The discovery status row: a spinner while the index is fetched, the failure when it could not
/// be, and otherwise, where there is room for it, a word for agents the index has nothing for. A
/// group cannot carry these, since the palette hides a group with no selectable rows.
fn catalog_status(
    ctx: &Context<AppRoot>,
    state: &crate::state::ExtensionsState,
    below_description: bool,
) -> Option<Element> {
    if state.tab == crate::state::ExtensionsTab::Installed {
        return None;
    }
    let theme = &ctx.state.theme;
    let listed = !state.catalog_entries.is_empty();
    let content: Element = if state.catalog_loading {
        Spinner::new()
            .spinner_style(SpinnerStyle::Dots)
            .label(if listed {
                "refreshing index"
            } else {
                "loading index"
            })
            .style(Style::new().fg(theme.status.info))
            .label_style(fg_only(&theme.muted))
            .into()
    } else if let Some(error) = state.catalog_error.as_deref() {
        let label = if listed {
            "index not refreshed"
        } else {
            "catalog unavailable"
        };
        Text::new(format!("{label} · {error}"))
            .overflow(Overflow::Ellipsis)
            .style(Style::new().fg(theme.status.warning))
            .into()
    } else {
        if !below_description {
            return None;
        }
        Text::new("Other agents, such as Gemini and Cursor, work without an extension")
            .overflow(Overflow::Ellipsis)
            .style(fg_only(&theme.muted))
            .into()
    };
    // Directly under the description it would read as its next line.
    let gap = u16::from(below_description);
    Some(
        HStack::new()
            .height(Length::Px(1 + gap))
            .padding((gap, 1, 0, 1))
            .child(content)
            .into(),
    )
}

/// A running installation's progress, stacked one row below the report or prompt that started it,
/// like every card raised over a list overlay. `Esc` closes that dialog; the installation goes on.
pub(crate) fn extension_install_progress_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(install) = crate::ops::extensions_manager::visible_install(&ctx.state) else {
        return Text::new("").into();
    };
    let theme = &ctx.state.theme;
    // A report replaces the picker, so its progress is one card below it. The prompt stacks on the
    // picker, so its progress is one more below that.
    let (close, layers) = match install.repository {
        Some(_) => (Msg::CloseExtensionDetail, 1),
        None => (Msg::ExtensionsCloseInstall, 2),
    };
    let mut row = HStack::new()
        .height(Length::Px(1))
        .gap(1)
        .child(
            Spinner::new()
                .spinner_style(SpinnerStyle::Dots)
                .style(Style::new().fg(theme.status.info)),
        )
        .child(
            Text::new(format!("Installing {}", install.label))
                .overflow(Overflow::Ellipsis)
                .style(fg_only(&theme.primary).bold()),
        );
    if let Some(detail) = install.detail.as_deref() {
        row = row.child(
            Text::new(detail.to_string())
                .overflow(Overflow::Ellipsis)
                .style(fg_only(&theme.muted)),
        );
    }
    crate::view::stack_modal(
        ctx,
        action_palette_modal(ctx, "Installing extension"),
        crate::view::ACTION_PALETTE_MAX_HEIGHT_PERCENT,
        layers,
    )
    .width(Length::Auto)
    .height(Length::Auto)
    .on_close(ctx.link().callback(move |_| close.clone()))
    .child(
        VStack::new()
            .height(Length::Auto)
            .padding((1, 1, 1, 1))
            .child(row),
    )
    .key("rozi-extension-install-progress-modal")
    .min_width(Length::Px(EXTENSION_PROGRESS_MIN_WIDTH))
    .max_width(Length::Px(EXTENSION_PROGRESS_MAX_WIDTH))
}

pub(crate) fn extension_detail_overlay(ctx: &Context<AppRoot>) -> Element {
    if ctx
        .state
        .extensions
        .as_ref()
        .and_then(|state| state.catalog_detail.as_ref())
        .is_some()
    {
        return catalog_extension_detail_overlay(ctx);
    }
    let Some((state, detail)) = ctx
        .state
        .extensions
        .as_ref()
        .and_then(|state| state.detail.as_ref().map(|detail| (state, detail)))
    else {
        return Text::new("").into();
    };
    let Some(entry) = state.entries.iter().find(|entry| entry.path == detail.path) else {
        return Text::new("").into();
    };
    let removable = !update_busy(ctx) && state.removable_entries.contains(entry.path.as_str());
    let armed = state.pending_remove.as_deref() == Some(entry.path.as_str());
    let actions = vec![
        update_action(ctx, state, entry.id.as_deref()),
        OverlayAction::new("ctrl-y", "copy report", Msg::ExtensionsCopyReport, true),
        OverlayAction::new(
            "ctrl-o",
            "open manifest",
            Msg::ExtensionsOpenManifest,
            state.manifest_entries.contains(entry.path.as_str()),
        ),
        OverlayAction::new(
            "ctrl-l",
            "open homepage",
            Msg::ExtensionsOpenLink,
            entry.homepage.is_some(),
        ),
        OverlayAction::destructive(
            ctx,
            "remove",
            Msg::ExtensionsRemoveSelected,
            removable,
            armed,
        )
        .cue_in_hint(),
    ];
    extension_report_modal(
        ctx,
        &format!("Extensions · {}", entry.display_name()),
        "rozi-extension-detail-modal",
        entry.description.as_deref(),
        &detail.sections,
        &actions,
    )
}

fn catalog_extension_detail_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(detail) = ctx
        .state
        .extensions
        .as_ref()
        .and_then(|state| state.catalog_detail.as_ref())
    else {
        return Text::new("").into();
    };
    let entry = &detail.entry;
    let compatible = entry.incompatibility().is_none();
    let installed =
        ctx.state.extensions.as_ref().is_some_and(|state| {
            crate::ops::extensions_manager::catalog_entry_installed(state, entry)
        });
    // This entry's own installation shows its progress on top of the report; either way a running
    // installation blocks starting a second.
    let busy = ctx.state.extension_install.is_some();
    // An installed entry is managed from its Installed row, so Enter goes there instead.
    let primary = if installed {
        OverlayAction::new("enter", "manage", Msg::ExtensionsManageCatalogEntry, true)
    } else {
        OverlayAction::new(
            "enter",
            "install",
            Msg::ExtensionsSubmitCatalogInstall,
            compatible && !busy,
        )
    };
    let actions = vec![
        primary,
        OverlayAction::new("ctrl-l", "open source", Msg::ExtensionsOpenLink, true),
    ];
    let sections = crate::ops::extensions_manager::catalog_report_sections(
        entry,
        installed,
        detail.error.as_deref(),
    );
    let title = if installed {
        format!("Extensions · {}", entry.title)
    } else {
        format!("Install extension · {}", entry.title)
    };
    extension_report_modal(
        ctx,
        &title,
        "rozi-catalog-extension-detail-modal",
        Some(&entry.description),
        &sections,
        &actions,
    )
}

fn extension_report_modal(
    ctx: &Context<AppRoot>,
    title: &str,
    key: &'static str,
    description: Option<&str>,
    sections: &[ReportSection],
    actions: &[OverlayAction],
) -> Element {
    let theme = &ctx.state.theme;
    let width = EXTENSIONS_WIDTH
        .min(ctx.viewport().w)
        .saturating_sub(REPORT_CHROME_COLUMNS)
        .max(1);
    let mut report = ExtensionReport::new(theme, usize::from(width));
    let cap = ctx.viewport().h * ACTION_PALETTE_MAX_HEIGHT_PERCENT / 100;
    // In a 24-row terminal, reclaim the gap under the description for the source line.
    report.describe(description, sections, cap < 16);
    // Keep the document's source lines aligned with the compact display. Ctrl+Y still copies
    // the complete installed report directly from its diagnostic sections.
    let text = report
        .lines
        .iter()
        .map(|line| line_text(&line.spans))
        .collect::<Vec<_>>()
        .join("\n");
    let document = DocumentView::new(text)
        .height(report.height(cap, actions))
        .formatter(ExtensionReportFormatter(report.lines))
        .wrap(true)
        .line_numbers(false)
        .border(false)
        .padding((0, 1, 0, 1))
        .scrollbar(true)
        .scrollbar_config(modal_scrollbar_config(theme))
        // The document owns focus so arrows and Page keys scroll long reports.
        .focusable(true)
        .style(fg_only(&theme.primary))
        .focus_content_style(fg_only(&theme.primary))
        .on_key(overlay_interceptor(ctx, actions))
        .key(extension_detail_key());
    let content = VStack::new()
        .height(Length::Auto)
        .child(document)
        .child(overlay_hints(ctx, actions));
    action_palette_modal_with_width(ctx, title, EXTENSIONS_WIDTH)
        .on_close(ctx.link().callback(|_| Msg::CloseExtensionDetail))
        .child(content)
        .key(key)
}

struct ExtensionReport {
    lines: Vec<FormattedLine>,
    width: usize,
    heading: Style,
    value: Style,
    muted: Style,
    success: Style,
    warning: Style,
    error: Style,
    home: Option<String>,
}

impl ExtensionReport {
    fn new(theme: &Theme, width: usize) -> Self {
        Self {
            lines: Vec::new(),
            width,
            heading: rozi_fg(theme).bold(),
            value: fg_only(&theme.primary),
            muted: fg_only(&theme.muted),
            success: Style::new().fg(theme.status.success),
            warning: Style::new().fg(theme.status.warning),
            error: Style::new().fg(theme.status.error),
            home: crate::platform::paths::home_directory(),
        }
    }

    fn line(&mut self, indent: u16, spans: Vec<Span>) {
        self.lines.push(FormattedLine {
            spans,
            source_line: self.lines.len(),
            indent,
            links: Vec::new(),
        });
    }

    /// Short reports size to their contents. For longer ones the document takes the space
    /// left after the footer wraps, so all shortcuts stay visible and the report scrolls.
    fn height(&self, cap: u16, actions: &[OverlayAction]) -> Length {
        // Two borders and the gap above the hints. Budget one row per hint at most.
        let chrome = 3 + actions.iter().filter(|action| action.shows_hint()).count();
        let rows: usize = self
            .lines
            .iter()
            .map(|line| {
                let width =
                    line_width(&line.spans) + usize::from(line.indent) * REPORT_INDENT_COLUMNS;
                if width <= self.width {
                    1
                } else {
                    // Leave room for word wrapping before the right edge.
                    width.div_ceil((self.width * 3 / 4).max(1))
                }
            })
            .sum();
        if rows + chrome <= usize::from(cap) {
            Length::Auto
        } else {
            Length::Flex(1)
        }
    }

    fn describe(&mut self, description: Option<&str>, sections: &[ReportSection], compact: bool) {
        if let Some(text) = description.filter(|text| !text.trim().is_empty()) {
            let paragraph = text.split_whitespace().collect::<Vec<_>>().join(" ");
            self.line(0, vec![Span::new(paragraph).style(self.value)]);
        }
        for section in sections {
            let overview = section.title == "Overview";
            if !(self.lines.is_empty() || compact && overview) {
                self.line(0, vec![Span::new("")]);
            }
            if !overview {
                self.line(0, vec![Span::new(section.title).style(self.heading)]);
            }
            match section.title {
                "Overview" | "Source" | "Contributions" => self.fields(&section.rows),
                "Trust" => {
                    for row in &section.rows {
                        self.trust(row);
                    }
                }
                _ => self.rows(section.rows.iter()),
            }
        }
    }

    /// Keep a count with its noun and a commit with its repository whenever they fit.
    fn fields(&mut self, rows: &[ReportRow]) {
        let mut fields = Vec::new();
        let mut details = Vec::new();
        let mut trust = None;
        for row in rows {
            let text = match row.label.as_str() {
                "Version" if row.tone == ReportTone::Muted => continue,
                "Status" => crate::view::capitalized(&row.value),
                "Update" if row.tone == ReportTone::Accent => {
                    format!("Update available {}", row.value)
                }
                "Update" if row.value == "checking…" => "Checking for updates…".to_string(),
                "Update" => crate::view::capitalized(&row.value),
                "Trust" => {
                    trust = Some(row);
                    continue;
                }
                "Homepage" | "Update check" => {
                    details.push(row);
                    continue;
                }
                _ => row.value.clone(),
            };
            if !fields.is_empty() {
                if line_width(&fields) + SEPARATOR.width() + text.width() > self.width {
                    self.line(0, std::mem::take(&mut fields));
                } else {
                    fields.push(Span::new(SEPARATOR).style(self.muted));
                }
            }
            fields.push(Span::new(text).style(self.tone(row.tone)));
        }
        if !fields.is_empty() {
            self.line(0, fields);
        }
        self.rows(details.into_iter());
        if let Some(row) = trust {
            self.trust(row);
        }
    }

    fn rows<'a>(&mut self, rows: impl Iterator<Item = &'a ReportRow> + Clone) {
        let width = rows
            .clone()
            .map(|row| row.label.width())
            .max()
            .unwrap_or_default();
        for row in rows {
            self.row(width, row);
        }
    }

    fn trust(&mut self, row: &ReportRow) {
        let marker = match row.tone {
            ReportTone::Success => "✓ ",
            ReportTone::Warning => "⚠ ",
            _ => "  ",
        };
        let style = self.tone(row.tone);
        self.wrapped(0, vec![Span::new(marker).style(style)], &row.value, style);
    }

    fn row(&mut self, label_width: usize, row: &ReportRow) {
        let tone = self.tone(row.tone);
        if row.value.contains('\n') {
            let name = match row.tone {
                ReportTone::Accent => self.value.bold(),
                _ => tone.bold(),
            };
            self.line(
                0,
                vec![
                    Span::new("• ").style(self.heading),
                    Span::new(row.label.as_str()).style(name),
                ],
            );
            for detail in row.value.lines() {
                let detail = compact_home_paths(detail, self.home.as_deref());
                let (key, value) = match detail.split_once(": ") {
                    Some((key, value)) => (format!("{key}: "), value),
                    None => (String::new(), detail.as_str()),
                };
                let style = match row.tone {
                    ReportTone::Warning | ReportTone::Error => tone,
                    _ => self.value,
                };
                self.wrapped(
                    REPORT_ITEM_INDENT,
                    vec![Span::new(key).style(self.muted)],
                    value,
                    style,
                );
            }
        } else {
            let value = compact_home_paths(&row.value, self.home.as_deref());
            let label_style = match row.kind {
                ReportKind::Command(_) => self.value,
                _ => self.muted,
            };
            let gap = " ".repeat(label_width - row.label.width() + 3);
            self.wrapped(
                0,
                vec![Span::new(format!("{}{gap}", row.label)).style(label_style)],
                &value,
                tone,
            );
        }
    }

    /// Keep continuation lines under their value. When a long key leaves too little room,
    /// put the value on its own indented line instead.
    fn wrapped(&mut self, indent: u16, mut lead: Vec<Span>, text: &str, style: Style) {
        let lead_width = line_width(&lead);
        let mut hang = usize::from(indent) * REPORT_INDENT_COLUMNS + lead_width;
        if hang + REPORT_MIN_WRAP_WIDTH > self.width && lead_width > 2 {
            self.line(indent, lead);
            hang = usize::from(indent + 1) * REPORT_INDENT_COLUMNS;
            lead = vec![Span::new("  ")];
        }
        let width = self.width.saturating_sub(hang + REPORT_WRAP_SLACK).max(1);
        let mut chunks = wrap_report_text(text, width).into_iter();
        lead.push(Span::new(chunks.next().unwrap_or_default()).style(style));
        self.line(indent, lead);
        for chunk in chunks {
            self.line(
                0,
                vec![Span::new(" ".repeat(hang)), Span::new(chunk).style(style)],
            );
        }
    }

    fn tone(&self, tone: ReportTone) -> Style {
        match tone {
            ReportTone::Plain => self.value,
            ReportTone::Accent => self.heading,
            ReportTone::Success => self.success,
            ReportTone::Warning => self.warning,
            ReportTone::Error => self.error,
            ReportTone::Muted => self.muted,
        }
    }
}

fn compact_home_paths(value: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|home| !home.is_empty()) else {
        return value.to_string();
    };
    let mut compact = String::with_capacity(value.len());
    let mut cursor = 0;
    while let Some(relative) = value[cursor..].find(home) {
        let start = cursor + relative;
        let end = start + home.len();
        let prefix_boundary = value[..start].chars().next_back().is_none_or(|previous| {
            matches!(
                previous,
                ' ' | '\t' | '\n' | '\r' | '"' | '\'' | '=' | '[' | '(' | '{' | ',' | ';' | ':'
            )
        });
        let path_boundary = value[end..]
            .chars()
            .next()
            .is_none_or(|next| matches!(next, '/' | '\\'));
        if prefix_boundary && path_boundary {
            compact.push_str(&value[cursor..start]);
            compact.push('~');
            cursor = end;
        } else {
            compact.push_str(&value[cursor..end]);
            cursor = end;
        }
    }
    compact.push_str(&value[cursor..]);
    compact
}

#[derive(Clone)]
struct ExtensionReportFormatter(Vec<FormattedLine>);

impl ContentFormatter for ExtensionReportFormatter {
    fn format(&self, _input: FormatInput<'_>) -> FormattedDocument {
        FormattedDocument {
            blocks: vec![FormattedBlock::Lines(self.0.clone())],
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn clone_box(&self) -> Box<dyn ContentFormatter> {
        Box::new(self.clone())
    }
}

/// Breaks `text` into lines of at most `width` columns at spaces. A word wider than a line, such as
/// a path or a JSON list without spaces, is cut after its last `/`, `,` or `-` that fits, or at the
/// width when it has none.
fn wrap_report_text(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0;
    for word in text.split(' ') {
        let mut word = word;
        let mut word_width = word.chars().count();
        while word_width > width {
            if current_width > 0 {
                lines.push(std::mem::take(&mut current));
                current_width = 0;
            }
            let fit: Vec<(usize, char)> = word.char_indices().take(width).collect();
            let cut = fit
                .iter()
                .rposition(|(_, ch)| matches!(ch, '/' | ',' | '-'))
                .filter(|&at| at + 1 > width / 2)
                .map_or(fit.len(), |at| at + 1);
            let end = word
                .char_indices()
                .nth(cut)
                .map_or(word.len(), |(byte, _)| byte);
            lines.push(word[..end].to_string());
            word = &word[end..];
            word_width = word.chars().count();
        }
        if current_width > 0 && current_width + 1 + word_width > width {
            lines.push(std::mem::take(&mut current));
            current_width = 0;
        }
        if current_width > 0 {
            current.push(' ');
            current_width += 1;
        }
        current.push_str(word);
        current_width += word_width;
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

#[cfg(test)]
mod extension_report_tests {
    use super::{compact_home_paths, wrap_report_text};

    #[test]
    fn report_text_wraps_at_spaces_and_cuts_long_words_at_separators() {
        assert_eq!(
            wrap_report_text("split aware navigation policy", 14),
            ["split aware", "navigation", "policy"]
        );
        assert_eq!(wrap_report_text("", 10), [""]);
        let lines = wrap_report_text(r#"["python","/data/ext/bin/install_hooks.py"]"#, 20);
        assert!(
            lines.iter().all(|line| line.chars().count() <= 20),
            "{lines:?}"
        );
        assert_eq!(
            lines.concat(),
            r#"["python","/data/ext/bin/install_hooks.py"]"#
        );
        assert!(
            lines[0].ends_with(',') || lines[0].ends_with('/'),
            "{lines:?}"
        );
    }

    #[test]
    fn report_paths_collapse_home_prefixes_without_touching_sibling_names() {
        assert_eq!(
            compact_home_paths(
                r#"launch: ["/home/you/bin/tool"] env: ROOT=/home/you/project"#,
                Some("/home/you"),
            ),
            r#"launch: ["~/bin/tool"] env: ROOT=~/project"#
        );
        assert_eq!(
            compact_home_paths("/home/youssef/project", Some("/home/you")),
            "/home/youssef/project"
        );
        assert_eq!(
            compact_home_paths("/prefix/home/you/project", Some("/home/you")),
            "/prefix/home/you/project"
        );
    }
}
