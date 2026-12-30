use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use tui_lipan::prelude::*;
use tui_lipan::{ItemDescription, SearchMatchMode};

use crate::AppRoot;
use crate::config::{
    ExtensionInfo, ExtensionSettings, ExtensionStatus, ReportKind, ReportRow, ReportSection,
    ReportTone,
};
use crate::state::{
    CatalogExtensionDetailState, ExtensionDetailState, ExtensionPickerRow, ExtensionUpdateCheck,
    ExtensionUpdateRun, ExtensionsState, ExtensionsTab,
};

pub(crate) const TRUSTED_MAINTAINER: &str = "Maintained by the rozi author";
pub(crate) const EXTENSION_UPDATING_LABEL: &str = "updating…";
/// Concurrent `git ls-remote` probes. Enough that one slow host does not stall the rest, few enough
/// not to open a burst of connections to a single forge.
const UPDATE_CHECK_WORKERS: usize = 4;
const SHORT_REVISION_LEN: usize = 7;

static NEXT_UPDATE_CHECK_EPOCH: AtomicU64 = AtomicU64::new(1);
static NEXT_EXTENSION_UPDATE_RUN: AtomicU64 = AtomicU64::new(1);
static NEXT_CATALOG_EPOCH: AtomicU64 = AtomicU64::new(1);

struct ManagerScan {
    entries: Vec<ExtensionInfo>,
    merged: BTreeMap<String, ExtensionSettings>,
    trusted_paths: BTreeSet<String>,
    manifest_entries: BTreeSet<String>,
    removable_entries: BTreeSet<String>,
    installation_kinds: BTreeMap<String, crate::extension_installation::InstallKind>,
}

pub(crate) fn open(ctx: &mut Context<AppRoot>) -> Update {
    let scan = scan(ctx);
    let catalog_epoch = next_catalog_epoch();
    let updating = ctx
        .state
        .extension_update
        .as_ref()
        .map(|run| run.pending.clone())
        .unwrap_or_default();
    ctx.state.show_palette = false;
    ctx.state.keybindings = None;
    ctx.state.show_settings = false;
    ctx.state.settings_selected = None;
    crate::update::discard_settings_choice(ctx);
    ctx.state.settings_number_editor = None;
    ctx.state.extensions = Some(ExtensionsState {
        tab: ExtensionsTab::All,
        entries: scan.entries,
        merged: scan.merged,
        selected: 0,
        catalog_selected: None,
        all_prefers_catalog: true,
        query: TextInput::new(""),
        pending_remove: None,
        detail: None,
        install_prompt: None,
        catalog_entries: Vec::new(),
        catalog_error: None,
        catalog_epoch,
        catalog_loading: false,
        catalog_detail: None,
        report_requested: None,
        installation_kinds: scan.installation_kinds,
        update_checks: BTreeMap::new(),
        update_check_epoch: 0,
        updating,
        trusted_paths: scan.trusted_paths,
        manifest_entries: scan.manifest_entries,
        removable_entries: scan.removable_entries,
    });
    ctx.state.commands_dirty = true;
    crate::ops::focus::request_extensions_focus(ctx);
    start_update_check(ctx);
    load_catalog(ctx);
    normalize_selection(ctx);
    Update::full()
}

/// Open the picker on one extension's report. The index may still be on its way, so the report
/// follows when it lists the extension, unless the user has moved on by then.
pub(crate) fn open_report(ctx: &mut Context<AppRoot>, id: &'static str) -> Update {
    let update = open(ctx);
    if let Some(state) = ctx.state.extensions.as_mut() {
        state.report_requested = Some(id);
    }
    open_requested_report(ctx);
    update
}

fn open_requested_report(ctx: &mut Context<AppRoot>) {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return;
    };
    let Some(index) = state.report_requested.and_then(|id| {
        state
            .catalog_entries
            .iter()
            .position(|entry| entry.id == id && entry.is_trusted())
    }) else {
        return;
    };
    state.report_requested = None;
    state.catalog_selected = Some(index);
    state.catalog_detail = Some(CatalogExtensionDetailState {
        entry: state.catalog_entries[index].clone(),
        error: None,
    });
    crate::ops::focus::request_extension_detail_focus(ctx);
}

pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.extensions = None;
    ctx.state.commands_dirty = true;
    crate::ops::overlay_return::finish(ctx)
}

pub(crate) fn tab_selected(ctx: &mut Context<AppRoot>, index: usize) -> Update {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    let tab = ExtensionsTab::from_index(index);
    if state.tab == tab {
        return Update::none();
    }
    state.tab = tab;
    state.pending_remove = None;
    state.report_requested = None;
    normalize_selection(ctx);
    Update::full()
}

pub(crate) fn query_changed(ctx: &mut Context<AppRoot>, event: InputEvent) -> Update {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    event.apply_to(&mut state.query);
    state.pending_remove = None;
    state.report_requested = None;
    normalize_selection(ctx);
    Update::full()
}

pub(crate) fn select(ctx: &mut Context<AppRoot>, row: ExtensionPickerRow) -> Update {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    let changed = match row {
        ExtensionPickerRow::Installed(index)
            if state.tab != ExtensionsTab::Available && index < state.entries.len() =>
        {
            let changed = state.selected != index
                || (state.tab == ExtensionsTab::All && state.all_prefers_catalog);
            if state.tab == ExtensionsTab::All {
                state.all_prefers_catalog = false;
            }
            state.selected = index;
            changed
        }
        ExtensionPickerRow::Catalog(index)
            if state.tab != ExtensionsTab::Installed && index < state.catalog_entries.len() =>
        {
            let changed = state.catalog_selected != Some(index)
                || (state.tab == ExtensionsTab::All && !state.all_prefers_catalog);
            if state.tab == ExtensionsTab::All {
                state.all_prefers_catalog = true;
            }
            state.catalog_selected = Some(index);
            changed
        }
        _ => return Update::none(),
    };
    if changed {
        state.pending_remove = None;
    }
    state.report_requested = None;
    Update::full()
}

pub(crate) fn toggle_selected(ctx: &mut Context<AppRoot>) -> Update {
    let Some(entry) = selected_entry(&ctx.state).cloned() else {
        return Update::none();
    };
    if !matches!(
        entry.status,
        ExtensionStatus::Loaded | ExtensionStatus::Disabled
    ) {
        return Update::none();
    }
    let Some(id) = entry.id.clone() else {
        return Update::none();
    };
    let mut user = match crate::config::read_user_extension_config() {
        Ok(user) => user,
        Err(error) => {
            notify_error(ctx, "Extension not changed", error);
            return Update::full();
        }
    };
    let disabled = entry.status == ExtensionStatus::Loaded;
    if disabled {
        if !user.disabled.iter().any(|candidate| candidate.trim() == id) {
            user.disabled.push(id.clone());
        }
    } else {
        user.disabled.retain(|candidate| candidate.trim() != id);
    }
    user.disabled.sort();
    user.disabled.dedup();
    if let Err(error) = crate::config::persist_extensions_disabled(&user.disabled) {
        notify_error(ctx, "Extension not changed", error);
        return Update::full();
    }

    // The row moves between the Active and Disabled groups and the enter hint flips, so the
    // toggle needs no toast. Only newly suppressed suggestions are worth interrupting for.
    let update = crate::ops::config::reload_extensions_quiet(ctx);
    if !disabled {
        warn_about_key_conflicts(ctx, &id);
    }
    update
}

/// Ctrl+R refreshes the sources shown in the active tab.
pub(crate) fn reload(ctx: &mut Context<AppRoot>) -> Update {
    let Some(tab) = ctx.state.extensions.as_ref().map(|state| state.tab) else {
        return Update::none();
    };
    if tab != ExtensionsTab::Installed {
        start_catalog_load(ctx);
    }
    if tab == ExtensionsTab::Available {
        return Update::full();
    }
    let update = crate::ops::config::reload_extensions_quiet(ctx);
    start_update_check(ctx);
    update
}

pub(crate) fn open_install(ctx: &mut Context<AppRoot>) -> Update {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    state.report_requested = None;
    state.install_prompt = Some(crate::state::ExtensionInstallPromptState {
        input: TextInput::new(""),
        error: None,
        error_scroll_offset: 0,
        error_scroll_max: None,
    });
    crate::ops::focus::request_extension_install_focus(ctx);
    Update::full()
}

pub(crate) fn install_source_changed(ctx: &mut Context<AppRoot>, event: InputEvent) -> Update {
    let Some(prompt) = ctx
        .state
        .extensions
        .as_mut()
        .and_then(|state| state.install_prompt.as_mut())
    else {
        return Update::none();
    };
    event.apply_to(&mut prompt.input);
    prompt.error = None;
    prompt.error_scroll_offset = 0;
    prompt.error_scroll_max = None;
    Update::full()
}

pub(crate) fn scroll_install_error_by(ctx: &mut Context<AppRoot>, delta: isize) -> Update {
    let Some(prompt) = ctx
        .state
        .extensions
        .as_mut()
        .and_then(|state| state.install_prompt.as_mut())
        .filter(|prompt| prompt.error.is_some())
    else {
        return Update::none();
    };
    let offset = if delta < 0 {
        prompt
            .error_scroll_offset
            .saturating_sub(delta.unsigned_abs())
    } else {
        prompt.error_scroll_offset.saturating_add(delta as usize)
    };
    let offset = prompt
        .error_scroll_max
        .map_or(offset, |max| offset.min(max));
    if offset == prompt.error_scroll_offset {
        return Update::none();
    }
    prompt.error_scroll_offset = offset;
    Update::full()
}

