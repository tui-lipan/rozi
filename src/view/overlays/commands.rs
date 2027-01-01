use super::*;
use crate::commands::{CommandSection, PaletteListing};
use crate::state::CommandPaletteQuery;
use tui_lipan::{PointerShape, SearchEntry};

/// Whether `registry_id` names a `[[commands]]` entry its extension has hidden from the palette.
fn hidden_named_command(ctx: &Context<AppRoot>, registry_id: &str) -> bool {
    registry_id.strip_prefix("command.").is_some_and(|id| {
        ctx.state.config.commands.iter().any(|command| {
            command.id == id && !crate::ops::command_visibility::palette_lists(&ctx.state, command)
        })
    })
}

/// Commands while the extension command it handed off to is still running: the list no longer
/// responds to anything, so it says what it is waiting on and that leaving does not stop it.
fn handoff_running(ctx: &Context<AppRoot>, label: &str) -> Element {
    let theme = &ctx.state.theme;
    let body = VStack::new()
        .height(Length::Auto)
        .padding((1, 2, 1, 2))
        .child(
            Spinner::new()
                .spinner_style(SpinnerStyle::Dots)
                .label(format!("Running “{label}”…"))
                .style(Style::new().fg(theme.status.info))
                .label_style(fg_only(&theme.primary)),
        )
        .child(
            Text::new("Esc closes this; the command keeps running.")
                .style(fg_only(&theme.muted))
                .height(Length::Px(1)),
        );
    action_palette(ctx, "Commands", palette_key(), Msg::ClosePalette, body, 60)
}

pub(crate) fn palette_overlay(ctx: &Context<AppRoot>) -> Element {
    if let Some(handoff) = ctx
        .state
        .command_palette_handoff
        .as_ref()
        .filter(|handoff| handoff.running)
    {
        return handoff_running(ctx, &handoff.label);
    }
    // Commands (labels, categories, live keybinding hints, and the handler to run) come
    // straight from the registry `commands/` builds. `commands::palette_listing` says which ids
    // appear here, and which only once there is a query; the help overlay remains the full
    // reference, including the frequent toggles this intentionally omits. Each
    // section header appears once, in `CommandSection` order, however its entries registered.
    let mut groups: Vec<(CommandSection, Vec<SearchEntry<Callback<()>>>)> = Vec::new();
    let mut disabled_reasons = std::collections::HashMap::new();
    let mut toggle_sidebar = None;
    let query = ctx.state.command_palette_query;
    for entry in ctx.command_registry().entries() {
        let workspace_action = crate::commands::workspace_command_action(entry.id.as_str());
        let action = workspace_action.or_else(|| Action::from_id(entry.id.as_str()));
        let offered = match crate::commands::palette_listing(entry.id.as_str()) {
            PaletteListing::Listed => true,
            PaletteListing::SearchOnly => query != CommandPaletteQuery::Empty,
            PaletteListing::Hidden => false,
        };
        if !offered
            || action.is_some_and(|action| !crate::commands::palette_visible(action, &ctx.state))
            || hidden_named_command(ctx, entry.id.as_str())
        {
            continue;
        }
        // Resolved here rather than at registration, which a workspace rename does not repeat.
        let label = workspace_action.map_or_else(
            || entry.label.to_string(),
            |action| crate::commands::resolved_label(action, "", &ctx.state),
        );
        let section = CommandSection::of(&entry);
        let disabled_reason =
            action.and_then(|action| crate::commands::action_disabled_reason(action, &ctx.state));
        let handler = if let Some(reason) = disabled_reason.as_ref() {
            disabled_reasons.insert(label.clone(), reason.clone());
            Callback::new(|_| {})
        } else {
            entry.handler.clone()
        };
        let mut item = SearchEntry::Item(
            SearchItem::new(label, handler)
                .aliases(command_palette_aliases(entry.id.as_str()))
                .priority(i32::from(
                    query == CommandPaletteQuery::Sidebar && entry.id.as_str() == "toggle-sidebar",
                )),
        );
        let hint = entry.keybinding_hint.as_deref().unwrap_or("");
        if let Some(reason) = disabled_reason.as_deref() {
            item = item.description(picker_description(reason));
        } else if matches!(action, Some(Action::KillSession | Action::RestartSession))
            && let Some(name) = ctx.state.current().session_name.as_deref()
            && ctx
                .state
                .linked_kill_warning(
                    name,
                    ctx.state.current().remote_target.as_ref(),
                    action == Some(Action::RestartSession),
                )
                .is_some()
        {
            // Choosing a command is itself confirmation. Keep its consequence
            // short enough to read alongside the action in the results.
            item = item.description(picker_description(crate::view::vocabulary::fields([
                "Disconnects linked panes",
                hint,
            ])));
        } else if !hint.is_empty() {
            item = item.description(picker_description(hint));
        }
        let group = match groups.iter().position(|(known, _)| *known == section) {
            Some(group) => group,
            None => {
                groups.push((section.clone(), Vec::new()));
                groups.len() - 1
            }
        };
        if entry.id.as_str() == "toggle-sidebar" {
            toggle_sidebar = Some((section, groups[group].1.len()));
        }
        groups[group].1.push(item);
    }
    groups.sort_by_key(|(section, _)| section.rank());
    // The palette counts items in the order it lists them, which sorting has just settled.
    let toggle_sidebar_index = toggle_sidebar.map(|(section, item)| {
        let before = groups.iter().take_while(|(known, _)| *known != section);
        before.map(|(_, items)| items.len()).sum::<usize>() + item
    });

    let entries = command_entries_with_groups(
        groups
            .into_iter()
            .map(|(section, items)| (section.title().to_string(), items)),
    );
    let mut palette = action_search_palette(ctx, entries, "Search commands…")
        // Search-only rows arrive after the first keystroke already highlighted a match. Moving
        // this seed with the query makes the palette pick its best match again.
        .initial_selected_item_index(match query {
            CommandPaletteQuery::Empty => Some(0),
            CommandPaletteQuery::Text => None,
            CommandPaletteQuery::Sidebar => toggle_sidebar_index,
        })
        .on_query_change(
            ctx.link()
                .callback(|query: Arc<str>| Msg::CommandPaletteQueryChanged(query.to_string())),
        );
    if !disabled_reasons.is_empty() {
        let disabled_style = fg_only(&ctx.state.theme.border);
        palette = palette.render_item(Arc::new(move |item, _highlight| {
            let reason = disabled_reasons.get(item.label.as_ref())?;
            Some(
                super::palette::picker_row(
                    [Span::new(item.label.as_ref()).style(disabled_style)],
                    reason.as_str(),
                    disabled_style,
                )
                .pointer_shape(PointerShape::Default),
            )
        }));
    }

    action_palette(
        ctx,
        "Commands",
        palette_key(),
        Msg::ClosePalette,
        palette,
        60,
    )
}

