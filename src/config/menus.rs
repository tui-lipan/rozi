//! Rows added to the right-click menus, by `config.toml` and by extension manifests.

use serde::Deserialize;

use super::links::{OpenActionFileConfig, parse_menu_action};
use super::{LinkAction, MenuContent, MenuContribution, MenuEntry, MenuTarget};

/// Entries one menu may hold, declared or published.
pub(crate) const MAX_ENTRIES: usize = 64;
const MAX_LABEL_CHARS: usize = 60;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct ContextMenuFileConfig {
    label: String,
    on: Option<Vec<String>>,
    entries: Option<Vec<MenuEntryFileConfig>>,
    #[serde(flatten)]
    action: OpenActionFileConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MenuEntryFileConfig {
    label: String,
    #[serde(flatten)]
    action: OpenActionFileConfig,
}

/// A menu label as it is drawn: one clean line, or `None` when nothing is left of it.
pub(crate) fn clean_label(label: &str) -> Option<String> {
    let label: String = tui_lipan::utils::sanitize_display_text(label)
        .trim()
        .chars()
        .take(MAX_LABEL_CHARS)
        .collect();
    (!label.is_empty()).then_some(label)
}

/// Which menus a contribution is on; only panes' when it does not say.
pub(super) fn parse_targets(on: Option<Vec<String>>) -> Result<Vec<MenuTarget>, String> {
    let Some(on) = on else {
        return Ok(vec![MenuTarget::Pane]);
    };
    let mut targets = Vec::new();
    for value in &on {
        let target = MenuTarget::parse(value).ok_or_else(|| {
            format!("has unknown `on` value `{value}` (expected pane, empty-workspace, file, directory or git-file)")
        })?;
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    if targets.is_empty() {
        return Err("needs at least one `on` value".into());
    }
    Ok(targets)
}

pub(super) fn build(
    raw: Vec<ContextMenuFileConfig>,
    warnings: &mut Vec<String>,
) -> Vec<MenuContribution> {
    raw.into_iter()
        .enumerate()
        .filter_map(|(index, menu)| {
            let context = format!("context_menus[{index}]");
            let Some(label) = clean_label(&menu.label) else {
                warnings.push(format!("{context} needs a nonempty `label`; skipped"));
                return None;
            };
            let on = match parse_targets(menu.on) {
                Ok(on) => on,
                Err(error) => {
                    warnings.push(format!("{context} {error}; skipped"));
                    return None;
                }
            };
            let content = match menu.entries {
                None => MenuContent::Action(parse_menu_action(menu.action, &context, warnings)?),
                Some(_) if !menu.action.is_empty() => {
                    warnings.push(format!(
                        "{context} has both `entries` and its own action; skipped"
                    ));
                    return None;
                }
                Some(entries) => {
                    let entries: Vec<_> = entries
                        .into_iter()
                        .take(MAX_ENTRIES)
                        .enumerate()
                        .filter_map(|(index, entry)| {
                            let context = format!("{context}.entries[{index}]");
                            let Some(label) = clean_label(&entry.label) else {
                                warnings
                                    .push(format!("{context} needs a nonempty `label`; skipped"));
                                return None;
                            };
                            let action = parse_menu_action(entry.action, &context, warnings)?;
                            Some(MenuEntry { label, action })
                        })
                        .collect();
                    if entries.is_empty() {
                        warnings.push(format!("{context} has no usable entries; skipped"));
                        return None;
                    }
                    MenuContent::Entries(entries)
                }
            };
            Some(MenuContribution {
                id: format!("config:{index}"),
                label,
                on,
                content,
                hidden: false,
            })
        })
        .collect()
}

/// Mark the extension menus the user hid with `[mouse] hidden_menus`.
pub(super) fn apply_hidden(menus: &mut [MenuContribution], hidden: &[String]) {
    for menu in menus {
        menu.hidden = hidden.contains(&menu.id);
    }
}

impl MenuContribution {
    /// This menu with only the rows whose command `keep` accepts, or `None` when none are left.
    pub(super) fn retain_commands(mut self, keep: impl Fn(&str) -> bool) -> Option<Self> {
        match &mut self.content {
            MenuContent::Action(LinkAction::Command(id)) | MenuContent::Stream { command: id } => {
                keep(id).then_some(())?;
            }
            MenuContent::Action(LinkAction::Inline(_)) => {}
            MenuContent::Entries(entries) => {
                entries.retain(|entry| match &entry.action {
                    LinkAction::Command(id) => keep(id),
                    LinkAction::Inline(_) => true,
                });
                (!entries.is_empty()).then_some(())?;
            }
        }
        Some(self)
    }
}