pub(crate) fn install_error_scrolled(
    ctx: &mut Context<AppRoot>,
    offset: usize,
    max_offset: usize,
) -> Update {
    let Some(prompt) = ctx
        .state
        .extensions
        .as_mut()
        .and_then(|state| state.install_prompt.as_mut())
        .filter(|prompt| prompt.error.is_some())
    else {
        return Update::none();
    };
    let offset = offset.min(max_offset);
    if prompt.error_scroll_offset == offset && prompt.error_scroll_max == Some(max_offset) {
        return Update::none();
    }
    prompt.error_scroll_offset = offset;
    prompt.error_scroll_max = Some(max_offset);
    Update::full()
}

pub(crate) fn close_install(ctx: &mut Context<AppRoot>) -> Update {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    state.install_prompt = None;
    crate::ops::focus::request_extensions_focus(ctx);
    Update::full()
}

pub(crate) fn submit_install(ctx: &mut Context<AppRoot>) -> Update {
    let busy = ctx.state.extension_install.is_some();
    let Some(prompt) = ctx
        .state
        .extensions
        .as_mut()
        .and_then(|state| state.install_prompt.as_mut())
    else {
        return Update::none();
    };
    let source = prompt.input.text().trim().to_string();
    let rejection = if busy {
        Some("Another extension is still installing")
    } else if source.is_empty() {
        Some("Enter a local path or Git URL")
    } else {
        None
    };
    prompt.error = rejection.map(str::to_string);
    prompt.error_scroll_offset = 0;
    prompt.error_scroll_max = None;
    if rejection.is_some() {
        return Update::full();
    }
    ctx.state.extension_install = Some(crate::state::ExtensionInstall {
        repository: None,
        label: source.clone(),
        detail: None,
    });
    Update::full_with_command(ctx.link().command(move |link| {
        std::thread::spawn(move || {
            let result = crate::extension_installation::install(
                crate::extension_installation::InstallRequest::Source(source),
            )
            .map(crate::msg::ExtensionInstallOutcome::from);
            link.send(crate::Msg::ExtensionsInstallFinished(result));
        });
    }))
}

/// Finishes an installation from the install prompt whatever became of the UI that started it.
pub(crate) fn install_finished(
    ctx: &mut Context<AppRoot>,
    result: std::result::Result<crate::msg::ExtensionInstallOutcome, String>,
) -> Update {
    if ctx
        .state
        .extension_install
        .take_if(|install| install.repository.is_none())
        .is_none()
    {
        return Update::none();
    }
    let waiting = ctx
        .state
        .extensions
        .as_ref()
        .is_some_and(|state| state.install_prompt.is_some());
    finish_install(ctx, Origin::Prompt, waiting, result, |ctx, error| {
        let Some(prompt) = ctx
            .state
            .extensions
            .as_mut()
            .and_then(|state| state.install_prompt.as_mut())
        else {
            return;
        };
        prompt.error = Some(error);
        prompt.error_scroll_offset = 0;
        prompt.error_scroll_max = None;
        crate::ops::focus::request_extension_install_focus(ctx);
    })
}

/// Where an installation was started, which decides what a finished one shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// A catalog report stays open while the picker behind it selects the new installation.
    Report,
    /// The install prompt: a typed source has no catalog row, so the new Installed row is shown.
    Prompt,
}

/// The presentation shared by both installation paths. The installation is already on disk, so a
/// success always reloads extensions, even when the manager closed meanwhile. A user still
/// `waiting` in the dialog that started it sees the result there, or the failure where they
/// started; anyone who moved on is told in a toast.
fn finish_install(
    ctx: &mut Context<AppRoot>,
    origin: Origin,
    waiting: bool,
    result: std::result::Result<crate::msg::ExtensionInstallOutcome, String>,
    show_error: impl FnOnce(&mut Context<AppRoot>, String),
) -> Update {
    match result {
        Ok(outcome) => {
            let id = outcome.id;
            if waiting
                && origin == Origin::Prompt
                && let Some(state) = ctx.state.extensions.as_mut()
            {
                state.install_prompt = None;
                crate::ops::focus::request_extensions_focus(ctx);
            }
            let update = crate::ops::config::reload_extensions_quiet(ctx);
            if ctx.state.extensions.is_some() {
                if waiting {
                    show_installed(ctx, &id);
                }
                warn_about_key_conflicts(ctx, &id);
            }
            if let Some(warning) = outcome.warning {
                notify_warning(ctx, "Extension installed", warning);
            } else if !waiting {
                // The new row alone may go unseen by someone who moved on.
                notify_info(ctx, &format!("Installed `{id}`"));
            }
            update
        }
        Err(error) if waiting => {
            show_error(ctx, error);
            Update::full()
        }
        Err(error) => {
            notify_error(ctx, "Extension not installed", error);
            Update::full()
        }
    }
}

/// The running installation whose progress modal shows: the one the open report or install prompt
/// started. Anyone else's installation only blocks starting a second.
pub(crate) fn visible_install(
    state: &crate::state::State,
) -> Option<&crate::state::ExtensionInstall> {
    let install = state.extension_install.as_ref()?;
    let extensions = state.extensions.as_ref()?;
    let origin_open = match install.repository.as_deref() {
        Some(repository) => extensions
            .catalog_detail
            .as_ref()
            .is_some_and(|detail| detail.entry.repository == repository),
        None => extensions.install_prompt.is_some(),
    };
    origin_open.then_some(install)
}

pub(crate) fn catalog_loaded(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    result: std::result::Result<Vec<crate::extension_catalog::CatalogEntry>, String>,
) -> Update {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    if state.catalog_epoch != epoch {
        return Update::none();
    }
    state.catalog_loading = false;
    match result {
        Ok(entries) => {
            // Rows are addressed by position, and a refresh may reorder or drop them, so the
            // selection follows its repository rather than its old index. An open report holds its
            // own snapshot and is unaffected.
            let selected = state
                .catalog_selected
                .and_then(|index| state.catalog_entries.get(index))
                .map(|entry| entry.repository.clone());
            state.catalog_entries = entries;
            state.catalog_error = None;
            state.catalog_selected = selected.and_then(|repository| {
                state
                    .catalog_entries
                    .iter()
                    .position(|entry| entry.repository == repository)
            });
        }
        Err(error) => {
            // Rows already listed, from the cache or an earlier fetch, stay usable offline.
            state.catalog_error = Some(error);
        }
    }
    normalize_selection(ctx);
    open_requested_report(ctx);
    Update::full()
}

pub(crate) fn submit_catalog_install(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.extension_install.is_some() {
        return Update::none();
    }
    let Some(detail) = ctx
        .state
        .extensions
        .as_mut()
        .and_then(|state| state.catalog_detail.as_mut())
    else {
        return Update::none();
    };
    if detail.entry.incompatibility().is_some() {
        return Update::none();
    }
    let entry = detail.entry.clone();
    if ctx
        .state
        .extensions
        .as_ref()
        .is_some_and(|state| catalog_entry_installed(state, &entry))
    {
        return Update::none();
    }
    let Some(detail) = ctx
        .state
        .extensions
        .as_mut()
        .and_then(|state| state.catalog_detail.as_mut())
    else {
        return Update::none();
    };
    detail.error = None;
    let entry = detail.entry.clone();
    let repository = entry.repository.clone();
    ctx.state.extension_install = Some(crate::state::ExtensionInstall {
        repository: Some(repository.clone()),
        label: entry.title.clone(),
        detail: Some(entry.commit[..12].to_string()),
    });
    Update::full_with_command(ctx.link().command(move |link| {
        std::thread::spawn(move || {
            let result = crate::extension_installation::install(
                crate::extension_installation::InstallRequest::Catalog {
                    source: entry.source,
                    commit: entry.commit,
                },
            )
            .map(crate::msg::ExtensionInstallOutcome::from);
            link.send(crate::Msg::ExtensionsCatalogInstallFinished { repository, result });
        });
    }))
}

/// Finishes a discovery installation whatever became of the UI that started it.
///
/// The installation is already on disk when this runs, so a success always reloads extensions,
/// even when the user closed the report or the whole manager meanwhile. Only the presentation
/// depends on what is still open.
pub(crate) fn catalog_install_finished(
    ctx: &mut Context<AppRoot>,
    repository: String,
    result: std::result::Result<crate::msg::ExtensionInstallOutcome, String>,
) -> Update {
    if ctx
        .state
        .extension_install
        .take_if(|install| install.repository.as_deref() == Some(repository.as_str()))
        .is_none()
    {
        return Update::none();
    }
    let waiting = ctx.state.extensions.as_ref().is_some_and(|state| {
        state
            .catalog_detail
            .as_ref()
            .is_some_and(|detail| detail.entry.repository == repository)
    });
    finish_install(ctx, Origin::Report, waiting, result, |ctx, error| {
        if let Some(detail) = ctx
            .state
            .extensions
            .as_mut()
            .and_then(|state| state.catalog_detail.as_mut())
        {
            detail.error = Some(error);
        }
    })
}

