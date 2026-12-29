use tui_lipan::prelude::*;

use super::row::{self, Row, RowTarget, Shape, SidebarRow};
use crate::config::{SidebarLauncherEntry, SidebarTabId, UserCommandAction};
use crate::state::State;

/// The session host supplies these entries, unlike a custom sidebar tab's client-side commands.
pub(super) fn pane_launchers(state: &State) -> Vec<SidebarRow> {
    use crate::view::context_menu::{launcher_detail, launcher_label};

    if !crate::commands::command_available(crate::input::Action::OpenAgentPane, state) {
        return Vec::new();
    }
    let accent = super::super::fg_only(&state.theme.accent);
    let muted = super::super::fg_only(&state.theme.muted);
    let mut rows = Vec::new();
    for (index, entry) in state.current().launchable_agents.iter().enumerate() {
        let mut row = Row::new(launcher_label(entry))
            .title_style(super::super::fg_only(&state.theme.primary))
            .glyph(Text::new("▸").style(accent).height(Length::Px(1)));
        if let Some(detail) = launcher_detail(entry) {
            row = row.badge_text(detail, muted);
        }
        rows.push(
            SidebarRow::item(row, RowTarget::PaneLauncher(index))
                .shape(Shape::Flush)
                .keyed(format!("pane-launcher:{}", entry.id)),
        );
    }
    rows.push(
        SidebarRow::action(state, "Launch pane…", RowTarget::LauncherPicker)
            .keyed("launcher-picker")
            .apart(),
    );
    rows
}

/// The glyph and human name for what activating an entry does. The glyph sits in the same column as
/// the agent tab's status glyph so launcher rows line up with the built-in lists.
fn action_glyph(action: &UserCommandAction) -> (&'static str, &'static str) {
    match action {
        UserCommandAction::Run { .. } => ("▸", "run"),
        UserCommandAction::Send(_) => ("⏎", "send"),
        UserCommandAction::Popup { .. } => ("▫", "popup"),
        // Unreachable today: a launcher entry never parses into `Exec` (see
        // `SidebarLauncherEntrySpec::action`). Kept concrete so adding it there is a visible
        // decision rather than a glyph that silently reads "run".
        UserCommandAction::Exec { .. } | UserCommandAction::ExecDirect { .. } => ("▹", "exec"),
    }
}

/// Entries arrive already clustered by group (see `config::sidebar::cluster_by_group`), so a
/// section starts wherever the group changes: a heading, with its entries beneath it. Entries
/// outside any group are top-level rows.
pub(super) fn launcher_rows(
    state: &State,
    tab_id: &SidebarTabId,
    entries: &[SidebarLauncherEntry],
) -> Vec<SidebarRow> {
    let config_epoch = state.sidebar.config_epoch;
    let mut rows = Vec::new();
    let mut current: Option<&String> = None;
    for (entry_index, entry) in entries.iter().enumerate() {
        if let Some(group) = entry.group.as_ref().filter(|group| Some(*group) != current) {
            rows.push(
                SidebarRow::header(row::header(state, group.clone(), false))
                    .shape(Shape::Heading)
                    .apart()
                    .keyed(format!("group:{group}")),
            );
            current = Some(group);
        }
        let (glyph, kind) = action_glyph(&entry.action);
        let target = entry.action.target();
        let row = Row::new(entry.label.clone())
            .title_style(super::super::fg_only(&state.theme.primary))
            .glyph(
                Text::new(glyph)
                    .style(super::super::fg_only(&state.theme.accent))
                    .height(Length::Px(1)),
            )
            // The second line says what the entry actually does — the launcher equivalent of the
            // agent tab's status line, and the only place a user can check a binding without
            // reopening their config.
            .detail(kind, super::super::fg_only(&state.theme.muted))
            .detail(
                row::truncate(target.as_ref(), 24),
                super::super::fg_only(&state.theme.muted).dim(),
            );
        let placed = SidebarRow::item(
            row,
            RowTarget::Launcher {
                config_epoch,
                tab_id: tab_id.clone(),
                entry_index,
            },
        )
        .keyed(format!("entry:{entry_index}"));
        rows.push(match entry.group {
            Some(_) => placed.at(1),
            None => placed.shape(Shape::Flush),
        });
    }
    rows
}

pub(super) fn command_rows(
    state: &State,
    tab_id: &SidebarTabId,
    clickable: bool,
) -> Vec<SidebarRow> {
    let Some(output) = state.fresh_command_output(tab_id) else {
        return Vec::new();
    };
    let config_epoch = state.sidebar.config_epoch;
    let output_epoch = output.epoch;
    let mut rows = Vec::new();
    // Lines after a `group_prefix` heading sit beneath it; lines before any heading are top-level.
    let mut grouped = false;
    for (line, row) in output.rows.iter().enumerate() {
        // A `group_prefix` line labels the rows beneath it, so it renders as the same section
        // header the launcher and the built-in tabs use rather than as a row of output.
        if row.header {
            rows.push(
                SidebarRow::header(row::header(state, row.display.clone(), false))
                    .shape(Shape::Heading)
                    .apart()
                    .keyed(format!("heading:{line}")),
            );
            grouped = true;
            continue;
        }
        let style = if row.error {
            Style::new().fg(state.theme.status.error)
        } else {
            super::super::fg_only(&state.theme.primary)
        };
        let glyph_style = if row.error {
            Style::new().fg(state.theme.status.error)
        } else {
            super::super::fg_only(&state.theme.muted)
        };
        let mut built = Row::new(row.display.clone()).title_style(style);
        if row.error || clickable {
            let glyph = if row.error { "!" } else { "·" };
            built = built.glyph(Text::new(glyph).style(glyph_style).height(Length::Px(1)));
        }
        // An error row carries no command to re-run, and a tab without `on_click` has nothing to
        // do with any row; both stay in the list as context but refuse selection and activation.
        let target = if clickable && !row.error {
            RowTarget::CommandRow {
                config_epoch,
                tab_id: tab_id.clone(),
                output_epoch,
                line: row.raw.clone(),
            }
        } else {
            RowTarget::Inert
        };
        let placed = SidebarRow::item(built, target).keyed(format!("line:{line}"));
        rows.push(if grouped {
            placed.at(1).shape(Shape::Leaf)
        } else {
            placed.shape(Shape::Flush)
        });
    }
    rows
}