pub(crate) fn launcher_picker(
    ctx: &Context<AppRoot>,
    picker: &crate::state::LauncherPicker,
) -> Element {
    use crate::ops::context_menu::{ContextMenuMsg, agents};
    use crate::view::context_menu::{launcher_detail, launcher_label};

    if let Some(query) = &picker.project_query {
        let mut rows = Vec::new();
        if ctx.state.current().path_family.is_absolute(query) && !query.contains(char::is_control) {
            rows.push(SearchEntry::Item(
                SearchItem::new(query.clone(), query.clone()).description("Use folder"),
            ));
        } else {
            for (path, branch) in &picker.projects {
                let mut label = crate::state::projects::path_name(path);
                if let Some(branch) = branch {
                    label.push_str(&format!(" · {branch}"));
                }
                let item = SearchItem::new(label, path.clone())
                    .alias(path.clone())
                    .description(path.clone());
                rows.push(SearchEntry::Item(item));
            }
        }
        return OverlayPalette::new(
            "Choose project",
            agents::PROJECT_KEY,
            Msg::ContextMenu(ContextMenuMsg::ProjectChosen(None)),
            72,
        )
        .entries(rows)
        .item_key(|item| item.value.clone().into())
        .placeholder("Search projects or enter an absolute folder path…")
        .initial_query(query.clone())
        .empty_text("Enter a full folder path on this host")
        .on_query_change(
            ctx.link()
                .callback(|query| Msg::ContextMenu(ContextMenuMsg::ProjectQuery(query))),
        )
        .on_activate(ctx.link().callback(|event: SearchEvent<String>| {
            Msg::ContextMenu(ContextMenuMsg::ProjectChosen(Some(event.item.value)))
        }))
        .render(ctx);
    }

    let agents = picker.agents.as_deref().unwrap_or_default();
    let rows: Vec<_> = agents
        .iter()
        .enumerate()
        .map(|(index, agent)| {
            let mut item = SearchItem::new(launcher_label(agent), index);
            if let Some(detail) = launcher_detail(agent) {
                item = item.description(picker_description(detail));
            }
            item
        })
        .collect();
    // The edit shortcut must never reach a hidden row, including when a filter has no matches.
    let visible = rank_search_palette_indices_with_mode(
        &rows,
        &picker.query,
        tui_lipan::SearchMatchMode::Hybrid,
        |_, _, score| score as f64,
    );
    let selected = picker
        .selected
        .filter(|i| visible.contains(i))
        .or_else(|| visible.first().copied());
    let mut actions = Vec::new();
    if picker.worktree.is_none() {
        actions.push(OverlayAction::new(
            "ctrl-p",
            "project",
            Msg::ContextMenu(ContextMenuMsg::LauncherProjects),
            true,
        ));
    }
    let can_add = agents::can_add(&ctx.state);
    let armed = picker.pending_delete.filter(|i| selected == Some(*i));
    if let Some(index) = selected
        && agents::editable(&ctx.state, &agents[index])
    {
        actions.push(OverlayAction::new(
            "ctrl-e",
            "edit",
            Msg::ContextMenu(ContextMenuMsg::LauncherEdit(index)),
            true,
        ));
        actions.push(OverlayAction::new(
            "ctrl-d",
            "duplicate",
            Msg::ContextMenu(ContextMenuMsg::LauncherDuplicate(index)),
            can_add,
        ));
        if agents[index].command.is_some() {
            actions.push(OverlayAction::destructive(
                ctx,
                "delete",
                Msg::ContextMenu(ContextMenuMsg::LauncherDelete(index)),
                true,
                armed.is_some(),
            ));
        }
    }
    actions.push(OverlayAction::new(
        "ctrl-n",
        "new",
        Msg::ContextMenu(ContextMenuMsg::LauncherNew),
        can_add,
    ));
    let empty = if picker.agents.is_none() {
        "Looking for launchers…"
    } else if rows.is_empty() {
        "No launchers available on this host"
    } else {
        "No matches"
    };
    let title = match picker.worktree.as_deref() {
        Some(tree) => format!(
            "Launch pane · {}",
            crate::view::vocabulary::checkout_branch(tree)
        ),
        None => match picker.cwd.as_deref() {
            Some(path) => {
                let room = usize::from(ctx.viewport().w.min(72)).saturating_sub(23);
                format!(
                    "Launch pane · {}",
                    crate::view::sidebar::truncate_start(path, room)
                )
            }
            None => "Launch pane · Home".to_string(),
        },
    };
    OverlayPalette::new(
        title,
        agents::PICKER_KEY,
        Msg::ContextMenu(ContextMenuMsg::LauncherBack),
        72,
    )
    .entries(rows.into_iter().map(SearchEntry::Item).collect())
    // A custom command can have the same display name as an installed agent.
    .item_key(|item| item.value.to_string().into())
    .placeholder("Search launchers…")
    .initial_query(picker.query.clone())
    .selected(selected)
    .armed_row(armed)
    .empty_text(empty)
    .preserve_groups(false)
    .actions(actions)
    .on_query_change(
        ctx.link()
            .callback(|query| Msg::ContextMenu(ContextMenuMsg::LauncherQuery(query))),
    )
    .on_select(ctx.link().callback(|event: SearchEvent<usize>| {
        Msg::ContextMenu(ContextMenuMsg::LauncherSelect(event.item.value))
    }))
    .on_activate(ctx.link().callback(|event: SearchEvent<usize>| {
        Msg::ContextMenu(ContextMenuMsg::LauncherChoose(event.item.value))
    }))
    .render(ctx)
}