/// Updates the selected row when a check found an update for it. Otherwise checks every Git
/// installation again, because whether anything has an update is a question about all of them.
pub(crate) fn update_selected(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.extension_update.is_some() {
        return Update::none();
    }
    let id = selected_entry(&ctx.state).and_then(|entry| entry.id.clone());
    let Some(state) = ctx.state.extensions.as_ref() else {
        return Update::none();
    };
    match id {
        Some(id)
            if matches!(
                state.update_checks.get(&id),
                Some(ExtensionUpdateCheck::Available { .. })
            ) =>
        {
            start_updates(ctx, vec![id])
        }
        _ => check_all_installations(ctx),
    }
}

/// Updates every installation a check found an update for, one after another.
pub(crate) fn update_all(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.extension_update.is_some() {
        return Update::none();
    }
    let Some(state) = ctx.state.extensions.as_ref() else {
        return Update::none();
    };
    let ids = updatable_ids(state);
    if ids.is_empty() {
        return Update::none();
    }
    start_updates(ctx, ids)
}

/// Git installations whose check found an update, in id order.
pub(crate) fn updatable_ids(state: &ExtensionsState) -> Vec<String> {
    state
        .update_checks
        .iter()
        .filter(|(_, check)| matches!(check, ExtensionUpdateCheck::Available { .. }))
        .map(|(id, _)| id.clone())
        .collect()
}

/// Runs the updates on one thread, in order, so two never stage at once. Each result arrives as
/// soon as it is known, and the whole run reloads once at the end, even if the picker has closed.
///
/// Refuses while a run is already active. Closing the picker does not clear that run, so reopening
/// it cannot start a second worker beside the first.
fn start_updates(ctx: &mut Context<AppRoot>, ids: Vec<String>) -> Update {
    if ctx.state.extension_update.is_some() || ids.is_empty() {
        return Update::none();
    }
    let run = NEXT_EXTENSION_UPDATE_RUN.fetch_add(1, Ordering::Relaxed);
    let pending: BTreeSet<String> = ids.iter().cloned().collect();
    ctx.state.extension_update = Some(ExtensionUpdateRun {
        id: run,
        pending: pending.clone(),
    });
    if let Some(state) = ctx.state.extensions.as_mut() {
        state.updating = pending;
    }
    Update::full_with_command(ctx.link().command(move |link| {
        std::thread::spawn(move || {
            let mut results = Vec::with_capacity(ids.len());
            for id in ids {
                let result = crate::extension_installation::update(&id)
                    .map(crate::msg::ExtensionUpdateOutcome::from);
                link.send(crate::Msg::ExtensionsUpdateFinished {
                    run,
                    id: id.clone(),
                    result: result.clone(),
                });
                results.push((id, result));
            }
            link.send(crate::Msg::ExtensionsUpdatesFinished { run, results });
        });
    }))
}

/// Settles one row of the active update run. Toasts and the reload wait for the whole run.
/// A result from any other run is ignored, including one whose id the active run also has.
pub(crate) fn update_finished(
    ctx: &mut Context<AppRoot>,
    run: u64,
    id: String,
    result: std::result::Result<crate::msg::ExtensionUpdateOutcome, String>,
) -> Update {
    let accepted = ctx
        .state
        .extension_update
        .as_mut()
        .is_some_and(|current| current.id == run && current.pending.remove(&id));
    if !accepted {
        return Update::none();
    }
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    state.updating.remove(&id);
    match result {
        // The reload at the end of the run checks it again, against the new files.
        Ok(outcome) if outcome.changed => {
            state.update_checks.remove(&id);
        }
        Ok(_) => {
            state
                .update_checks
                .insert(id, ExtensionUpdateCheck::Current);
        }
        // A known answer stays, so the row can be updated again. `checking…` is a check this
        // run ignored, and leaving it would make `Ctrl+U` skip the row after the run.
        Err(_) => {
            if matches!(
                state.update_checks.get(&id),
                Some(ExtensionUpdateCheck::Checking)
            ) {
                state.update_checks.remove(&id);
            }
        }
    }
    refresh_detail_report(ctx);
    Update::full()
}

pub(crate) fn updates_finished(
    ctx: &mut Context<AppRoot>,
    run: u64,
    results: Vec<(
        String,
        std::result::Result<crate::msg::ExtensionUpdateOutcome, String>,
    )>,
) -> Update {
    if ctx
        .state
        .extension_update
        .as_ref()
        .is_none_or(|current| current.id != run)
    {
        return Update::none();
    }
    ctx.state.extension_update = None;
    if let Some(state) = ctx.state.extensions.as_mut() {
        state.updating.clear();
    }
    let changed: Vec<_> = results
        .iter()
        .filter(|(_, result)| result.as_ref().is_ok_and(|outcome| outcome.changed))
        .map(|(id, _)| id.as_str())
        .collect();
    report_update_results(ctx, &results, &changed);
    let Some(&first) = changed.first() else {
        // Nothing was replaced, so there is no reload to check the new files. Ask for any Git
        // installation that still has no answer, including one this run owned.
        check_unchecked_installations(ctx);
        refresh_detail_report(ctx);
        // A store change from another client may have waited behind this run.
        return Update::full().merge(crate::ops::config::extension_store_changed(ctx));
    };
    let first = first.to_string();
    let update = crate::ops::config::reload_extensions_quiet(ctx);
    if results.len() == 1 {
        select_by_id(ctx, &first);
    }
    update
}

/// Reports the whole run once, retaining warnings from committed updates.
fn report_update_results(
    ctx: &mut Context<AppRoot>,
    results: &[(
        String,
        std::result::Result<crate::msg::ExtensionUpdateOutcome, String>,
    )],
    changed: &[&str],
) {
    for (id, result) in results {
        report_update_result(ctx, id, result, results.len() > 1);
    }
    let failed = results.iter().any(|(_, result)| result.is_err());
    // The reload warning already names the updated extension. Keep batch totals.
    let warned = results
        .iter()
        .any(|(_, result)| matches!(result, Ok(outcome) if outcome.warning.is_some()));
    match (changed, results) {
        ([_], _) if warned => {}
        ([id], _) => notify_info(ctx, &format!("Updated `{id}`")),
        ([], [(id, _)]) if !failed => notify_info(ctx, &format!("`{id}` is up to date")),
        ([], _) if !failed => notify_info(ctx, "Extensions are up to date"),
        ([], _) => {}
        (changed, _) => notify_info(ctx, &format!("Updated {} extensions", changed.len())),
    }
}

fn report_update_result(
    ctx: &mut Context<AppRoot>,
    id: &str,
    result: &std::result::Result<crate::msg::ExtensionUpdateOutcome, String>,
    multiple: bool,
) {
    match result {
        Ok(outcome) => {
            if let Some(warning) = &outcome.warning {
                notify_warning(ctx, "Extension updated", warning);
            }
        }
        Err(error) => {
            let error = if multiple {
                format!("{id}: {error}")
            } else {
                error.clone()
            };
            notify_error(ctx, "Extension not updated", error);
        }
    }
}

pub(crate) fn update_checked(
    ctx: &mut Context<AppRoot>,
    epoch: u64,
    id: String,
    check: ExtensionUpdateCheck,
) -> Update {
    // A running update owns the row. Success reloads and checks the new files; failure checks
    // the row once the run has released it. An answer that arrives meanwhile is ignored. The
    // run outlives the picker, so this consults it rather than the rows the picker is showing.
    let owned_by_update = ctx
        .state
        .extension_update
        .as_ref()
        .is_some_and(|run| run.pending.contains(&id));
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    if state.update_check_epoch != epoch
        || owned_by_update
        || !state.update_checks.contains_key(&id)
    {
        return Update::none();
    }
    state.update_checks.insert(id, check);
    refresh_detail_report(ctx);
    Update::full()
}

pub(crate) fn open_manifest(ctx: &mut Context<AppRoot>) -> Update {
    let Some(entry) = selected_entry(&ctx.state).cloned() else {
        return Update::none();
    };
    let path = match installation_path(&entry) {
        Ok(path) => path.join("extension.toml"),
        Err(error) => {
            notify_error(ctx, "Manifest not opened", error);
            return Update::full();
        }
    };
    if !path.is_file() {
        return Update::none();
    }
    ctx.state.extensions = None;
    ctx.state.overlay_return = None;
    ctx.state.commands_dirty = true;
    crate::ops::config::open_file_in_editor(
        ctx,
        path.clone(),
        crate::state::PendingSessionAction::OpenFile(path),
    )
}

/// Opens the open report's web link: a discovery entry's source at the exact indexed commit, or an
/// installed extension's declared homepage.
pub(crate) fn open_link(ctx: &mut Context<AppRoot>) -> Update {
    let Some(url) = report_link(&ctx.state) else {
        return Update::none();
    };
    match tui_lipan::utils::open_url(&url) {
        Ok(()) => Update::none(),
        Err(error) => {
            notify_error(ctx, "Could not open link", error.to_string());
            Update::full()
        }
    }
}

/// The web link the open report offers, if any.
pub(crate) fn report_link(state: &crate::state::State) -> Option<String> {
    let extensions = state.extensions.as_ref()?;
    if let Some(detail) = extensions.catalog_detail.as_ref() {
        return Some(catalog_source_url(&detail.entry));
    }
    let detail = extensions.detail.as_ref()?;
    extensions
        .entries
        .iter()
        .find(|entry| entry.path == detail.path)?
        .homepage
        .clone()
}

