use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use notify::Watcher;
use tui_lipan::prelude::*;

use crate::state::PaneIdentity;
use crate::{AppRoot, Msg};

/// Watches the config file's directory and requests a live reload when `config.toml` changes
/// on disk. Watching the parent directory (like tui-lipan's `ThemeWatcher`) catches editors
/// that save via write-to-temp + rename; rozi's own persistence writes are filtered out in
/// the `Msg::ConfigFileChanged` handler by comparing against the last text this process read
/// or wrote. Stops when this window closes.
pub(crate) fn spawn_config_watcher(link: &CommandLink<Msg>, window: std::sync::Weak<()>) {
    let link = link.clone();
    std::thread::spawn(move || {
        let path = crate::config::config_path();
        let Some(dir) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
        else {
            return;
        };
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let Ok(mut watcher) = notify::recommended_watcher(event_tx) else {
            return;
        };
        if watcher
            .watch(&dir, notify::RecursiveMode::NonRecursive)
            .is_err()
        {
            return;
        }

        let mut previous = std::fs::read_to_string(&path).ok();
        while window.strong_count() > 0 {
            let event = match event_rx.recv_timeout(Duration::from_secs(2)) {
                Ok(Ok(event)) => event,
                Ok(Err(_)) | Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if !event_touches_config(&event, &path) {
                continue;
            }
            // Editors save in bursts (create + data + rename events); coalesce them into one
            // reload by draining until the events go quiet.
            loop {
                match event_rx.recv_timeout(Duration::from_millis(150)) {
                    Ok(_) => {}
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            let current = std::fs::read_to_string(&path).ok();
            if previous != current {
                previous = current;
                link.send(Msg::ConfigFileChanged);
            }
        }
    });
}

/// Watches the extension store's revision and requests an extension reload when another process,
/// or this one, changes the installed set. Only the revision file counts: staging clones and
/// metadata records written beside it are ignored, and edits inside an extension are never seen.
pub(crate) fn spawn_extension_store_watcher(link: &CommandLink<Msg>, window: std::sync::Weak<()>) {
    let link = link.clone();
    std::thread::spawn(move || {
        let root = crate::config::extensions_dir_path();
        let report = |message: String| {
            link.send(Msg::BackgroundError {
                title: "Extension changes not watched",
                message: format!(
                    "{message}\nRun `rozi run-action reload-extensions` after a change"
                ),
            });
        };
        let control = match crate::config::extension_store_revision::ensure_control_dir_in(&root) {
            Ok(control) => control,
            Err(error) => return report(error.to_string()),
        };
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let mut watcher = match notify::recommended_watcher(event_tx) {
            Ok(watcher) => watcher,
            Err(error) => return report(error.to_string()),
        };
        if let Err(error) = watcher.watch(&control, notify::RecursiveMode::NonRecursive) {
            return report(error.to_string());
        }
        // An installation that finished between the first extension scan and this watch is
        // otherwise missed; the handler drops the wakeup when nothing changed.
        link.send(Msg::ExtensionStoreChanged);

        while window.strong_count() > 0 {
            let event = match event_rx.recv_timeout(Duration::from_secs(2)) {
                Ok(Ok(event)) => event,
                Ok(Err(_)) | Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if !event_touches_store_revision(&event) {
                continue;
            }
            loop {
                match event_rx.recv_timeout(Duration::from_millis(150)) {
                    Ok(_) => {}
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            link.send(Msg::ExtensionStoreChanged);
        }
    });
}

fn event_touches_store_revision(event: &notify::Event) -> bool {
    use notify::EventKind;
    matches!(
        event.kind,
        EventKind::Any | EventKind::Create(_) | EventKind::Modify(_)
    ) && event
        .paths
        .iter()
        .any(|path| crate::config::extension_store_revision::is_revision_file(path))
}

/// Handles an extension-store wakeup. A change this client already scanned, such as one it made
/// itself and reloaded for, stays silent.
pub(crate) fn extension_store_changed(ctx: &mut Context<AppRoot>) -> Update {
    // An update run reconciles the store once every checkout has settled. Keep its intermediate
    // revisions unseen so completion also reconciles changes another client made meanwhile.
    if ctx.state.extension_update.is_some()
        || !crate::config::extension_store_revision::changed_since_last_scan()
    {
        return Update::none();
    }
    reload_extensions(ctx)
}

fn event_touches_config(event: &notify::Event, target: &std::path::Path) -> bool {
    use notify::EventKind;
    if !matches!(
        event.kind,
        EventKind::Any | EventKind::Create(_) | EventKind::Modify(_)
    ) {
        return false;
    }
    let Some(target_name) = target.file_name() else {
        return false;
    };
    event
        .paths
        .iter()
        .any(|path| path.file_name().is_some_and(|name| name == target_name))
}

/// Handles a config-watcher wakeup: reloads only when the file content actually differs from
/// what rozi last read or wrote, so self-persistence and no-op saves stay silent.
pub(crate) fn config_file_changed(ctx: &mut Context<AppRoot>) -> Update {
    if !crate::config::config_text_changed_on_disk() {
        // A sibling may already have loaded or saved the edit. The watcher filters
        // unchanged text per window, so apply that edit here without a second toast.
        return if crate::ops::window_registry::has_multiple_windows() {
            reload_config_quiet(ctx)
        } else {
            Update::none()
        };
    }
    // A reload can change `[keys]` bindings and user commands; resync the palette.
    ctx.state.commands_dirty = true;
    reload_config(ctx)
}

/// Re-reads `config.toml` and applies it live: config fields, keymap/user commands, theme
/// (including switching the theme file watcher), and pane chrome - the same result a restart
/// would produce, without losing running panes/workspaces/session state.
pub(crate) fn reload_config(ctx: &mut Context<AppRoot>) -> Update {
    reload(ctx, Some("Config reloaded"))
}

pub(crate) fn reload_config_quiet(ctx: &mut Context<AppRoot>) -> Update {
    reload(ctx, None)
}

/// Rescans installed extension manifests and reconciles their runtime contributions.
///
/// Extension discovery is part of config loading, so this necessarily re-reads `config.toml` too.
pub(crate) fn reload_extensions(ctx: &mut Context<AppRoot>) -> Update {
    reload(ctx, Some("Extensions reloaded"))
}

pub(crate) fn reload_extensions_quiet(ctx: &mut Context<AppRoot>) -> Update {
    reload(ctx, None)
}

fn reload(ctx: &mut Context<AppRoot>, success_message: Option<&'static str>) -> Update {
    // Extension reloads must refresh command registration even when config.toml itself did not
    // change.
    ctx.state.commands_dirty = true;
    let loaded = crate::config::load_client_config(ctx.state.config.input.frontend);
    if loaded.rejected {
        return report_config_issues(ctx, &loaded.warnings, true, None);
    }
    let mut new_config = loaded.config;
    // The file does not have a size the zoom keys have yet to save.
    if ctx.state.font_size_unsaved.is_some() {
        new_config.desktop_font.points = ctx.state.config.desktop_font.points;
    }

    let resolved = {
        let desktop = matches!(
            new_config.input.frontend,
            crate::config::InputFrontend::Desktop | crate::config::InputFrontend::MacosDesktop
        )
        .then_some(crate::config::DesktopSystemTheme {
            scheme: ctx.host_color_scheme(),
            dark: new_config.theme.dark.as_str(),
            light: new_config.theme.light.as_str(),
        });
        crate::config::resolve_theme_with(
            &new_config.theme.name,
            ctx.host_terminal_colors(),
            desktop,
        )
    };
    let start_theme_tick =
        crate::ops::theme::install_theme_watcher(ctx, resolved.watch_path.as_deref());

    // Same trick for the clock repaint loop: it reschedules itself only while a clock segment
    // is configured, so it needs a kick here exactly when it wasn't already running.
    let had_workbar_tick = ctx.state.config.workbar.has_clock();
    let start_workbar_tick = !had_workbar_tick && new_config.workbar.has_clock();

    // `sidebar.startup` is a startup default only. A reload deliberately does not reapply it:
    // visibility is client-local view chrome, so the file must not reach in and open or close a
    // running client's sidebar - not on an unrelated edit, and not on an edit to the key itself.
    ctx.state.sidebar.reconcile(&new_config.sidebar);
    // Preset indices and font preview snapshots belong to the config that opened the picker.
    if ctx.state.settings_choice.as_ref().is_some_and(|editor| {
        matches!(
            editor.action,
            crate::state::SettingsAction::SidebarLayoutPreset
                | crate::state::SettingsAction::DesktopFamily
        )
    }) {
        ctx.state.settings_choice = None;
        ctx.request_focus(crate::view::settings_palette_key());
    }
    // Every reload invalidates scheduled/running results, including interval-only and
    // command-shell-only changes. Keep matching in-flight guards until their old results arrive so
    // the replacement polls cannot overlap them.
    ctx.state.workbar.reconcile(&new_config.workbar);
    // The reveal delay and wheel multiplier live in the runtime rather than in `State`, so a reload
    // has to push them across explicitly - otherwise they silently need a restart.
    ctx.set_command_chord_reveal_delay(new_config.input.which_key.reveal_delay());
    ctx.set_scroll_wheel_multiplier(new_config.input.scroll_multiplier);
    ctx.set_clipboard_config(crate::app::clipboard_config(&new_config));
    let (extension_generations, stale_extensions) = crate::config::reconcile_generations(
        Some(&ctx.state.config),
        &mut new_config,
        &ctx.state.extension_generations,
    );
    ctx.state.extension_generations = extension_generations;
    crate::ops::command_visibility::forget_retired(&mut ctx.state);
    // Compare the name before replacing the config so a bad edit keeps the cached theme.
    let theme = crate::ops::theme::theme_to_install(ctx, &resolved, &new_config.theme.name);
    let font_changed = ctx.state.config.desktop_font != new_config.desktop_font;
    let opacity_changed = ctx.state.config.desktop_background_opacity.to_bits()
        != new_config.desktop_background_opacity.to_bits();
    let padding_changed =
        ctx.state.config.desktop_window_padding != new_config.desktop_window_padding;
    ctx.state.config = new_config;
    crate::ops::peers::reconcile_on_config_reload(ctx);
    ctx.state.window_workbar_hidden = false;
    if font_changed {
        sync_desktop_font(ctx);
    }
    if opacity_changed {
        sync_desktop_background_opacity(ctx);
    }
    if padding_changed {
        sync_desktop_window_padding(ctx);
    }
    crate::ops::theme::apply_resolved_theme(ctx, theme);
    // And again for the release check. A changed `interval_hours` needs no kick: the loop reads
    // the interval each time it reschedules, so the next tick already uses the new one.
    let update_check_interval = ctx.state.arm_update_check();
    crate::ops::extensions_manager::config_reloaded(ctx);
    // Agent detection runs in the session server against the server's own config load, so the
    // reload has to be forwarded rather than applied here. Only the controller may: `detected_agent`
    // is one answer shared by every attached client, not a per-client view.
    if ctx.state.is_controller()
        && let Some(client) = ctx.state.current().session_client.as_ref()
    {
        client.reload_agents();
        client.reload_spawn_policy();
    }
    if let Some(client) = ctx.state.scratch_client() {
        client.reload_agents();
        client.reload_spawn_policy();
    }
    reload_sleep_policy(ctx);
    crate::ops::context_menu::agents::refresh(ctx);
    let _ = crate::ops::pick::unload_extensions(ctx, &stale_extensions);
    let _ = crate::ops::published_rows::unload_extensions(ctx, &stale_extensions);
    crate::ops::sidebar_streams::unload_extensions(&mut ctx.state, &stale_extensions);
    crate::ops::extensions::unload(ctx, &stale_extensions);
    crate::ops::placement::retire(ctx, &stale_extensions);
    crate::ops::menu_streams::reap(&mut ctx.state);
    // A reload cannot change visibility, but it can change the tab set and panel split, so the
    // caches and active-tab refresh still run. Refresh work is kicked explicitly below, so only
    // the synchronous focus/cache effects are needed here.
    let _ = crate::update::sidebar::visibility_changed(ctx);
    if ctx.state.sidebar_shown() && ctx.state.sidebar.focused {
        crate::update::sidebar::refocus_body(ctx);
    }
    crate::update::workbar::request_command_polls(ctx);
    crate::ops::services::reconcile_services(ctx);
    let start_services_tick =
        !ctx.state.services.running.is_empty() || !ctx.state.services.pending.is_empty();

    let mut warnings = loaded.warnings;
    warnings.extend(resolved.warnings);
    let _ = report_config_issues(ctx, &warnings, false, success_message);
    crate::events::emit(
        &ctx.state,
        crate::events::Event::new(
            crate::events::EventKind::ConfigReloaded,
            vec![("path", crate::config::config_path().display().to_string())],
        ),
    );

    if start_theme_tick
        || start_workbar_tick
        || start_services_tick
        || update_check_interval.is_some()
    {
        let services_epoch = ctx.state.services.epoch;
        Update::full_with_command(ctx.link().command(move |link: CommandLink<Msg>| {
            if start_theme_tick {
                // Arming the first tick must not hold this worker for 150ms while the pollers
                // below are still waiting to start.
                link.send_after(Duration::from_millis(150), Msg::ThemeTick);
            }
            if start_workbar_tick {
                link.send(Msg::WorkbarTick);
            }
            if start_services_tick {
                link.send_after(
                    Duration::from_secs(1),
                    Msg::ServicesTick {
                        epoch: services_epoch,
                    },
                );
            }
            if let Some(interval) = update_check_interval {
                // A full interval before the first check: turning the key back on is not a reason
                // to reach for the network while the user is still editing the file.
                link.send_after(interval, Msg::UpdateCheckTick);
            }
        }))
    } else {
        Update::full()
    }
}

pub(crate) fn sync_desktop_font(ctx: &Context<AppRoot>) {
    let host = ctx.host();
    if host.supports_window_font() {
        let _ = host.set_window_font(
            ctx.state.shown_desktop_font(),
            ctx.link().callback(Msg::DesktopFontApplied),
        );
    }
}

pub(crate) fn sync_desktop_background_opacity(ctx: &Context<AppRoot>) {
    let _ = ctx
        .host()
        .set_background_opacity(ctx.state.config.desktop_background_opacity);
}

pub(crate) fn sync_desktop_window_padding(ctx: &Context<AppRoot>) {
    let [horizontal, vertical] = ctx.state.config.desktop_window_padding;
    let _ = ctx.host().set_window_padding(horizontal, vertical);
}

pub(crate) fn report_desktop_font(
    ctx: &mut Context<AppRoot>,
    result: tui_lipan::host::ServiceResult<Vec<String>>,
) -> Update {
    match result {
        Ok(missing) if !missing.is_empty() => {
            let text = format!("Unavailable: {}. Using fallback fonts.", missing.join(", "));
            crate::pane::pty_events::notify_warning(ctx, "Desktop font", text);
            Update::full()
        }
        Ok(_) => Update::none(),
        Err(error) => {
            crate::pane::pty_events::notify_error(ctx, "Desktop font", error.to_string()).update()
        }
    }
}

fn report_config_issues(
    ctx: &mut Context<AppRoot>,
    warnings: &[String],
    rejected: bool,
    success_message: Option<&str>,
) -> Update {
    // Toasts only: this runs while the TUI owns the terminal, where stderr is the same tty and a
    // write lands at the focused pane's cursor until something repaints those cells.
    if rejected {
        let body = if warnings.is_empty() {
            "Config parse failed".to_string()
        } else {
            warnings.join("\n")
        };
        return crate::pane::pty_events::notify_error(ctx, "Config not applied", body).update();
    }
    if let Some((title, body)) = crate::config::config_warnings_toast(warnings) {
        crate::pane::pty_events::notify_warning(ctx, title, body);
    } else if let Some(message) = success_message {
        crate::pane::pty_events::notify_info(ctx, message);
    }
    Update::none()
}

/// Opens `config.toml` in `$EDITOR` (falling back to `$VISUAL`, then `vi`) in a new pane, so
/// hand-editing the config doesn't require remembering or typing its path.
pub(crate) fn open_config_file(ctx: &mut Context<AppRoot>) -> Update {
    open_file_in_editor(
        ctx,
        crate::config::config_path(),
        crate::state::PendingSessionAction::OpenConfigFile,
    )
}

pub(crate) fn open_file_in_editor(
    ctx: &mut Context<AppRoot>,
    path: std::path::PathBuf,
    pending: crate::state::PendingSessionAction,
) -> Update {
    let editor = config_editor();
    if let Some(command) = missing_editor_command(&editor) {
        crate::pane::pty_events::notify_error(
            ctx,
            "Editor not found",
            crate::pane::pty_events::ToastBody::new(format!("`{command}` is not available"))
                .hint("Set `$EDITOR`"),
        );
        return Update::none();
    }
    if let Some(update) = crate::ops::session::ensure_session_for_pty(ctx, pending) {
        return update;
    }
    let launch = match editor_launch(&editor, &path) {
        Ok(launch) => launch,
        Err(error) => {
            crate::pane::pty_events::notify_error(ctx, "Editor not found", error);
            return Update::none();
        }
    };

    let identity = PaneIdentity {
        launch: Some(launch),
        ..PaneIdentity::default()
    };
    crate::pane::lifecycle::spawn_interactive_pane(
        ctx,
        ctx.state.current().active_workspace,
        None,
        identity,
    )
    .1
}

/// Builds the direct argv that opens `path` in `editor`.
///
/// Direct execution rather than a shell command string: a `PaneLaunch::Shell` command runs through
/// the command shell, which on Windows defaults to `cmd.exe /D /S /C`, and `cmd.exe` does not strip
/// the POSIX single quotes a `sh -c` string needs. Quoting the path for one shell corrupts it in
/// the other - the editor opens a file whose name still carries the quotes - so the path is passed
/// as its own process argument and never quoted at all.
pub(crate) fn editor_launch(
    editor: &str,
    path: &std::path::Path,
) -> std::result::Result<crate::pane::launch::PaneLaunch, String> {
    let mut argv = editor_words(editor);
    argv.push(path.to_string_lossy().into_owned());
    crate::pane::launch::PaneLaunch::direct(argv)
}

/// Splits an `$EDITOR` value into argv words, honoring the quotes people put around a program path
/// that contains spaces (`"/opt/my editor/bin/edit" --wait`).
fn editor_words(value: &str) -> Vec<String> {
    quoted_words(value).0
}

/// Quotes group literal arguments. Backslashes (including Windows paths) stay literal.
/// The launcher editor rejects an open quote. Keep accepting it in legacy $EDITOR values.
pub(crate) fn quoted_words(value: &str) -> (Vec<String>, Option<char>) {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote = None;

    for ch in value.chars() {
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => current.push(ch),
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                started = true;
            }
            None if ch.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            None => {
                current.push(ch);
                started = true;
            }
        }
    }
    if started {
        words.push(current);
    }
    (words, quote)
}

pub(crate) fn config_editor() -> String {
    std::env::var("EDITOR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::env::var("VISUAL")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or_else(|| "vi".to_string())
}

pub(crate) fn missing_editor_command(editor: &str) -> Option<String> {
    let words = editor_words(editor);
    let command = words.first().map_or("", String::as_str);
    if command.is_empty() || command_exists(command) {
        None
    } else {
        Some(command.to_string())
    }
}

fn command_exists(command: &str) -> bool {
    crate::platform::command::program_exists(command)
}

/// Reload host-owned policy after a successful save or config reload.
pub(crate) fn reload_sleep_policy(ctx: &Context<AppRoot>) {
    if ctx.state.is_controller()
        && let Some(client) = ctx.state.current().session_client.as_ref()
    {
        client.reload_sleep_policy();
    }
    if let Some(client) = ctx.state.scratch_client() {
        client.reload_sleep_policy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_words_reads_bare_command() {
        assert_eq!(editor_words("nvim --clean"), ["nvim", "--clean"]);
    }

    #[test]
    fn editor_words_reads_quoted_command() {
        assert_eq!(
            editor_words("'/opt/my editor/bin/edit' --wait"),
            ["/opt/my editor/bin/edit", "--wait"]
        );
    }

    #[test]
    fn editor_launch_passes_the_path_as_its_own_argument() {
        let launch = editor_launch(
            "nvim",
            std::path::Path::new(r"C:\Users\me\rozi\config.toml"),
        )
        .expect("editor launch");
        assert_eq!(
            launch.argv(),
            Some(
                &[
                    "nvim".to_string(),
                    r"C:\Users\me\rozi\config.toml".to_string()
                ][..]
            )
        );
    }

    #[test]
    fn editor_launch_keeps_spaced_paths_unquoted() {
        let launch = editor_launch(
            "code -w",
            std::path::Path::new("/home/me/my dir/config.toml"),
        )
        .expect("editor launch");
        assert_eq!(
            launch.argv(),
            Some(
                &[
                    "code".to_string(),
                    "-w".to_string(),
                    "/home/me/my dir/config.toml".to_string(),
                ][..]
            )
        );
    }
}