/// Flatten command groups with one non-selectable blank row between adjacent sections. SearchPalette
/// hides these structural entries while fuzzy results are score-ordered.
pub(super) fn command_entries_with_groups<T>(
    groups: impl IntoIterator<Item = (impl Into<Arc<str>>, Vec<SearchEntry<T>>)>,
) -> Vec<SearchEntry<T>> {
    let mut entries = Vec::new();
    for (index, (category, items)) in groups.into_iter().enumerate() {
        if index > 0 {
            entries.push(SearchEntry::spacer());
        }
        entries.push(SearchEntry::header(category));
        entries.extend(items);
    }
    entries
}

pub(super) fn command_palette_aliases(id: &str) -> Vec<Arc<str>> {
    match id {
        "open-agent-pane" => alias_list(&[
            "open agent pane",
            "launch agent",
            "new agent",
            "configure launchers",
            "new launcher",
        ]),
        "pair-phone" => alias_list(&["mobile", "android", "qr code", "connect phone", "rozi pair"]),
        "extensions" => alias_list(&["plugins", "addons", "extension manager"]),
        "settings" => alias_list(&[
            "settings",
            "preferences",
            "configuration",
            "alerts",
            "theme",
            "themes",
            "appearance",
            "style",
            "chrome",
            "padding",
            "terminal padding",
            "border",
            "borders",
            "border merge",
            "floating border",
            "scratchpad border",
            "fullscreen border",
            "picker border",
            "picker tab",
            "picker selection",
            "picker selection style",
            "titlebar",
            "titlebars",
            "titlebar style",
            "workbar",
            "top bar",
            "workbar gap",
            "workbar position",
            "workbar style",
            "badge",
            "badges",
            "workbar badge",
            "powerline",
            "tab",
            "tabs",
            "workbar tab",
            "animations",
            "motion",
            "transitions",
            "nerd icons",
            "nerd font",
            "patched font",
            "focused border",
            "focused background",
            "focused titlebar",
            "titlebar focus",
            "which key",
            "which-key",
            "prefix hints",
            "key hints",
            "chord panel",
            "which key delay",
            "background follows terminal",
            "terminal background",
            "background follows canvas",
            "sidebar",
            "sidebar position",
            "sidebar gap",
            "sidebar chrome",
            "sidebar background",
            "sidebar tab",
            "workbar background",
            "notifications",
            "sound",
            "sounds",
            "audio",
            "desktop",
            "blocked",
            "urgent",
            "bell",
            "marker",
            "markers",
            "workspace marker",
            "alert marker",
            "session startup",
            "startup",
            "autosave",
            "resurrect",
            "focus on hover",
            "predictive echo",
            "local echo",
            "mosh",
        ]),
        "toggle-do-not-disturb" => alias_list(&["dnd", "mute", "quiet"]),
        "update-rozi" => alias_list(&["upgrade", "new version", "release"]),
        "upgrade-session" => alias_list(&["upgrade", "restart from snapshot", "update session"]),
        "release-notes" => alias_list(&["release notes", "changelog", "changes", "news"]),
        "new-temporary-session" => alias_list(&["ephemeral"]),
        "quit" => alias_list(&["detach", "exit", "leave"]),
        "worktrees" => alias_list(&["git", "branch", "checkout"]),
        "previous-session" => alias_list(&["last session", "switch session", "go back"]),
        "jump-back" => alias_list(&["previous pane", "go back", "history"]),
        "jump-forward" => alias_list(&["next pane", "go forward", "history"]),
        "tutorial" => alias_list(&[
            "tour",
            "power tour",
            "power features",
            "learn",
            "onboarding",
        ]),
        "screenshot-pane" | "screenshot-ui" => alias_list(&["capture", "png", "image", "snapshot"]),
        "spawn" => alias_list(&["new pane", "split pane", "spawn pane"]),
        "close" => alias_list(&["kill pane", "close focused"]),
        "spawn-float" => alias_list(&["floating pane", "float spawn", "spawn floating"]),
        "collaborators" => alias_list(&[
            "clients",
            "roster",
            "sharing",
            "collaboration",
            "kick",
            "remove client",
            "manage collaborators",
        ]),
        "open-sharing" => alias_list(&[
            "share",
            "sharing",
            "grant",
            "unshare",
            "permissions",
            "collaboration",
        ]),
        "request-control" => alias_list(&["take control", "layout control", "collaboration"]),
        "toggle-input-lock" => alias_list(&["input lock", "follower input", "collaboration"]),
        "toggle-control-takeover" => alias_list(&["takeover", "control safety", "collaboration"]),
        // The live label leads with Enable/Disable; keep the stable noun searchable as an exact hit.
        "toggle-sidebar" => alias_list(&["sidebar"]),
        "choose-layout" => alias_list(&["choose layout", "switch layout", "layout picker"]),
        // A user command's label is whatever its author called it, so the group name is the only
        // term shared by all of them - the same way "collaboration" reaches that cluster above.
        id if id.starts_with("user.") => alias_list(&["custom"]),
        id if id.starts_with("command.") => {
            let extension = id
                .strip_prefix("command.")
                .and_then(|id| id.split_once('.'))
                .map(|(extension, _)| extension);
            let mut aliases = alias_list(&["custom"]);
            if let Some(extension) = extension {
                aliases.push(Arc::from(extension));
            }
            aliases
        }
        _ => Vec::new(),
    }
}

pub(super) fn alias_list(values: &[&str]) -> Vec<Arc<str>> {
    values.iter().copied().map(Arc::from).collect()
}