/// The repository at the commit Rozi would install, not its moving default branch, so the source
/// a user inspects is the source they get. The index only admits canonical GitHub repositories
/// and full commit ids, so this is always a well-formed GitHub URL.
pub(crate) fn catalog_source_url(entry: &crate::extension_catalog::CatalogEntry) -> String {
    format!(
        "https://github.com/{}/tree/{}",
        entry.repository, entry.commit
    )
}

pub(crate) fn copy_report(ctx: &mut Context<AppRoot>) -> Update {
    let sections = if let Some(detail) = ctx
        .state
        .extensions
        .as_ref()
        .and_then(|state| state.detail.as_ref())
    {
        detail.sections.clone()
    } else {
        let Some(entry) = selected_entry(&ctx.state) else {
            return Update::none();
        };
        let merged = merged_for(&ctx.state, entry);
        let Some(state) = ctx.state.extensions.as_ref() else {
            return Update::none();
        };
        installed_report_sections(state, entry, &merged)
    };
    copy(
        ctx,
        &crate::config::report_text(&sections),
        "Copied extension report",
    )
}

pub(crate) fn remove_selected(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.extension_update.is_some() {
        return Update::none();
    }
    let Some(entry) = removal_target(&ctx.state).cloned() else {
        return Update::none();
    };
    let path = match installation_path(&entry) {
        Ok(path) => path,
        Err(error) => {
            notify_error(ctx, "Extension not removed", error);
            return Update::full();
        }
    };
    let row = identity(&entry);
    let armed = ctx
        .state
        .extensions
        .as_ref()
        .and_then(|state| state.pending_remove.as_deref())
        == Some(row.as_str());
    if !armed {
        if let Some(state) = ctx.state.extensions.as_mut() {
            state.pending_remove = Some(row);
        }
        return crate::ops::confirm::arm(ctx);
    }

    if let Some(state) = ctx.state.extensions.as_mut() {
        state.pending_remove = None;
    }
    let previous_position = ctx.state.extensions.as_ref().and_then(|state| {
        installed_groups(state)
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .position(|index| index == state.selected)
    });
    let stopped = match stop_before_removal(ctx, &entry) {
        Ok(update) => update,
        Err(error) => {
            notify_error(ctx, "Extension not removed", error);
            return Update::full();
        }
    };
    let announce_warning = match crate::extension_installation::remove_entry(
        &path,
        entry.id.as_deref().unwrap_or(&entry.path),
    ) {
        Ok(warning) => warning,
        Err(error) => {
            refresh(ctx, Some(row));
            notify_error(
                ctx,
                if stopped.is_some() {
                    "Extension disabled; removal failed"
                } else {
                    "Extension not removed"
                },
                error,
            );
            return stopped.unwrap_or_else(Update::full);
        }
    };
    if let Some(id) = entry.id.as_deref()
        && !duplicate_installation_remains(&ctx.state, &entry)
        && let Err(error) = crate::extension_installation::forget_installation_record(id)
    {
        notify_error(ctx, "Extension metadata not removed", error);
    }
    cleanup_disabled_after_removal(ctx, &entry);

    // The row leaves the list under the armed confirmation the user just pressed twice.
    let update = crate::ops::config::reload_extensions_quiet(ctx);
    if let Some(state) = ctx.state.extensions.as_mut()
        && let Some(position) = previous_position
    {
        let visible: Vec<_> = installed_groups(state)
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .collect();
        state.selected = visible
            .get(position.min(visible.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0);
    }
    // A report removing its own extension has nothing left to show, so it hands back the list.
    if let Some(state) = ctx.state.extensions.as_mut()
        && state.detail.take().is_some()
    {
        crate::ops::focus::request_extensions_focus(ctx);
    }
    if let Some(warning) = announce_warning {
        notify_warning(ctx, "Extension removed", warning);
    }
    update
}

/// Leaves a discovery entry's report for its installed row, where it is enabled, updated, or
/// removed. A duplicate id lands on its first installation; the others sit beside it.
pub(crate) fn manage_catalog_entry(ctx: &mut Context<AppRoot>) -> Update {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    let Some(id) = state
        .catalog_detail
        .as_ref()
        .filter(|detail| catalog_entry_installed(state, &detail.entry))
        .map(|detail| detail.entry.id.clone())
    else {
        return Update::none();
    };
    state.catalog_detail = None;
    state.pending_remove = None;
    show_installed(ctx, &id);
    crate::ops::focus::request_extensions_focus(ctx);
    Update::full()
}

pub(crate) fn open_detail(ctx: &mut Context<AppRoot>) -> Update {
    if let Some(entry) = selected_catalog_entry(&ctx.state).cloned() {
        let Some(state) = ctx.state.extensions.as_mut() else {
            return Update::none();
        };
        state.catalog_detail = Some(CatalogExtensionDetailState { entry, error: None });
        crate::ops::focus::request_extension_detail_focus(ctx);
        return Update::full();
    }
    let Some(entry) = selected_entry(&ctx.state).cloned() else {
        return Update::none();
    };
    let path = identity(&entry);
    let merged = merged_for(&ctx.state, &entry);
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    let sections = installed_report_sections(state, &entry, &merged);
    state.detail = Some(ExtensionDetailState { path, sections });
    crate::ops::focus::request_extension_detail_focus(ctx);
    Update::full()
}

pub(crate) fn close_detail(ctx: &mut Context<AppRoot>) -> Update {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return Update::none();
    };
    state.detail = None;
    state.catalog_detail = None;
    state.pending_remove = None;
    crate::ops::focus::request_extensions_focus(ctx);
    Update::full()
}

pub(crate) fn config_reloaded(ctx: &mut Context<AppRoot>) {
    if ctx.state.extensions.is_none() {
        return;
    }
    let selected = ctx
        .state
        .extensions
        .as_ref()
        .and_then(|state| state.entries.get(state.selected))
        .map(identity);
    refresh(ctx, selected);
    // Toggling, configuring, installing, or removing an extension reloads config, and none of
    // those moves another installation's remote, so only rows without an answer are checked.
    check_unchecked_installations(ctx);
}

fn refresh(ctx: &mut Context<AppRoot>, selected: Option<String>) {
    let previous_position = ctx.state.extensions.as_ref().and_then(|state| {
        installed_groups(state)
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .position(|index| index == state.selected)
    });
    let detail_path = ctx
        .state
        .extensions
        .as_ref()
        .and_then(|state| state.detail.as_ref())
        .map(|detail| detail.path.clone());
    let scan = scan(ctx);
    let Some(state) = ctx.state.extensions.as_mut() else {
        return;
    };
    state.entries = scan.entries;
    state.merged = scan.merged;
    state.trusted_paths = scan.trusted_paths;
    state.manifest_entries = scan.manifest_entries;
    state.removable_entries = scan.removable_entries;
    state.installation_kinds = scan.installation_kinds;
    state.update_checks.retain(|id, _| {
        state.installation_kinds.get(id) == Some(&crate::extension_installation::InstallKind::Git)
    });
    let visible: Vec<_> = installed_groups(state)
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .collect();
    state.selected = selected
        .as_deref()
        .and_then(|selected| {
            state
                .entries
                .iter()
                .position(|entry| identity(entry) == selected)
        })
        .filter(|index| visible.contains(index))
        .or_else(|| {
            previous_position.and_then(|position| {
                visible
                    .get(position.min(visible.len().saturating_sub(1)))
                    .copied()
            })
        })
        .or_else(|| visible.first().copied())
        .unwrap_or(0);
    state.pending_remove = None;
    state.detail = detail_path.and_then(|detail_path| {
        let entry = state
            .entries
            .iter()
            .find(|entry| identity(entry) == detail_path)?;
        let merged = state
            .merged
            .get(&detail_path)
            .cloned()
            .unwrap_or_else(|| entry.settings.clone());
        Some(ExtensionDetailState {
            path: detail_path,
            sections: installed_report_sections(state, entry, &merged),
        })
    });
    normalize_selection(ctx);
}

fn scan(ctx: &mut Context<AppRoot>) -> ManagerScan {
    let user: crate::config::UserExtensionConfig = match crate::config::read_user_extension_config()
    {
        Ok(user) => user,
        Err(error) => {
            notify_error(ctx, "Extension config unreadable", error);
            Default::default()
        }
    };
    let scan = crate::config::scan_extensions_with_user_config(&user);
    for error in &scan.root_errors {
        notify_error(ctx, "Extension scan failed", error.clone());
    }
    let mut entries = scan.entries();
    crate::config::apply_suggested_keybinding_resolutions(
        &mut entries,
        &ctx.state.config.suggested_keybinding_resolutions,
    );
    let mut merged = BTreeMap::new();
    let manifest_entries = entries
        .iter()
        .filter(|entry| {
            installation_path(entry).is_ok_and(|path| path.join("extension.toml").is_file())
        })
        .map(identity)
        .collect();
    let removable_entries = entries
        .iter()
        .filter(|entry| installation_path(entry).is_ok())
        .map(identity)
        .collect();
    let mut installation_kinds = BTreeMap::new();
    let mut trusted_paths = BTreeSet::new();
    let root = crate::config::extensions_dir_path();
    for entry in &entries {
        let Some(id) = entry.id.as_deref() else {
            continue;
        };
        let Some(source) = crate::extension_installation::installation_source(id) else {
            continue;
        };
        if let crate::extension_installation::InstallationSource::Git { remote, .. } = &source
            && trusted_remote(remote)
            && installation_path(entry).is_ok_and(|path| path == root.join(id))
            && std::fs::symlink_metadata(root.join(id)).is_ok_and(|metadata| metadata.is_dir())
        {
            trusted_paths.insert(identity(entry));
        }
        installation_kinds.insert(id.to_string(), source.kind());
    }
    for entry in &mut entries {
        let Some(id) = entry.id.clone() else {
            continue;
        };
        let mut warnings = Vec::new();
        let effective = crate::config::merge_extension_settings(
            &entry.setting_specs,
            &id,
            user.settings.get(&id),
            &mut warnings,
        );
        entry.errors.extend(
            warnings
                .into_iter()
                .map(|warning| format!("Config warning: {warning}")),
        );
        merged.insert(identity(entry), effective);
    }
    ManagerScan {
        entries,
        merged,
        trusted_paths,
        manifest_entries,
        removable_entries,
        installation_kinds,
    }
}

fn trusted_remote(remote: &str) -> bool {
    remote
        .strip_prefix("https://github.com/")
        .and_then(|repository| repository.strip_suffix(".git"))
        .is_some_and(crate::extension_catalog::is_trusted_repository)
}

fn next_update_check_epoch() -> u64 {
    NEXT_UPDATE_CHECK_EPOCH.fetch_add(1, Ordering::Relaxed)
}

fn next_catalog_epoch() -> u64 {
    NEXT_CATALOG_EPOCH.fetch_add(1, Ordering::Relaxed)
}

/// Lists the cached index at once, then fetches unless that copy is fresh.
fn load_catalog(ctx: &mut Context<AppRoot>) {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return;
    };
    let cached = crate::extension_catalog::cached();
    let refresh = !cached.as_ref().is_some_and(|cached| cached.fresh);
    if let Some(cached) = cached {
        state.catalog_entries = cached.entries;
    }
    if refresh {
        start_catalog_load(ctx);
    }
}

fn start_catalog_load(ctx: &mut Context<AppRoot>) {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return;
    };
    let epoch = next_catalog_epoch();
    state.catalog_epoch = epoch;
    state.catalog_error = None;
    let loading = request_catalog(ctx, epoch);
    if let Some(state) = ctx.state.extensions.as_mut() {
        state.catalog_loading = loading;
    }
}

/// Starts a background fetch, reporting whether one is now running.
fn request_catalog(ctx: &Context<AppRoot>, epoch: u64) -> bool {
    if crate::platform::paths::user_dirs_are_isolated() {
        return false;
    }
    let Some(link) = ctx.state.command_link.clone() else {
        return false;
    };
    std::thread::spawn(move || {
        let result = crate::extension_catalog::fetch();
        link.send(crate::Msg::ExtensionsCatalogLoaded { epoch, result });
    });
    true
}

fn git_installation_ids(
    kinds: &BTreeMap<String, crate::extension_installation::InstallKind>,
) -> Vec<String> {
    kinds
        .iter()
        .filter(|(_, kind)| **kind == crate::extension_installation::InstallKind::Git)
        .map(|(id, _)| id.clone())
        .collect()
}

/// Installation ids the active update run has not finished. A remote check has nothing useful
/// to add while that run owns the checkout.
fn ids_owned_by_update(ctx: &Context<AppRoot>) -> BTreeSet<String> {
    ctx.state
        .extension_update
        .as_ref()
        .map(|run| run.pending.clone())
        .unwrap_or_default()
}

/// Rechecks every Git installation an active update does not own, replacing whatever an earlier
/// check found for those rows. An owned row keeps an answer it already has. Marking it
/// `checking…` would outlive a failed update: the ignored answer never clears it, and `Ctrl+U`
/// skips a row already marked checking.
fn start_update_check(ctx: &mut Context<AppRoot>) {
    let owned = ids_owned_by_update(ctx);
    let (epoch, ids, kept) = {
        let Some(state) = ctx.state.extensions.as_mut() else {
            return;
        };
        let epoch = next_update_check_epoch();
        state.update_check_epoch = epoch;
        let ids: Vec<_> = git_installation_ids(&state.installation_kinds)
            .into_iter()
            .filter(|id| !owned.contains(id))
            .collect();
        let kept: BTreeMap<_, _> = state
            .update_checks
            .iter()
            .filter(|(id, check)| {
                owned.contains(id.as_str()) && !matches!(check, ExtensionUpdateCheck::Checking)
            })
            .map(|(id, check)| (id.clone(), check.clone()))
            .collect();
        (epoch, ids, kept)
    };
    // Mark the rows before the workers run. A fast failure can answer on the next schedule,
    // and that answer is dropped until the row is already `checking…`.
    let start = !ids.is_empty() && ctx.state.command_link.is_some();
    if let Some(state) = ctx.state.extensions.as_mut() {
        state.update_checks = if start {
            ids.iter()
                .cloned()
                .map(|id| (id, ExtensionUpdateCheck::Checking))
                .collect()
        } else {
            BTreeMap::new()
        };
        state.update_checks.extend(kept);
    }
    if start {
        spawn_update_checks(ctx, epoch, ids);
    }
}

/// Checks the Git installations with neither an answer nor a running check, such as one just
/// installed or one an update just replaced, and keeps every other row's result.
fn check_unchecked_installations(ctx: &mut Context<AppRoot>) {
    check_installations(ctx, |check| check.is_none());
}

/// Checks every Git installation again except those already being checked, keeping the running
/// checks' epoch so their answers still land.
fn check_all_installations(ctx: &mut Context<AppRoot>) -> Update {
    if check_installations(ctx, |check| check != Some(&ExtensionUpdateCheck::Checking)) {
        refresh_detail_report(ctx);
        return Update::full();
    }
    Update::none()
}

/// Checks the Git installations whose current check `wanted` accepts, except ones an active
/// update owns, reporting whether any check started.
fn check_installations(
    ctx: &mut Context<AppRoot>,
    wanted: impl Fn(Option<&ExtensionUpdateCheck>) -> bool,
) -> bool {
    let owned = ids_owned_by_update(ctx);
    let (epoch, ids) = {
        let Some(state) = ctx.state.extensions.as_ref() else {
            return false;
        };
        let ids: Vec<_> = git_installation_ids(&state.installation_kinds)
            .into_iter()
            .filter(|id| !owned.contains(id))
            .filter(|id| wanted(state.update_checks.get(id)))
            .collect();
        if ids.is_empty() || ctx.state.command_link.is_none() {
            return false;
        }
        (state.update_check_epoch, ids)
    };
    // Mark before spawning, so a fast answer cannot arrive before the row shows `checking…`.
    if let Some(state) = ctx.state.extensions.as_mut() {
        state.update_checks.extend(
            ids.iter()
                .cloned()
                .map(|id| (id, ExtensionUpdateCheck::Checking)),
        );
    }
    spawn_update_checks(ctx, epoch, ids);
    true
}

/// Checks `ids` on a few worker threads, each answer sent as soon as it is known, so one slow
/// remote holds back only its own row.
fn spawn_update_checks(ctx: &Context<AppRoot>, epoch: u64, ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    let Some(link) = ctx.state.command_link.clone() else {
        return;
    };
    let workers = ids.len().min(UPDATE_CHECK_WORKERS);
    let queue = std::sync::Arc::new(std::sync::Mutex::new(ids.into_iter()));
    for _ in 0..workers {
        let queue = queue.clone();
        let link = link.clone();
        std::thread::spawn(move || {
            // The guard is consumed by the closure, so the lock is released before each check.
            while let Some(id) = queue.lock().ok().and_then(|mut queue| queue.next()) {
                let check = update_check(crate::extension_installation::check_update(&id));
                link.send(crate::Msg::ExtensionUpdateChecked { epoch, id, check });
            }
        });
    }
}

fn update_check(
    result: std::result::Result<crate::extension_installation::UpdateCheck, String>,
) -> ExtensionUpdateCheck {
    match result {
        Ok(crate::extension_installation::UpdateCheck::Current) => ExtensionUpdateCheck::Current,
        Ok(crate::extension_installation::UpdateCheck::Available { revision, version }) => {
            ExtensionUpdateCheck::Available { revision, version }
        }
        Err(error) => ExtensionUpdateCheck::Failed(error),
    }
}

/// Rebuilds an open installed report, whose update row follows the background check.
fn refresh_detail_report(ctx: &mut Context<AppRoot>) {
    let Some(state) = ctx.state.extensions.as_ref() else {
        return;
    };
    let Some(path) = state.detail.as_ref().map(|detail| detail.path.clone()) else {
        return;
    };
    let Some(entry) = state.entries.iter().find(|entry| identity(entry) == path) else {
        return;
    };
    let merged = state
        .merged
        .get(&path)
        .cloned()
        .unwrap_or_else(|| entry.settings.clone());
    let sections = installed_report_sections(state, entry, &merged);
    if let Some(detail) = ctx
        .state
        .extensions
        .as_mut()
        .and_then(|state| state.detail.as_mut())
    {
        detail.sections = sections;
    }
}

/// The shared extension report, plus the manager's own knowledge of available updates.
fn installed_report_sections(
    state: &ExtensionsState,
    entry: &ExtensionInfo,
    merged: &ExtensionSettings,
) -> Vec<ReportSection> {
    let mut sections = crate::config::report_sections(entry, merged);
    if state.trusted_paths.contains(entry.path.as_str())
        && let Some(overview) = sections.first_mut()
    {
        overview.rows.push(ReportRow {
            label: "Trust".to_string(),
            value: TRUSTED_MAINTAINER.to_string(),
            tone: ReportTone::Success,
            kind: ReportKind::Info,
        });
    }
    let check = entry
        .id
        .as_deref()
        .and_then(|id| state.update_checks.get(id));
    let row = match check {
        None => None,
        Some(ExtensionUpdateCheck::Checking) => {
            Some(("Update", "checking…".to_string(), ReportTone::Muted))
        }
        Some(ExtensionUpdateCheck::Current) => {
            Some(("Update", "up to date".to_string(), ReportTone::Muted))
        }
        Some(ExtensionUpdateCheck::Available { revision, version }) => Some((
            "Update",
            match version {
                Some(version) => format!("{version} · {}", short_revision(revision)),
                None => short_revision(revision).to_string(),
            },
            ReportTone::Accent,
        )),
        Some(ExtensionUpdateCheck::Failed(error)) => {
            Some(("Update check", error.clone(), ReportTone::Warning))
        }
    };
    if let Some((label, value, tone)) = row
        && let Some(overview) = sections.first_mut()
    {
        let at = overview
            .rows
            .iter()
            .position(|row| row.label == "Version")
            .map_or(overview.rows.len().min(1), |index| index + 1);
        overview.rows.insert(
            at,
            ReportRow {
                label: label.to_string(),
                value,
                tone,
                kind: ReportKind::Info,
            },
        );
    }
    arrange_installed_report(entry, sections)
}

/// Reorders the shared report for someone using the extension rather than writing it: what it is
/// and whether it works first, what it adds next, and the machinery (identity, paths, environment,
/// launch lines) last, where it is still one scroll away but no longer buries the settings.
fn arrange_installed_report(
    entry: &ExtensionInfo,
    sections: Vec<ReportSection>,
) -> Vec<ReportSection> {
    // What a reader wants in the first lines; the rest of the overview is machinery.
    const HEADLINE: [&str; 6] = [
        "Status",
        "Version",
        "Update",
        "Update check",
        "Trust",
        "Homepage",
    ];
    const IDENTITY: [&str; 4] = ["ID", "API", "Directory", "Manifest"];

    let mut rest = sections;
    let mut take = |title: &str| {
        rest.iter()
            .position(|section| section.title == title)
            .map(|index| rest.remove(index))
    };
    let Some(mut overview) = take("Overview") else {
        return rest;
    };
    let errors = take("Errors");
    let commands = take("Commands");
    let services = take("Services");
    let environment = take("Environment");

    let (headline, other): (Vec<_>, Vec<_>) = std::mem::take(&mut overview.rows)
        .into_iter()
        .partition(|row| HEADLINE.contains(&row.label.as_str()));
    overview.rows = headline;
    let mut identity: Vec<ReportRow> = other
        .into_iter()
        .filter(|row| IDENTITY.contains(&row.label.as_str()))
        .collect();
    identity.sort_by_key(|row| IDENTITY.iter().position(|label| *label == row.label));

    // The kind makes the report draw a name as a value, since it is what the reader scans for.
    let summary = |title: &'static str, rows: Vec<(String, String)>| ReportSection {
        title,
        rows: rows
            .into_iter()
            .map(|(label, value)| ReportRow {
                kind: ReportKind::Command(label.clone()),
                label,
                value,
                tone: ReportTone::Muted,
            })
            .collect(),
    };
    let mut arranged = vec![overview];
    arranged.extend(errors);
    arranged.push(summary(
        "Commands",
        entry
            .command_details
            .iter()
            .map(|command| (command.id.clone(), command.cwd.clone()))
            .collect(),
    ));
    arranged.push(summary(
        "Services",
        entry
            .service_details
            .iter()
            .map(|service| (service.id.clone(), service.restart.clone()))
            .collect(),
    ));
    arranged.extend(rest);
    arranged.push(ReportSection {
        title: "Technical",
        rows: identity,
    });
    arranged.extend(environment);
    arranged.push(ReportSection {
        title: "Launch",
        rows: commands
            .into_iter()
            .chain(services)
            .flat_map(|section| section.rows)
            .collect(),
    });
    arranged.retain(|section| !section.rows.is_empty());
    arranged
}

fn short_revision(revision: &str) -> &str {
    &revision[..revision.len().min(SHORT_REVISION_LEN)]
}

/// The Installed tab's label, which counts known updates. A running check spins on its own row.
pub(crate) fn installed_tab_label(state: &ExtensionsState) -> String {
    let label = ExtensionsTab::Installed.label();
    let updates = state
        .update_checks
        .values()
        .filter(|check| matches!(check, ExtensionUpdateCheck::Available { .. }))
        .count();
    if updates > 0 {
        format!("{label} {} ↑{updates}", state.entries.len())
    } else {
        format!("{label} {}", state.entries.len())
    }
}

fn select_by_id(ctx: &mut Context<AppRoot>, id: &str) {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return;
    };
    if let Some(index) = state
        .entries
        .iter()
        .position(|entry| entry.id.as_deref() == Some(id))
    {
        state.selected = index;
    }
}

/// Lands on a newly installed extension: the Installed tab, unfiltered, with its row selected.
fn show_installed(ctx: &mut Context<AppRoot>, id: &str) {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return;
    };
    state.tab = ExtensionsTab::Installed;
    state.query = TextInput::new("");
    select_by_id(ctx, id);
    normalize_selection(ctx);
}

/// Installed rows visible under the query, by group in display order. Empty groups are left out.
pub(crate) fn installed_groups(state: &ExtensionsState) -> Vec<(&'static str, Vec<usize>)> {
    let visible = matching(
        state.query.text(),
        state.entries.iter().map(|entry| {
            let mut description = extension_description(entry, state);
            if state.trusted_paths.contains(entry.path.as_str()) {
                description.push_str(" trusted ");
                description.push_str(TRUSTED_MAINTAINER);
            }
            (entry.display_name(), description)
        }),
    );
    [
        ("Active", ExtensionStatus::Loaded),
        ("Disabled", ExtensionStatus::Disabled),
    ]
    .into_iter()
    .map(|(title, status)| (title, Some(status)))
    .chain([("Problems", None)])
    .map(|(title, status)| {
        let rows = (0..state.entries.len())
            .filter(|index| visible[*index])
            .filter(|index| {
                let entry_status = state.entries[*index].status;
                match status {
                    Some(status) => entry_status == status,
                    None => !matches!(
                        entry_status,
                        ExtensionStatus::Loaded | ExtensionStatus::Disabled
                    ),
                }
            })
            .collect::<Vec<_>>();
        (title, rows)
    })
    .filter(|(_, rows)| !rows.is_empty())
    .collect()
}

pub(crate) fn available_catalog(
    state: &ExtensionsState,
) -> impl Iterator<Item = (usize, &crate::extension_catalog::CatalogEntry)> {
    state
        .catalog_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !catalog_entry_installed(state, entry))
}

pub(crate) fn visible_catalog(state: &ExtensionsState) -> Vec<usize> {
    let available: Vec<_> = available_catalog(state).collect();
    let visible = matching(
        state.query.text(),
        available.iter().map(|(_, entry)| {
            let trust = if entry.is_trusted() {
                "trusted maintained by the rozi author"
            } else {
                ""
            };
            let description = format!(
                "{} {} {} {} {} {}",
                entry.id,
                entry.description,
                entry.repository,
                entry.version,
                entry.incompatibility().unwrap_or_default(),
                trust,
            );
            (entry.title.as_str(), description)
        }),
    );
    available
        .into_iter()
        .zip(visible)
        .filter_map(|((index, _), visible)| visible.then_some(index))
        .collect()
}

pub(crate) fn selected_row(
    state: &ExtensionsState,
    installed_visible: bool,
    catalog_visible: bool,
) -> Option<ExtensionPickerRow> {
    let installed = installed_visible.then_some(ExtensionPickerRow::Installed(state.selected));
    let catalog = state
        .catalog_selected
        .filter(|_| catalog_visible)
        .map(ExtensionPickerRow::Catalog);
    match state.tab {
        ExtensionsTab::Installed => installed,
        ExtensionsTab::Available => catalog,
        ExtensionsTab::All if state.all_prefers_catalog => catalog.or(installed),
        ExtensionsTab::All => installed.or(catalog),
    }
}

/// Whether each row matches `query`, matched the way every Rozi picker matches.
fn matching<'a>(query: &str, rows: impl Iterator<Item = (&'a str, String)>) -> Vec<bool> {
    let items: Vec<_> = rows
        .map(|(label, description)| {
            SearchItem::new(label, ()).description(ItemDescription::new().right(description))
        })
        .collect();
    let mut visible = vec![query.trim().is_empty(); items.len()];
    if query.trim().is_empty() {
        return visible;
    }
    for index in tui_lipan::rank_search_palette_indices_with_mode(
        &items,
        query,
        SearchMatchMode::Hybrid,
        |_, _, score| score as f64,
    ) {
        visible[index] = true;
    }
    visible
}

/// Keeps each tab's selection on a visible row, falling back to its first one.
fn normalize_selection(ctx: &mut Context<AppRoot>) {
    let Some(state) = ctx.state.extensions.as_mut() else {
        return;
    };
    let installed: Vec<usize> = installed_groups(state)
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .collect();
    if !installed.contains(&state.selected)
        && let Some(first) = installed.first()
    {
        state.selected = *first;
    }
    let catalog = visible_catalog(state);
    if !state
        .catalog_selected
        .is_some_and(|index| catalog.contains(&index))
    {
        state.catalog_selected = catalog.first().copied();
    }
}

pub(crate) fn catalog_entry_installed(
    state: &ExtensionsState,
    entry: &crate::extension_catalog::CatalogEntry,
) -> bool {
    state
        .entries
        .iter()
        .any(|installed| installed.id.as_deref() == Some(entry.id.as_str()))
}

/// The right-aligned picker description for one row.
///
/// The manager renders this and matches queries against it, so a row the palette surfaced on a
/// description word stays actionable. The `Disabled` and `Problems` groups already name a status,
/// but a problem row's detail also carries its first error, so only the bare `disabled` label is
/// left out.
pub(crate) fn extension_description(entry: &ExtensionInfo, state: &ExtensionsState) -> String {
    let id = entry.id.as_deref();
    if id.is_some_and(|id| state.updating.contains(id)) {
        return EXTENSION_UPDATING_LABEL.to_string();
    }
    let mut parts = Vec::new();
    parts.extend(version_label(
        entry.version.as_deref(),
        id.and_then(|id| state.update_checks.get(id)),
    ));
    parts.push(
        installation_kind_label(id.and_then(|id| state.installation_kinds.get(id))).to_string(),
    );
    if !matches!(
        entry.status,
        ExtensionStatus::Loaded | ExtensionStatus::Disabled
    ) {
        parts.push(entry.status_detail());
    }
    let active = suggested_keybindings(
        entry,
        crate::config::ExtensionSuggestedKeybindingStatus::Active,
    );
    let conflicts = suggested_keybindings(
        entry,
        crate::config::ExtensionSuggestedKeybindingStatus::Conflict,
    );
    if active > 0 {
        parts.push(format!(
            "{active} key{} active",
            if active == 1 { "" } else { "s" }
        ));
    }
    if conflicts > 0 {
        parts.push(format!(
            "{conflicts} key conflict{}",
            if conflicts == 1 { "" } else { "s" }
        ));
    }
    parts.join(" · ")
}

/// The installed version, or `installed → latest` once a check found an update.
fn version_label(installed: Option<&str>, check: Option<&ExtensionUpdateCheck>) -> Option<String> {
    let Some(ExtensionUpdateCheck::Available { revision, version }) = check else {
        return installed.map(str::to_string);
    };
    // A remote that moved without bumping its version is named by commit instead.
    let latest = version
        .as_deref()
        .filter(|version| Some(*version) != installed)
        .unwrap_or_else(|| short_revision(revision));
    Some(match installed {
        Some(installed) => format!("{installed} → {latest}"),
        None => format!("→ {latest}"),
    })
}

pub(crate) fn catalog_report_sections(
    entry: &crate::extension_catalog::CatalogEntry,
    installed: bool,
    error: Option<&str>,
) -> Vec<ReportSection> {
    let row = |label: &str, value: String, tone| ReportRow {
        label: label.to_string(),
        value,
        tone,
        kind: ReportKind::Info,
    };
    let platforms = if entry.platforms.is_empty() {
        "All platforms".to_string()
    } else {
        entry.platforms.join(", ")
    };
    let compatibility = match entry.incompatibility() {
        Some(reason) => row("Compatibility", reason, ReportTone::Warning),
        None => row("Compatibility", "Compatible".into(), ReportTone::Success),
    };
    let mut sections = vec![
        ReportSection {
            title: "Overview",
            rows: [
                installed.then(|| row("Installed", "Installed".into(), ReportTone::Success)),
                Some(row("Version", entry.version.clone(), ReportTone::Plain)),
                Some(compatibility),
                Some(row("Platforms", platforms, ReportTone::Plain)),
            ]
            .into_iter()
            .flatten()
            .collect(),
        },
        ReportSection {
            title: "Trust",
            rows: vec![
                row(
                    "Review",
                    if entry.is_trusted() {
                        TRUSTED_MAINTAINER
                    } else {
                        "Not audited; inspect source before installing"
                    }
                    .to_string(),
                    if entry.is_trusted() {
                        ReportTone::Success
                    } else {
                        ReportTone::Warning
                    },
                ),
                row(
                    "Access",
                    "Unsandboxed · runs as you".to_string(),
                    ReportTone::Warning,
                ),
                row(
                    "Setup",
                    "External tools may require separate setup".to_string(),
                    ReportTone::Muted,
                ),
            ],
        },
        ReportSection {
            title: "Source",
            rows: vec![
                row("Repository", entry.repository.clone(), ReportTone::Accent),
                // `Ctrl+L` opens the full commit, and the installation uses it.
                row(
                    "Commit",
                    entry.commit[..entry.commit.len().min(12)].to_string(),
                    ReportTone::Muted,
                ),
            ],
        },
    ];
    let contributions: Vec<_> = [
        ("command", entry.commands),
        ("service", entry.services),
        ("agent", entry.agents),
        ("sidebar tab", entry.sidebar_tabs),
        ("context menu", entry.context_menus),
        ("navigation target", entry.navigation_targets),
        ("suggested key", entry.suggested_keybindings),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(noun, count)| {
        row(
            noun,
            crate::view::vocabulary::count(count, noun),
            ReportTone::Plain,
        )
    })
    .collect();
    if !contributions.is_empty() {
        sections.push(ReportSection {
            title: "Contributions",
            rows: contributions,
        });
    }
    if let Some(error) = error {
        sections.push(ReportSection {
            title: "Installation failed",
            rows: vec![row("Error", error.to_string(), ReportTone::Error)],
        });
    }
    sections
}

fn installation_kind_label(
    kind: Option<&crate::extension_installation::InstallKind>,
) -> &'static str {
    match kind {
        Some(crate::extension_installation::InstallKind::Git) => "git",
        Some(crate::extension_installation::InstallKind::Local) => "copied",
        Some(crate::extension_installation::InstallKind::Link) => "linked",
        None => "manual",
    }
}

fn suggested_keybindings(
    entry: &ExtensionInfo,
    status: crate::config::ExtensionSuggestedKeybindingStatus,
) -> usize {
    entry
        .suggested_keybindings
        .iter()
        .filter(|binding| binding.status == status)
        .count()
}

fn active_row(state: &ExtensionsState) -> Option<ExtensionPickerRow> {
    let installed = state.tab != ExtensionsTab::Available
        && installed_groups(state)
            .iter()
            .any(|(_, rows)| rows.contains(&state.selected));
    let catalog = state.tab != ExtensionsTab::Installed
        && state
            .catalog_selected
            .is_some_and(|index| visible_catalog(state).contains(&index));
    selected_row(state, installed, catalog)
}

fn selected_entry(state: &crate::state::State) -> Option<&ExtensionInfo> {
    let extensions = state.extensions.as_ref()?;
    let ExtensionPickerRow::Installed(index) = active_row(extensions)? else {
        return None;
    };
    extensions.entries.get(index)
}

/// The installation a remove acts on: the open report's, otherwise the selected row's.
fn removal_target(state: &crate::state::State) -> Option<&ExtensionInfo> {
    let extensions = state.extensions.as_ref()?;
    match extensions.detail.as_ref() {
        Some(detail) => extensions
            .entries
            .iter()
            .find(|entry| identity(entry) == detail.path),
        None => selected_entry(state),
    }
}

fn selected_catalog_entry(
    state: &crate::state::State,
) -> Option<&crate::extension_catalog::CatalogEntry> {
    let extensions = state.extensions.as_ref()?;
    let ExtensionPickerRow::Catalog(index) = active_row(extensions)? else {
        return None;
    };
    extensions.catalog_entries.get(index)
}

fn merged_for(state: &crate::state::State, entry: &ExtensionInfo) -> ExtensionSettings {
    state
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.merged.get(&identity(entry)))
        .cloned()
        .unwrap_or_else(|| entry.settings.clone())
}

fn identity(entry: &ExtensionInfo) -> String {
    entry.path.clone()
}

fn installation_path(entry: &ExtensionInfo) -> std::result::Result<PathBuf, String> {
    crate::platform::extensions::resolve_installation_path(
        &crate::config::extensions_dir_path(),
        &entry.path,
    )
}

fn cleanup_disabled_after_removal(ctx: &mut Context<AppRoot>, entry: &ExtensionInfo) {
    let Some(id) = entry.id.as_deref() else {
        return;
    };
    if duplicate_installation_remains(&ctx.state, entry) {
        return;
    }
    let mut user = match crate::config::read_user_extension_config() {
        Ok(user) => user,
        Err(error) => {
            notify_error(ctx, "Disabled list not updated", error);
            return;
        }
    };
    let before = user.disabled.len();
    user.disabled.retain(|candidate| candidate.trim() != id);
    if user.disabled.len() != before
        && let Err(error) = crate::config::persist_extensions_disabled(&user.disabled)
    {
        notify_error(ctx, "Disabled list not updated", error);
    }
}

fn duplicate_installation_remains(state: &crate::state::State, entry: &ExtensionInfo) -> bool {
    let Some(id) = entry.id.as_deref() else {
        return false;
    };
    state.extensions.as_ref().is_some_and(|state| {
        state
            .entries
            .iter()
            .any(|candidate| candidate.path != entry.path && candidate.id.as_deref() == Some(id))
    })
}

fn stop_before_removal(
    ctx: &mut Context<AppRoot>,
    entry: &ExtensionInfo,
) -> std::result::Result<Option<Update>, String> {
    if entry.status != ExtensionStatus::Loaded {
        return Ok(None);
    }
    let Some(id) = entry.id.as_ref() else {
        return Ok(None);
    };
    let mut user = crate::config::read_user_extension_config()?;
    if !user.disabled.iter().any(|candidate| candidate.trim() == id) {
        user.disabled.push(id.clone());
        user.disabled.sort();
        user.disabled.dedup();
        crate::config::persist_extensions_disabled(&user.disabled)?;
    }
    let update = crate::ops::config::reload_extensions_quiet(ctx);
    Ok(Some(update))
}

fn copy(ctx: &mut Context<AppRoot>, text: &str, success: &str) -> Update {
    match ctx.clipboard().copy(text) {
        Ok(()) => notify_info(ctx, success),
        Err(error) => notify_error(ctx, "Copy failed", error.to_string()),
    }
    Update::full()
}

fn notify_info(ctx: &mut Context<AppRoot>, message: &str) {
    crate::pane::pty_events::notify_info(ctx, message);
}

/// A suggested keybinding an existing binding already owns is silently dropped, so installing or
/// enabling an extension that carries one warns rather than leaving the row description to say it.
fn warn_about_key_conflicts(ctx: &mut Context<AppRoot>, id: &str) {
    let conflicts = ctx
        .state
        .extensions
        .as_ref()
        .and_then(|extensions| {
            extensions
                .entries
                .iter()
                .find(|entry| entry.id.as_deref() == Some(id))
        })
        .map(|entry| {
            suggested_keybindings(
                entry,
                crate::config::ExtensionSuggestedKeybindingStatus::Conflict,
            )
        })
        .unwrap_or_default();
    if conflicts == 0 {
        return;
    }
    crate::pane::pty_events::notify_warning(
        ctx,
        format!("{id} keybindings not bound"),
        format!(
            "{conflicts} suggested key{} already bound",
            if conflicts == 1 { "" } else { "s" }
        ),
    );
}

fn notify_warning(ctx: &mut Context<AppRoot>, title: &str, detail: impl Into<String>) {
    crate::pane::pty_events::notify_warning(ctx, title, detail.into());
}

fn notify_error(ctx: &mut Context<AppRoot>, title: &str, detail: impl Into<String>) {
    crate::pane::pty_events::notify_error(ctx, title, detail.into());
}

#[cfg(test)]
mod tests {
    use super::{
        TRUSTED_MAINTAINER, catalog_report_sections, catalog_source_url, trusted_remote,
        version_label,
    };
    use crate::config::ReportTone;
    use crate::state::ExtensionUpdateCheck;

    #[test]
    fn background_extension_warnings_replace_success_toasts() {
        crate::test_support::on_large_stack(|| {
            let _guard = crate::test_support::lock_config_file();
            let mut backend = tui_lipan::TestBackend::new(crate::AppRoot::default());
            backend.state_mut().extension_install = Some(crate::state::ExtensionInstall {
                repository: None,
                label: "demo".into(),
                detail: None,
            });
            backend
                .dispatch(crate::Msg::ExtensionsInstallFinished(Ok(
                    crate::msg::ExtensionInstallOutcome {
                        id: "demo".into(),
                        warning: Some("Installed demo, reload failed".into()),
                    },
                )))
                .unwrap();
            backend.state_mut().extension_update = Some(crate::state::ExtensionUpdateRun {
                id: 1,
                pending: Default::default(),
            });
            backend
                .dispatch(crate::Msg::ExtensionsUpdatesFinished {
                    run: 1,
                    results: vec![(
                        "demo".into(),
                        Ok(crate::msg::ExtensionUpdateOutcome {
                            changed: true,
                            warning: Some("Updated demo, reload failed".into()),
                        }),
                    )],
                })
                .unwrap();
            let messages: Vec<_> = backend
                .state()
                .replaceable_toasts
                .values()
                .map(|toast| toast.content())
                .collect();
            assert_eq!(messages.len(), 2, "{messages:?}");
            assert!(
                messages
                    .iter()
                    .all(|message| message.contains("reload failed"))
            );
        });
    }

    fn catalog_entry() -> crate::extension_catalog::CatalogEntry {
        serde_json::from_value(serde_json::json!({
            "repository": "tui-lipan/vim-rozi-navigator",
            "source": "https://github.com/tui-lipan/vim-rozi-navigator.git",
            "commit": "5b5c8b9323e260a7c10a63d792274ca155d51e26",
            "manifest_path": "extension.toml",
            "id": "vim-rozi-navigator",
            "title": "Vim and Neovim navigator",
            "description": "Split-aware navigation",
            "version": "0.2.1",
            "api": 1,
            "min_rozi": null,
            "platforms": [],
            "homepage": null,
            "stars": 0,
            "updated_at": "2026-09-21T00:00:00Z",
            "commands": 0,
            "services": 0,
            "agents": 0,
            "sidebar_tabs": 0,
            "navigation_targets": 0,
            "suggested_keybindings": 0
        }))
        .unwrap()
    }

    #[test]
    fn catalog_source_links_the_indexed_commit() {
        let entry = catalog_entry();
        assert_eq!(
            catalog_source_url(&entry),
            "https://github.com/tui-lipan/vim-rozi-navigator/tree/\
             5b5c8b9323e260a7c10a63d792274ca155d51e26"
        );
    }

    #[test]
    fn catalog_trust_identifies_only_the_authors_listed_repositories() {
        let mut entry = catalog_entry();
        for repository in [
            "tui-lipan/antigravity-rozi-sessions",
            "tui-lipan/claude-rozi-sessions",
            "tui-lipan/codex-rozi-sessions",
            "tui-lipan/rozi-terminal-browser",
            "tui-lipan/vim-rozi-navigator",
        ] {
            entry.repository = repository.into();
            for installed in [false, true] {
                let sections = catalog_report_sections(&entry, installed, None);
                let review = sections
                    .iter()
                    .flat_map(|section| &section.rows)
                    .find(|row| row.label == "Review")
                    .unwrap();
                assert_eq!(review.value, TRUSTED_MAINTAINER);
                assert_eq!(review.tone, ReportTone::Success);
                let access = sections
                    .iter()
                    .flat_map(|section| &section.rows)
                    .find(|row| row.label == "Access")
                    .unwrap();
                assert_eq!(access.value, "Unsandboxed · runs as you");
            }
        }
        // A copied ID/title, a similar owner, or another repository in the organization
        // does not receive the author's endorsement.
        for repository in [
            "someone/vim-rozi-navigator",
            "tui-lipan-lookalike/vim-rozi-navigator",
            "tui-lipan/vim-rozi-navigator-copy",
            "tui-lipan/another-extension",
        ] {
            entry.repository = repository.into();
            let sections = catalog_report_sections(&entry, false, None);
            let review = sections
                .iter()
                .flat_map(|section| &section.rows)
                .find(|row| row.label == "Review")
                .unwrap();
            assert_eq!(
                review.value,
                "Not audited; inspect source before installing"
            );
            assert_eq!(review.tone, ReportTone::Warning);
        }
    }

    #[test]
    fn installed_trust_requires_a_listed_github_source() {
        assert!(trusted_remote(
            "https://github.com/tui-lipan/rozi-finder.git"
        ));
        for remote in [
            "https://github.com/someone/rozi-finder.git",
            "https://forge.example/tui-lipan/rozi-finder.git",
            "https://github.com/elsewhere/git/../tui-lipan/rozi-finder.git",
        ] {
            assert!(!trusted_remote(remote), "{remote}");
        }
    }

    #[test]
    fn version_label_names_an_update_by_version_or_commit() {
        let available = |version: Option<&str>| ExtensionUpdateCheck::Available {
            revision: "89abcdef0123456789abcdef0123456789abcdef".to_string(),
            version: version.map(str::to_string),
        };
        assert_eq!(version_label(Some("0.2.1"), None).as_deref(), Some("0.2.1"));
        assert_eq!(
            version_label(Some("0.2.1"), Some(&ExtensionUpdateCheck::Current)).as_deref(),
            Some("0.2.1")
        );
        assert_eq!(
            version_label(
                Some("0.2.1"),
                Some(&ExtensionUpdateCheck::Failed("offline".into()))
            )
            .as_deref(),
            Some("0.2.1")
        );
        assert_eq!(
            version_label(Some("0.2.1"), Some(&available(Some("0.2.2")))).as_deref(),
            Some("0.2.1 → 0.2.2")
        );
        assert_eq!(
            version_label(Some("0.2.1"), Some(&available(Some("0.2.1")))).as_deref(),
            Some("0.2.1 → 89abcde")
        );
        assert_eq!(
            version_label(Some("0.2.1"), Some(&available(None))).as_deref(),
            Some("0.2.1 → 89abcde")
        );
        assert_eq!(
            version_label(None, Some(&available(Some("0.2.2")))).as_deref(),
            Some("→ 0.2.2")
        );
        assert_eq!(version_label(None, None), None);
    }
}
