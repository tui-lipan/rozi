use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use tui_lipan::FocusChanged;
use tui_lipan::prelude::*;

use crate::Msg;
#[cfg(test)]
use crate::config;
use crate::config::Config;
use crate::input::routing;
use crate::session::bootstrap::SessionStart;
use crate::state::{State, ThemePreset};
use crate::{commands, control, events, ops, state, update, view};

mod desktop;
mod entry;
pub(crate) mod exit_report;
mod relaunch;
mod startup;

pub use desktop::{
    DESKTOP_APP_ID, DesktopWindowOptions, desktop_bundle_supplies_icon,
    desktop_window_geometry_path, report_startup_error, run_desktop,
};
pub use entry::run;
pub(crate) use entry::{
    clipboard_config, clipboard_copy_feedback_duration, desktop_client_app, sync_cursor_trail,
};
use startup::{StartupCwd, StartupProfile, StartupSession, StartupTasks};

/// How a secondary desktop OS window starts inside an already-running `rozi-desktop` process.
pub(crate) enum SecondaryWindowStart {
    Attach {
        request: state::AttachRequest,
        /// The workspace to show once attached, and the pane to focus there; `None` opens a new
        /// one.
        initial_target: Option<(usize, Option<crate::pane::id::PaneId>)>,
    },
    Picker {
        last_session: Option<String>,
    },
}

pub struct AppRoot {
    config: Config,
    desktop_font_families: Option<Rc<dyn Fn() -> Vec<String>>>,
    initial_window_target: Option<(usize, Option<crate::pane::id::PaneId>)>,
    /// The desktop window this root draws, when it owns workspaces apart from the main view.
    desktop_window: Option<crate::layout::shared::WindowToken>,
    pub(crate) drop_placement: Option<(crate::platform::desktop_drop::Placement, String)>,
    startup_profile: Option<StartupProfile>,
    /// The first pane's directory for a created session (`sessions new --cwd`, `worktrees open`).
    startup_cwd: Option<StartupCwd>,
    startup_messages: Vec<String>,
    control_listener: Option<crate::platform::ipc::IpcListener>,
    desktop_listener: Option<crate::platform::desktop_instance::InstanceListener>,
    control_guard: Option<control::ControlSocketGuard>,
    /// The attach the launch asked for, or the startup picker (`--pick`, the default
    /// `[session] startup = "picker"`, or a `last` whose session is gone). Opening the picker
    /// attaches nothing, so the client starts sessionless even when the list is empty.
    startup_session: StartupSession,
    /// Loaded once; never synchronized into another running client.
    sidebar_memory: Option<[bool; 2]>,
    agent_picker_filter: state::AgentPickerFilter,
    /// Whether to install the process-global terminal-hangup handler
    /// ([`platform::server_lifecycle::on_hangup`]) at startup. Only the real [`run`] wants this:
    /// a `TestBackend`-driven test constructs its app through [`Default`], and a test process must
    /// not have its `SIGHUP`/`SIGTERM` disposition rewritten out from under the harness (nor can
    /// several parallel tests each claim the one install slot).
    watch_hangup: bool,
    /// Whether the startup task may do anything beyond handing back the command link: watch the
    /// config file, install the hangup handler, serve the control socket, attach to (or create, or
    /// discover) a session server, arm the theme and workbar ticks. Only the real [`run`] wants it.
    ///
    /// A `TestBackend`-driven test builds its app through [`Default`], where none of that is
    /// survivable. Every test in one binary derives the same `eph-<id>` name, so they would all
    /// race to bootstrap and then share one real server; and any message such a task lands
    /// mid-test arrives inside whatever `pump` happens to be running, which is what made
    /// assertions about panes, hosts, and in-flight polls flake under load.
    startup_tasks: bool,
    /// Closing a window also retires its discovery and filesystem watchers.
    window_lifetime: std::sync::Arc<()>,
    /// Whether this client may contact the public release host at all, for the check it runs at
    /// startup and for the periodic ones after it. Integration apps keep their session/control
    /// workers but must never reach GitHub, whatever `[updates]` says.
    update_checks: bool,
    /// The release notes this build carries, and whether this launch shows them once the client is
    /// idle.
    release_notes: Option<(ops::release_notes::WhatsNew, bool)>,
    /// Whether this launch welcomes a first install once a session is on screen. Integration apps
    /// turn it off: their scripted keys would land on the card instead of the panes.
    welcome: bool,
    event_hub: events::EventHub,
    /// Whether the DevTools App tab republish timer runs. Armed from `view()` once DevTools shows,
    /// and stopped by the first tick that finds it hidden.
    pub(crate) devtools_metrics_ticking: Cell<bool>,
    /// Where a relaunch leaves the build to hand the terminal to, for the runner to find once the
    /// UI is gone.
    handover: state::HandoverSlot,
    /// Whether Restart rozi may look for the installed rozi by running it. Only the real [`run`]
    /// wants it: a test binary sits where the installed one would, and running it with
    /// `api describe` would run tests.
    finds_binaries: bool,
    #[cfg(test)]
    test_session_client: Option<crate::session::client::SessionClient>,
}

impl Default for AppRoot {
    fn default() -> Self {
        let config = Config::default();
        Self {
            config,
            desktop_font_families: None,
            initial_window_target: None,
            desktop_window: None,
            drop_placement: None,
            startup_profile: None,
            startup_cwd: None,
            startup_messages: Vec::new(),
            control_listener: None,
            desktop_listener: None,
            control_guard: None,
            startup_session: StartupSession::Attach {
                request: state::AttachRequest::new(
                    crate::session::naming::ephemeral_session_name(),
                    state::AttachMode::JoinOrStart,
                ),
                auto_created: true,
            },
            sidebar_memory: None,
            agent_picker_filter: Default::default(),
            watch_hangup: false,
            startup_tasks: false,
            window_lifetime: Default::default(),
            update_checks: false,
            release_notes: None,
            welcome: false,
            event_hub: events::EventHub::default(),
            devtools_metrics_ticking: Cell::new(false),
            handover: state::HandoverSlot::default(),
            finds_binaries: false,
            #[cfg(test)]
            test_session_client: None,
        }
    }
}

impl AppRoot {
    fn new(
        config: Config,
        startup_profile: Option<StartupProfile>,
        mut startup_messages: Vec<String>,
        control_listener: Option<crate::platform::ipc::IpcListener>,
        control_guard: Option<control::ControlSocketGuard>,
        startup_session: StartupSession,
    ) -> Self {
        // First, while the state directory still shows whether rozi ran here before.
        let startup = ops::release_notes::record_startup(config.updates.release_notes);
        // Only news is worth the automatic showing: a release without notes of its own still shows
        // the ones before it, but not again to someone who already ran them.
        let release_notes = ops::release_notes::embedded(startup.last_ran.clone()).map(|notes| {
            let due = startup.notes_due && notes.has_news();
            (notes, due)
        });
        let welcome = ops::welcome::due_at_startup(startup.first_install);
        let sidebar_memory = ops::client_memory::load_docks().unwrap_or_else(|error| {
            startup_messages.push(format!("Could not read remembered sidebars: {error}"));
            None
        });
        let agent_picker_filter = ops::client_memory::load_agent_filter().unwrap_or_else(|error| {
            startup_messages.push(format!("Could not read the Agents filter: {error}"));
            state::AgentPickerFilter::default()
        });
        Self {
            config,
            desktop_font_families: None,
            initial_window_target: None,
            desktop_window: None,
            drop_placement: None,
            startup_profile,
            startup_cwd: None,
            startup_messages,
            control_listener,
            desktop_listener: None,
            control_guard,
            startup_session,
            sidebar_memory,
            agent_picker_filter,
            watch_hangup: true,
            startup_tasks: true,
            window_lifetime: Default::default(),
            update_checks: true,
            release_notes,
            welcome,
            event_hub: events::EventHub::default(),
            devtools_metrics_ticking: Cell::new(false),
            handover: state::HandoverSlot::default(),
            finds_binaries: true,
            #[cfg(test)]
            test_session_client: None,
        }
    }

    fn with_handover(mut self, handover: state::HandoverSlot) -> Self {
        self.handover = handover;
        self
    }

    /// Queue a frontend warning for the first frame.
    pub fn with_startup_warning(mut self, message: impl Into<String>) -> Self {
        self.startup_messages.push(message.into());
        self
    }

    /// Provide the desktop renderer's refreshed list of installed monospace families.
    pub fn with_desktop_font_families(
        mut self,
        families: impl Fn() -> Vec<String> + 'static,
    ) -> Self {
        self.desktop_font_families = Some(Rc::new(families));
        self
    }

    /// Build a secondary OS window hosted inside the same `rozi-desktop` process.
    pub(crate) fn secondary_desktop_window(
        config: Config,
        desktop_font_families: Option<Rc<dyn Fn() -> Vec<String>>>,
        start: SecondaryWindowStart,
    ) -> Self {
        let desktop_window = match &start {
            SecondaryWindowStart::Attach { request, .. } => request.window,
            SecondaryWindowStart::Picker { .. } => None,
        };
        let (startup_session, initial_window_target) = match start {
            SecondaryWindowStart::Attach {
                request,
                initial_target,
            } => (
                StartupSession::Attach {
                    request,
                    auto_created: false,
                },
                initial_target,
            ),
            SecondaryWindowStart::Picker { last_session } => (
                StartupSession::Picker {
                    remote: None,
                    last_session,
                },
                None,
            ),
        };
        let mut root = Self::new(config, None, Vec::new(), None, None, startup_session);
        root.desktop_font_families = desktop_font_families;
        root.initial_window_target = initial_window_target;
        root.desktop_window = desktop_window;
        root.watch_hangup = false;
        root.update_checks = false;
        root.welcome = false;
        root.release_notes = None;
        root
    }

    fn with_startup_cwd(mut self, cwd: Option<StartupCwd>) -> Self {
        self.startup_cwd = cwd;
        self
    }

    pub(crate) fn configured_for_test(
        config: Config,
        listener: crate::platform::ipc::IpcListener,
        guard: control::ControlSocketGuard,
    ) -> Self {
        let mut app = Self::new(
            config,
            None,
            Vec::new(),
            Some(listener),
            Some(guard),
            StartupSession::Attach {
                request: state::AttachRequest::new(
                    crate::session::naming::ephemeral_session_name(),
                    state::AttachMode::Join,
                ),
                auto_created: true,
            },
        );
        app.update_checks = false;
        app.finds_binaries = false;
        app.welcome = false;
        app
    }

    pub(crate) fn configured_for_test_without_control(config: Config) -> Self {
        let mut app = Self::new(
            config,
            None,
            Vec::new(),
            None,
            None,
            StartupSession::Attach {
                request: state::AttachRequest::new(
                    crate::session::naming::ephemeral_session_name(),
                    state::AttachMode::Join,
                ),
                auto_created: true,
            },
        );
        app.update_checks = false;
        app.finds_binaries = false;
        app.welcome = false;
        app.watch_hangup = false;
        app
    }

    fn prepare_session_start(&mut self, ctx: &mut Context<Self>) -> SessionStart {
        let (request, auto_created) = match self.startup_session.clone() {
            StartupSession::Attach {
                request,
                auto_created,
            } => (request, auto_created),
            StartupSession::RemoteLast { target, name } => {
                let seed = std::mem::take(ctx.state.current_mut());
                ctx.state.launcher_seed = Some(seed);
                let epoch = ops::session::open_startup_session_picker_on(
                    ctx,
                    target.clone(),
                    Some(name.clone()),
                );
                ctx.state.remote.startup_resume = Some((target, name));
                return SessionStart::Picker { epoch };
            }
            StartupSession::Resume { handoff } => {
                // Sessionless until the first session comes back, as a startup picker leaves it.
                let seed = std::mem::take(ctx.state.current_mut());
                ctx.state.launcher_seed = Some(seed);
                ops::relaunch::begin_restore(ctx, handoff);
                return SessionStart::Resume;
            }
            StartupSession::Picker {
                remote,
                last_session,
            } => {
                let seed = std::mem::take(ctx.state.current_mut());
                ctx.state.launcher_seed = Some(seed);
                return match remote {
                    Some(target) => {
                        let epoch = ops::session::open_startup_session_picker_on(
                            ctx,
                            target.clone(),
                            last_session.clone(),
                        );
                        // Under way from the first frame: a key pressed before the startup job
                        // runs must not start a shell on a host nobody has reached yet.
                        let connect_epoch =
                            ctx.state.remote.begin_connection(&target, last_session);
                        SessionStart::RemotePicker {
                            epoch,
                            target,
                            connect_epoch,
                        }
                    }
                    None => {
                        let epoch = ops::session::open_startup_session_picker(ctx, last_session);
                        SessionStart::Picker { epoch }
                    }
                };
            }
        };
        let epoch = ctx.state.runtime_epoch;
        ops::session::install_pending_attach(
            ctx.state.current_mut(),
            state::PendingSessionAttach::new(epoch, request.clone()),
        );
        ctx.state.current_mut().auto_created = auto_created;
        SessionStart::Attach { epoch, request }
    }
}

fn framework_focus_message(change: &FocusChanged) -> Option<Msg> {
    let new_pane = change.new.as_ref().and_then(|entry| {
        entry
            .keys()
            .find_map(|key| view::pane_id_from_window_key(key.as_ref()))
    });
    if let Some(id) = new_pane {
        return Some(Msg::FrameworkFocusEnteredPane(Some(id)));
    }

    let left_sidebar = change
        .old
        .as_ref()
        .is_some_and(|entry| entry.is_within_key(view::sidebar_region_key()))
        && !change
            .new
            .as_ref()
            .is_some_and(|entry| entry.is_within_key(view::sidebar_region_key()));
    left_sidebar.then_some(Msg::FrameworkFocusEnteredPane(None))
}

impl Component for AppRoot {
    type Message = Msg;
    type Properties = ();
    type State = State;

    fn create_state(&self, _props: &Self::Properties) -> Self::State {
        let default_theme = ThemePreset::ROZI.theme();
        let mut state = if let Some(startup) = self.startup_profile.clone() {
            State::from_profile(self.config.clone(), default_theme, startup.profile)
        } else {
            State::new(self.config.clone(), default_theme)
        };
        state.agent_picker_filter = self.agent_picker_filter;
        if let Some(remembered) = self.sidebar_memory {
            state
                .sidebar
                .initialize_visibility(state.config.sidebar.startup, Some(remembered));
            state
                .sidebar_slide
                .set(if state.sidebar.shown[0] { 1.0 } else { 0.0 });
        }
        if let Some(cwd) = &self.startup_cwd {
            match cwd.seed(&self.config) {
                Some((attachment, _)) => state.attachment = attachment,
                None => {
                    state.current_mut().workspaces[0].panes[0].identity.cwd =
                        Some(cwd.path.clone());
                }
            }
        }
        state
            .desktop_font_families
            .clone_from(&self.desktop_font_families);
        state.pending_initial_window_target = self.initial_window_target;
        state.desktop_window = self.desktop_window;
        state.placing_window = self.drop_placement.is_some();
        state.relaunch.handover = self.handover.clone();
        state.relaunch.finds_binaries = self.finds_binaries;
        state.control_socket_path = self
            .control_guard
            .as_ref()
            .map(|guard| guard.path().to_path_buf());
        state.update_checks_allowed = self.update_checks;
        if let Some((notes, due)) = self.release_notes.clone() {
            state.release_notes = Some(notes);
            state.release_notes_due = due;
        }
        state.welcome_due = self.welcome;
        if self.startup_tasks {
            state.agent_extension_hints_due = ops::agent_extension_hint::due_at_startup();
        }
        state.event_hub = self.event_hub.clone();
        state.current_mut().deferred_profile_seed =
            self.startup_profile.as_ref().and_then(|profile| {
                profile
                    .records_origin
                    .then(|| (profile.name.clone(), profile.path.clone()))
            });
        if self.startup_tasks && self.config.remote.reconnect_on_launch {
            state.remote.reconnect_hosts = crate::session::read_reconnect_hosts();
        }
        #[cfg(test)]
        if let Some(client) = self.test_session_client.clone() {
            state.current_mut().session_client = Some(client);
            for workspace in &mut state.current_mut().workspaces {
                for pane in &mut workspace.panes {
                    pane.opening = false;
                    pane.terminal_active = true;
                }
            }
        }
        state
    }

    fn init(&mut self, ctx: &mut Context<Self>) -> Update {
        let name = ctx.state.config.theme.name.clone();
        let resolved = ops::theme::resolve_configured(ctx, &name);
        self.startup_messages.extend(resolved.warnings);
        ops::theme::apply_resolved_theme(ctx, resolved.theme);
        ops::theme::install_theme_watcher(ctx, resolved.watch_path.as_deref());

        ctx.set_scroll_wheel_multiplier(ctx.state.config.input.scroll_multiplier);
        ctx.set_pointer_mode(ctx.state.config.cursor.pointer.runtime());
        crate::update::sync_modifier_key_reporting(ctx);
        if ctx.state.config.input.frontend != crate::config::InputFrontend::Terminal {
            // The host creates every window with the launch opacity. The opener may
            // have changed it in Settings or reloaded its config since then.
            ops::config::sync_desktop_background_opacity(ctx);
            ctx.clipboard()
                .on_mouse_copy(Some(ctx.link().callback(Msg::MouseCopyFinished)));
        }
        sync_cursor_trail(ctx);
        ctx.state.terminal_presentation_subscription =
            Some(ctx.observe_terminal_presentations(ctx.link().callback(Msg::TerminalPresented)));
        commands::sync(ctx);
        ops::config::sync_desktop_font(ctx);

        let messages = std::mem::take(&mut self.startup_messages);
        if !messages.is_empty() {
            crate::pane::pty_events::notify_error(ctx, "Startup warning", messages.join("\n"));
        }
        if !ctx.state.remote.reconnect_hosts.is_empty() {
            ops::session::seed_host_registry(ctx);
            let targets = ctx.state.remote.reconnect_hosts.clone();
            for target in targets {
                if let Some(host) = ctx.state.remote.hosts.get_mut(&target) {
                    host.probe = state::HostProbe::InFlight;
                }
            }
        }
        let start = self.prepare_session_start(ctx);
        ops::release_notes::show_if_due(ctx);
        commands::sync_if_needed(ctx);
        // Set here, not through `App::title`, so the first frame already carries the configured
        // title rather than a placeholder the first update replaces.
        crate::update::host_title::sync(ctx);
        ops::theme::sync_app_theme(ctx);
        // Register for drops before the first drag can arrive, rather than on the first update.
        ops::drag_and_drop::sync(ctx);
        let tasks = StartupTasks {
            enabled: self.startup_tasks,
            window: std::sync::Arc::downgrade(&self.window_lifetime),
            update_check_interval: self
                .startup_tasks
                .then(|| ctx.state.arm_update_check())
                .flatten(),
            count_usage: ctx.state.usage_count_enabled(),
            watch_hangup: self.watch_hangup,
            control_listener: self.control_listener.take(),
            desktop_listener: self.desktop_listener.take(),
            event_hub: self.event_hub.clone(),
            start,
            remote_config: self.config.remote.clone(),
            theme_tick: ctx.state.theme_watcher.is_some(),
            workbar_tick: ctx.state.config.workbar.has_clock(),
        };
        let startup = Update::command_only(ctx.link().command(move |link| tasks.run(link)));
        let Some((placement, title)) = self.drop_placement.take() else {
            return startup;
        };
        // The new surface has its own cell metrics. A tiling compositor may
        // discard its requested size before switching it to floating.
        let size = ctx.cell_size().map(|cell| {
            let (cols, rows) = ctx.state.config.desktop_window_size.unwrap_or((100, 32));
            let [x, y] = ctx.state.config.desktop_window_padding;
            [
                u32::from(cols) * cell.width + 2 * u32::from(x),
                u32::from(rows) * cell.height + 2 * u32::from(y),
            ]
        });
        startup.merge(Update::command_only(ctx.link().command(move |link| {
            placement.place(size);
            link.send(Msg::WindowPlaced(title));
        })))
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut Context<Self>) -> Update {
        update::handle_msg(self, msg, ctx)
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        let (handled, mut update) = routing::handle_key_routing(ctx, key, None);
        ctx.state.sync_jump_history();
        if ops::theme::apply_terminal_palette_to_state(&mut ctx.state) {
            update = update.merge(Update::full());
        }
        crate::view::animation::sync_workspace_slide(ctx);
        commands::sync_if_needed(ctx);
        crate::update::sync_modifier_key_reporting(ctx);
        crate::update::host_title::sync(ctx);
        ops::theme::sync_app_theme(ctx);
        // Key routing can mutate the layout without going through `handle_msg` (prefix-mode window
        // management), so schedule the same commit chokepoint here to publish those changes.
        crate::ops::session::schedule_layout_commit(ctx);
        #[cfg(all(unix, feature = "native-pane"))]
        {
            update = update.merge(crate::ops::native_panes::sync(ctx));
        }
        if handled {
            KeyUpdate::handled(update)
        } else {
            KeyUpdate::unhandled(update)
        }
    }

    fn on_modifiers_changed(&mut self, modifiers: KeyMods, ctx: &mut Context<Self>) -> Update {
        let mut changed = ctx.state.sidebar.ctrl_held != modifiers.ctrl
            && crate::update::sidebar::ctrl_preview_active(&ctx.state);
        ctx.state.sidebar.ctrl_held = modifiers.ctrl;
        let input = &ctx.state.config.input;
        let shift_select = input.frontend != crate::config::InputFrontend::Terminal
            && modifiers.shift
            && !input.modifier.is_held(modifiers);
        changed |= ctx.state.shift_select != shift_select;
        ctx.state.shift_select = shift_select;
        if ctx.state.shift_move_repeat && !modifiers.shift {
            ctx.state.shift_move_repeat = false;
            crate::update::sync_modifier_key_reporting(ctx);
            changed = true;
        }
        if let Some(keybindings) = ctx.state.keybindings.as_mut()
            && keybindings.is_capturing()
            && keybindings.held_modifiers != modifiers
        {
            keybindings.held_modifiers = modifiers;
            changed = true;
        }
        if changed {
            Update::full()
        } else {
            Update::none()
        }
    }

    fn on_viewport_changed(&mut self, _viewport: Rect, ctx: &mut Context<Self>) -> Update {
        #[cfg(all(unix, feature = "native-pane"))]
        let update = crate::ops::native_panes::sync(ctx);
        #[cfg(not(all(unix, feature = "native-pane")))]
        let update = Update::none();
        crate::view::animation::sync_workspace_slide(ctx);
        update.merge(ops::pick::sync_preview(ctx))
    }

    fn on_close_requested(&mut self, ctx: &mut Context<Self>) -> Update {
        ops::window_registry::forget(ctx);
        ops::exit::detach_window(ctx)
    }

    fn on_window_focus_changed(&mut self, focused: bool, ctx: &mut Context<Self>) -> Update {
        ops::focus::window_focus_changed(ctx, focused)
    }

    fn on_host_drag_and_drop(
        &mut self,
        event: tui_lipan::dnd::HostEvent,
        ctx: &mut Context<Self>,
    ) -> Update {
        update::handle_msg(
            self,
            Msg::DragAndDrop(update::drag_and_drop::Msg::Host(event)),
            ctx,
        )
    }

    fn on_host_theme_changed(&mut self, ctx: &mut Context<Self>) -> Update {
        let update = ops::theme::host_terminal_colors_changed(ctx);
        ops::theme::sync_app_theme(ctx);
        update
    }

    fn on_unhandled_scroll(
        &mut self,
        event: tui_lipan::UnhandledScrollEvent,
        ctx: &mut Context<Self>,
    ) -> Update {
        if event.delta_x.abs() <= 1e-4
            || ctx.state.has_modal_overlay()
            || ctx.state.scratch_visible
            || ctx.state.moving_pane.is_some()
            || ctx.state.resizing_pane.is_some()
            || ctx.state.split_drag.is_some()
            || ctx.state.current().workspaces.is_empty()
        {
            return Update::none();
        }
        let boxes = crate::view::workspace_page_boxes(&ctx.state, ctx.viewport());
        let top_gap = ctx.state.workspace_top_gap();
        let tile_gap = ctx.state.tile_gap();
        let ws = ctx.state.active_workspace_ref();
        if ws.layout_kind != crate::layout::model::LayoutKind::Scrollable
            || ws.panes.iter().any(|pane| pane.fullscreen && !pane.closing)
        {
            return Update::none();
        }
        let Some((anchor_scroll, lo, hi)) = crate::layout::workspace_scrollable_scroll_state(
            ws,
            boxes.bounds,
            Some(boxes.local_bounds),
            top_gap,
            tile_gap,
        ) else {
            return Update::none();
        };
        let current = ws.scrollable_pan_offset.unwrap_or(anchor_scroll);
        let next = (current - event.delta_x).clamp(lo, hi);
        if (next - current).abs() <= 1e-4 {
            return Update::none();
        }
        ctx.state.active_workspace_mut().scrollable_pan_offset = Some(next);
        ctx.state.animation = crate::layout::anim::GeometryAnimation::None;
        Update::full()
    }

    fn on_focus_changed(&mut self, change: &FocusChanged, ctx: &mut Context<Self>) -> Update {
        // The jump trigger includes changes of focus. Initial focus and a keyed widget
        // moving under a different parent must leave the next real jump alone.
        if ctx.state.config.animations.cursor_trail.mode
            == crate::layout::anim::CursorTrailMode::JumpsOnly
            && ctx.cursor_trail().is_some()
            && let Some(old) = &change.old
            && let Some(new) = &change.new
            && (old.key.is_none() || old.key != new.key)
        {
            ctx.skip_cursor_trail();
        }
        if let Some(msg) = framework_focus_message(change) {
            ctx.link().send(msg);
        }
        Update::none()
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        // The first tick publishes the App tab's rows, then republishes them on a timer.
        if ctx.devtools_visible() && !self.devtools_metrics_ticking.replace(true) {
            ctx.link().send(Msg::DevtoolsMetricsTick);
        }
        view::render(ctx)
    }
}

pub(crate) fn schedule_theme_tick(link: &tui_lipan::Link<crate::Msg>) -> Command {
    link.command_after(Duration::from_millis(150), move |link: CommandLink<Msg>| {
        link.send(Msg::ThemeTick);
    })
}

/// Low-frequency repaint so a configured clock segment advances. Only scheduled while a clock
/// segment is present, so an idle app with the default workbar never wakes for this.
pub(crate) fn schedule_workbar_tick(ctx: &Context<AppRoot>) -> Command {
    ctx.link()
        .command_after(until_next_second(ctx), move |link: CommandLink<Msg>| {
            link.send(Msg::WorkbarTick);
        })
}

/// Low-frequency repaint so the Agents sidebar's elapsed-time column advances. Only scheduled
/// while that column is actually on screen, so a hidden sidebar or a screen of idle agents never
/// wakes the app for this.
pub(crate) fn schedule_agent_tick(ctx: &Context<AppRoot>) -> Command {
    ctx.link()
        .command_after(until_next_second(ctx), move |link: CommandLink<Msg>| {
            link.send(Msg::AgentTick);
        })
}

/// How long past the boundary a once-a-second tick lands, so a timer that fires a hair early still
/// reads the new second.
const SECOND_TICK_MARGIN: Duration = Duration::from_millis(5);

/// How far the real wall clock may run ahead of the runtime clock's account of it before the
/// anchor is retaken. Suspend and a forward clock step both land here.
const WALL_RESYNC_THRESHOLD: Duration = Duration::from_millis(250);

/// A wall-clock reading paired with the runtime clock at the same moment, so later wall times can
/// be read off the runtime clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WallAnchor {
    runtime: Duration,
    wall: Duration,
}

/// The delay from now to just past the next wall-clock second.
///
/// A fixed one-second re-arm drifts by the handling latency every lap, so a seconds display would
/// lag the real second by a wandering fraction and then skip one when the phase wraps. Aiming each
/// lap at the boundary keeps every tick on the second, and every surface that counts seconds steps
/// together.
///
/// The wall time comes from the runtime clock through [`WallAnchor`], because `Command::after`
/// waits on that clock: under a controlled clock the real wall clock stands still while the
/// runtime advances, and reading it directly would re-arm at the same short delay many times in
/// one advanced second.
fn until_next_second(ctx: &Context<AppRoot>) -> Duration {
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let (anchor, now) = runtime_wall_time(ctx.state.wall_anchor.get(), ctx.elapsed(), wall);
    ctx.state.wall_anchor.set(Some(anchor));
    delay_to_next_second(now.subsec_nanos())
}

/// The wall time the runtime clock implies, and the anchor to keep. The anchor is retaken only
/// when the real wall clock has run ahead, so a controlled clock, whose wall clock always lags,
/// keeps its first anchor and stays deterministic.
fn runtime_wall_time(
    anchor: Option<WallAnchor>,
    runtime: Duration,
    wall: Duration,
) -> (WallAnchor, Duration) {
    let fresh = WallAnchor { runtime, wall };
    let Some(anchor) = anchor else {
        return (fresh, wall);
    };
    let implied = anchor.wall + runtime.saturating_sub(anchor.runtime);
    if wall > implied + WALL_RESYNC_THRESHOLD {
        (fresh, wall)
    } else {
        (anchor, implied)
    }
}

fn delay_to_next_second(subsec_nanos: u32) -> Duration {
    Duration::from_secs(1).saturating_sub(Duration::from_nanos(subsec_nanos.into()))
        + SECOND_TICK_MARGIN
}

pub(crate) fn check_for_update_and_reschedule(
    link: &tui_lipan::Link<crate::Msg>,
    interval: Duration,
    count_usage: bool,
) -> Command {
    link.command(move |link: CommandLink<Msg>| {
        startup::check_for_update(link, interval, count_usage)
    })
}

pub(crate) fn schedule_alert_pulse_tick(
    link: &tui_lipan::Link<crate::Msg>,
    half_period: Duration,
) -> Command {
    link.command_after(half_period, move |link: CommandLink<Msg>| {
        link.send(Msg::AlertPulseTick);
    })
}

#[cfg(test)]
mod tests {
    use crate::profiles::{PaneProfile, Profile, WorkspaceProfile};
    use tui_lipan::host::{HostEvent, HostProfile, HostedApp, PixelSize, PresentOutcome};

    fn with_test_workspaces(mut root: AppRoot) -> AppRoot {
        root.startup_profile = Some(super::startup::StartupProfile {
            profile: Profile {
                workspaces: vec![
                    WorkspaceProfile {
                        index: 0,
                        name: Some("Build".into()),
                        focused_pane: Some(1),
                        panes: vec![
                            PaneProfile {
                                id: 1,
                                title: Some("Shell".into()),
                                ..Default::default()
                            },
                            PaneProfile {
                                id: 2,
                                title: Some("Editor".into()),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    },
                    WorkspaceProfile {
                        index: 1,
                        name: Some("Logs".into()),
                        focused_pane: Some(3),
                        panes: vec![PaneProfile {
                            id: 3,
                            title: Some("Logs".into()),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            name: "test".into(),
            path: std::path::PathBuf::new(),
            records_origin: false,
        });
        root
    }

    fn hosted_test_app(animations: bool, max_surfaces: usize) -> HostedApp<AppRoot> {
        hosted_test_app_with(animations, max_surfaces, |_| {})
    }

    fn hosted_test_app_with(
        animations: bool,
        max_surfaces: usize,
        configure: impl FnOnce(&mut crate::config::Config),
    ) -> HostedApp<AppRoot> {
        hosted_test_app_on((), animations, max_surfaces, configure)
    }

    fn hosted_test_app_on(
        services: impl tui_lipan::host::HostServices + 'static,
        animations: bool,
        max_surfaces: usize,
        configure: impl FnOnce(&mut crate::config::Config),
    ) -> HostedApp<AppRoot> {
        let config = tui_lipan::App::new()
            .key_dispatch_policy(tui_lipan::KeyDispatchPolicy::AppCommandsFirst)
            .terminal_key_policy(tui_lipan::TerminalKeyPolicy::AppCommandsThenTerminal);
        let mut root = AppRoot::default();
        root.config.animations.enabled = animations;
        configure(&mut root.config);
        let root = with_test_workspaces(root);
        let mut profile = HostProfile::new(
            120,
            35,
            PixelSize {
                width: 10,
                height: 20,
            },
        );
        profile.max_surfaces = max_surfaces;
        if animations {
            profile.clock = tui_lipan::ClockMode::Controlled;
        }
        HostedApp::new(config, root, (), profile, services).expect("mount rozi")
    }

    /// A window that only takes font sizes, and remembers each one it was given.
    struct FontSizes(std::rc::Rc<std::cell::RefCell<Vec<f32>>>);

    impl tui_lipan::host::HostServices for FontSizes {
        fn supports_window_font(&self) -> bool {
            true
        }

        fn set_window_font(
            &mut self,
            font: tui_lipan::host::WindowFont,
            reply: tui_lipan::host::Reply<Vec<String>>,
        ) {
            self.0.borrow_mut().push(font.points);
            reply.answer(Ok(Vec::new()));
        }
    }

    #[test]
    fn the_size_editor_previews_on_the_window_until_applied_or_dropped() {
        crate::test_support::on_large_stack(|| {
            let _guard = crate::test_support::lock_config_file();
            let sizes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let mut app = hosted_test_app_on(FontSizes(sizes.clone()), false, 1, |config| {
                config.input.frontend = crate::config::InputFrontend::Desktop;
                config.desktop_font.points = 12.0;
            });
            let key =
                |app: &mut HostedApp<AppRoot>, code| send_hosted_key(app, code, KeyMods::NONE);
            let text = |app: &mut HostedApp<AppRoot>, text: &str| {
                for ch in text.chars() {
                    send_hosted_key(app, KeyCode::Char(ch), KeyMods::NONE);
                }
            };
            let given = || std::mem::take(&mut *sizes.borrow_mut());
            assert_eq!(given(), [12.0], "a window starts at the configured size");

            send_hosted_key(&mut app, KeyCode::Char('+'), KeyMods::CTRL);
            assert_eq!(given(), [13.0]);

            send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
            key(&mut app, KeyCode::Char('p'));
            text(&mut app, "settings");
            key(&mut app, KeyCode::Enter);
            text(&mut app, "font size");
            key(&mut app, KeyCode::Enter);
            assert!(given().is_empty(), "opening the editor changes nothing");

            key(&mut app, KeyCode::Right);
            key(&mut app, KeyCode::Right);
            assert_eq!(given(), [13.5, 14.0]);
            key(&mut app, KeyCode::Esc);
            assert_eq!(given(), [13.0], "Esc puts the saved size back");

            key(&mut app, KeyCode::Enter);
            key(&mut app, KeyCode::Left);
            assert_eq!(given(), [12.5]);
            // Enter does not wait for typing to rest, and the saved file changes nothing more.
            text(&mut app, "18");
            key(&mut app, KeyCode::Enter);
            app.advance().expect("reload the saved config");
            assert_eq!(given(), [18.0]);
            assert_eq!(
                crate::config::load_config().config.desktop_font.points,
                18.0
            );
        });
    }

    fn present_hosted_frame(app: &mut HostedApp<AppRoot>) {
        if let Some(frame) = app.frame().expect("draw hosted frame") {
            let generation = frame.generation;
            app.presented(generation, PresentOutcome::Presented);
        }
    }

    fn send_hosted_key(app: &mut HostedApp<AppRoot>, code: KeyCode, mods: KeyMods) {
        app.dispatch(HostEvent::Key(KeyEvent::new(code, mods)));
        app.advance().expect("handle key");
        present_hosted_frame(app);
    }

    #[test]
    fn hosted_workspaces_copy_mode_and_dialogs_are_accessible() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            use tui_lipan::automation::{SemanticLive, SemanticRole, SemanticTextPosition};
            use tui_lipan::host::{HostSemanticAction, HostSemanticActionKind};

            let mut hosted = hosted_test_app(false, 1);
            let audit = |app: &mut HostedApp<AppRoot>| {
                let report = app.semantics().audit_accessibility();
                assert!(!report.has_errors(), "{report}");
            };
            audit(&mut hosted);
            let send = send_hosted_key;
            let prefix =
                |app: &mut HostedApp<AppRoot>| send(app, KeyCode::Char('b'), KeyMods::CTRL);
            let command = |app: &mut HostedApp<AppRoot>, ch| {
                prefix(app);
                send(app, KeyCode::Char(ch), KeyMods::NONE);
            };

            let tree = hosted.semantics();
            assert_eq!(
                tree.nodes()
                    .filter(|node| node.role == SemanticRole::Terminal)
                    .count(),
                2
            );
            assert!(tree.nodes().any(|node| node.role == SemanticRole::TabList
                && node.name.as_deref() == Some("Workspaces")));

            prefix(&mut hosted);
            assert!(
                hosted
                    .semantics()
                    .nodes()
                    .any(|node| node.name.as_deref() == Some("PREFIX")
                        && node.live == SemanticLive::Polite)
            );

            send(&mut hosted, KeyCode::Char('['), KeyMods::NONE);
            assert!(hosted.semantics().nodes().any(|node| {
                node.live == SemanticLive::Polite
                    && node
                        .name
                        .as_deref()
                        .is_some_and(|name| name.starts_with("Copy mode, line "))
            }));
            send(&mut hosted, KeyCode::Char('v'), KeyMods::NONE);
            audit(&mut hosted);
            assert!(hosted.semantics().nodes().any(|node| {
                node.role == SemanticRole::Terminal
                    && node
                        .text
                        .as_ref()
                        .is_some_and(|text| text.caret.is_some() && text.selection_anchor.is_some())
            }));
            let terminal_id = hosted
                .semantics()
                .nodes()
                .find(|node| {
                    node.role == SemanticRole::Terminal
                        && node
                            .name
                            .as_deref()
                            .is_some_and(|name| name.contains("copy mode"))
                })
                .expect("copy-mode terminal")
                .id;
            let select = |app: &mut HostedApp<AppRoot>, anchor_line, focus_line| {
                let tree = app.semantics();
                let text = tree.node(terminal_id).unwrap().text.as_ref().unwrap();
                let offset =
                    |line| text.flat_char_offset(SemanticTextPosition { line, character: 0 });
                app.dispatch(HostEvent::SemanticAction(HostSemanticAction::new(
                    terminal_id,
                    HostSemanticActionKind::SetTextSelection {
                        anchor: offset(anchor_line),
                        focus: offset(focus_line),
                    },
                )));
                app.advance().expect("apply host selection");
                present_hosted_frame(app);
                let tree = app.semantics();
                let text = tree.node(terminal_id).unwrap().text.as_ref().unwrap();
                (text.selection_anchor, text.caret)
            };
            let (anchor, caret) = select(&mut hosted, 3, 1);
            assert_eq!(anchor.expect("selection anchor").line, 2);
            assert_eq!(caret.expect("selection focus").line, 1);
            let (anchor, caret) = select(&mut hosted, 4, 4);
            assert_eq!(anchor, caret);
            assert_eq!(caret.expect("moved caret").line, 4);
            send(&mut hosted, KeyCode::Esc, KeyMods::NONE);

            command(&mut hosted, '/');
            audit(&mut hosted);
            assert!(hosted.semantics().nodes().any(|node| {
                node.role == SemanticRole::Dialog
                    && node
                        .name
                        .as_deref()
                        .is_some_and(|name| name.starts_with("Search scrollback"))
            }));
            send(&mut hosted, KeyCode::Esc, KeyMods::NONE);

            command(&mut hosted, 'p');
            audit(&mut hosted);
            assert!(
                hosted
                    .semantics()
                    .nodes()
                    .any(|node| node.role == SemanticRole::Dialog
                        && node.name.as_deref() == Some("Commands"))
            );
            send(&mut hosted, KeyCode::Esc, KeyMods::NONE);
            command(&mut hosted, '2');
            assert!(hosted.semantics().nodes().any(|node| {
                node.role == SemanticRole::Tab
                    && node.selected == Some(true)
                    && node
                        .name
                        .as_deref()
                        .is_some_and(|name| name.starts_with("2:"))
            }));
        });
    }

    #[test]
    fn hosted_fade_holds_a_picker_still_and_rise_lifts_it() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            use crate::layout::anim::PickerAnimationStyle;
            // Where the palette's surface sits on each frame of its entry.
            let entry = |style| {
                let mut app = hosted_test_app_with(true, 16, |config| {
                    config.animations.picker = style;
                });
                app.advance().expect("start");
                present_hosted_frame(&mut app);
                app.advance_clock(Duration::from_millis(600));
                app.advance().expect("settle startup");
                present_hosted_frame(&mut app);
                send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
                app.dispatch(HostEvent::Key(KeyEvent::new(
                    KeyCode::Char('p'),
                    KeyMods::NONE,
                )));
                let mut origins = Vec::new();
                for _ in 0..12 {
                    app.advance().expect("animate");
                    if let Some(frame) = app.frame().expect("draw") {
                        if let Some(palette) = frame
                            .surfaces
                            .iter()
                            .find(|surface| surface.backdrop.is_some())
                        {
                            origins.push(palette.origin.y);
                        }
                        let generation = frame.generation;
                        drop(frame);
                        app.presented(generation, PresentOutcome::Presented);
                    }
                    app.advance_clock(Duration::from_millis(20));
                }
                origins
            };
            let fade = entry(PickerAnimationStyle::Fade);
            assert!(fade.len() > 2, "the fade is drawn: {fade:?}");
            assert!(
                fade.windows(2).all(|pair| pair[0] == pair[1]),
                "fade stays put: {fade:?}"
            );
            let rise = entry(PickerAnimationStyle::Rise);
            assert!(
                rise[0] > *rise.last().unwrap(),
                "rise lifts into place: {rise:?}"
            );
            assert_eq!(rise.last(), fade.last(), "and lands where fade does");
        });
    }

    #[test]
    fn hosted_stacked_settings_picker_darkens_like_the_dialog_under_it() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            use tui_lipan::host::BackdropTransform;
            let mut app = hosted_test_app(false, 16);
            present_hosted_frame(&mut app);
            let type_text = |app: &mut HostedApp<AppRoot>, text: &str| {
                for ch in text.chars() {
                    send_hosted_key(app, KeyCode::Char(ch), KeyMods::NONE);
                }
                send_hosted_key(app, KeyCode::Enter, KeyMods::NONE);
            };
            send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
            send_hosted_key(&mut app, KeyCode::Char('p'), KeyMods::NONE);
            type_text(&mut app, "Settings");
            for ch in "titlebar layout".chars() {
                send_hosted_key(&mut app, KeyCode::Char(ch), KeyMods::NONE);
            }
            app.dispatch(HostEvent::Key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE)));
            app.advance().expect("open the choice");
            let frame = app.frame().expect("draw").expect("the choice opens");
            let backdrops: Vec<_> = frame
                .surfaces
                .iter()
                .filter_map(|surface| surface.backdrop.as_ref())
                .collect();
            assert_eq!(backdrops.len(), 2, "Settings and its picker each dim");
            for backdrop in backdrops {
                assert!(
                    matches!(backdrop, BackdropTransform::Dim(_)),
                    "a stacked picker must darken, not tint toward the backdrop: {backdrop:?}"
                );
            }
        });
    }

    #[cfg(feature = "native-pane")]
    #[test]
    fn desktop_effects_switch_the_open_dialog_and_workspace_together() {
        use tui_lipan::host::NativePrimitive;
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _guard = crate::test_support::lock_config_file();
            std::fs::write(
                crate::config::config_path(),
                "[animations]\nenabled = false\n",
            )
            .unwrap();
            let mut root = with_test_workspaces(AppRoot::default());
            let (client, _rx) = crate::session::client::SessionClient::test_channel();
            root.test_session_client = Some(client);
            root.config.input.frontend = config::InputFrontend::Desktop;
            root.config.animations.enabled = false;
            let mut profile = HostProfile::new(
                120,
                35,
                PixelSize {
                    width: 10,
                    height: 20,
                },
            );
            profile.max_surfaces = 16;
            profile.native_rendering = true;
            let mut app = HostedApp::new(tui_lipan::App::new(), root, (), profile, ()).unwrap();
            send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
            send_hosted_key(&mut app, KeyCode::Char('p'), KeyMods::NONE);
            for ch in "settings\neffects".chars() {
                let key = if ch == '\n' {
                    KeyCode::Enter
                } else {
                    KeyCode::Char(ch)
                };
                send_hosted_key(&mut app, key, KeyMods::NONE);
            }

            // Effects toggles on Enter. The picker stays open across both saves.
            for full in [false, true] {
                app.dispatch(HostEvent::Key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE)));
                app.advance().expect("toggle desktop effects");
                let frame = app.frame().unwrap().expect("redraw Settings");
                assert_eq!(frame.surfaces.iter().any(|s| s.shadow.is_some()), full);
                for surface in &frame.surfaces {
                    assert!(surface.paragraphs.is_empty());
                    assert!(
                        surface
                            .primitives
                            .iter()
                            .all(|op| !matches!(op, NativePrimitive::Text { .. }))
                    );
                    assert_eq!(
                        !surface.primitives.is_empty(),
                        full,
                        "surface {:?}",
                        surface.id
                    );
                }
                let generation = frame.generation;
                app.presented(generation, PresentOutcome::Presented);
            }
        });
    }

    #[cfg(feature = "native-pane")]
    #[test]
    fn floating_title_caps_keep_their_tips_at_surface_corners() {
        use crate::pane::chrome::{
            PaneBorderMode,
            PaneTitlebarMode::{Bar, Integrated},
        };
        use tui_lipan::host::NativePrimitive;
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let custom = CapStyle::Custom {
                left: '◥',
                right: '◤',
            };
            for (title, cap, detached, border, rounded_clip) in [
                (Bar, CapStyle::Slant, true, true, false),
                (Bar, custom, false, true, false),
                (Bar, custom, true, false, false),
                (Bar, CapStyle::Round, true, true, true),
                (Bar, CapStyle::Padded, true, true, true),
                (Bar, CapStyle::Padded, false, true, true),
                (Integrated, CapStyle::Slant, false, false, false),
                (Integrated, CapStyle::Slant, false, true, true),
            ] {
                let mut root = with_test_workspaces(AppRoot::default());
                let (client, _rx) = crate::session::client::SessionClient::test_channel();
                root.test_session_client = Some(client);
                root.config.input.frontend = config::InputFrontend::Desktop;
                root.config.animations.enabled = false;
                let pane = &mut root.config.pane;
                pane.float_border_style = crate::state::PaneBorderStyle::Rounded;
                pane.detached_titlebar = detached;
                pane.titlebar = title;
                pane.title_style = cap;
                if !border {
                    pane.border_mode = PaneBorderMode::None;
                    pane.keep_special_borders = false;
                }
                root.startup_profile.as_mut().unwrap().profile.workspaces[0].panes[1].floating =
                    true;
                let mut profile = HostProfile::new(
                    120,
                    35,
                    PixelSize {
                        width: 10,
                        height: 20,
                    },
                );
                profile.max_surfaces = 16;
                profile.native_rendering = true;
                let mut app = HostedApp::new(tui_lipan::App::new(), root, (), profile, ()).unwrap();
                let frame = app.frame().unwrap().unwrap();
                let float = frame.surfaces.iter().find(|s| s.shadow.is_some()).unwrap();
                if title == Bar && cap == CapStyle::Padded {
                    // Only a joined bar extends its rounded fill into the frame below.
                    assert!(float.primitives.iter().any(|op| matches!(op,
                        NativePrimitive::Box { rect, radius, stroke: None, .. }
                            if rect.y == 0. && *radius > 0. && (rect.height == 20.) == detached
                    )));
                }
                assert_eq!(
                    float.corner_radius > 0.,
                    rounded_clip,
                    "{title:?} {cap:?}, border={border}"
                );
                assert_eq!(
                    float.primitives.iter().any(|op| matches!(op,
                        NativePrimitive::Box { stroke: Some(_), radius, .. } if *radius > 0.
                    )),
                    border,
                    "{cap:?}"
                );
            }
        });
    }

    #[test]
    fn desktop_pane_effects_keep_tiles_flat_and_choose_frames_per_pane() {
        use crate::config::{
            DesktopEffects::{Full, Plain},
            DesktopPaneEffects::*,
            InputFrontend,
        };
        use crate::pane::chrome::PaneTitlebarMode::{Bar, Integrated};
        use crate::state::PaneBorderStyle::{HeavyTripleDashed, Rounded};
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            for (effects, mode, title, border, native_float, round_bar) in [
                (Full, All, Bar, Rounded, true, true),
                (Full, All, Bar, Rounded, true, false),
                (Full, Floating, Bar, Rounded, true, true),
                (Full, Off, Bar, Rounded, false, true),
                (Plain, All, Bar, Rounded, false, true),
                (Full, All, Integrated, Rounded, true, true),
                (Full, All, Bar, HeavyTripleDashed, true, true),
                (Full, Off, Bar, HeavyTripleDashed, false, true),
                (Plain, All, Bar, HeavyTripleDashed, false, true),
            ] {
                let mut root = with_test_workspaces(AppRoot::default());
                let (client, _rx) = crate::session::client::SessionClient::test_channel();
                root.test_session_client = Some(client);
                root.config.input.frontend = InputFrontend::Desktop;
                root.config.animations.enabled = false;
                root.config.desktop_effects = effects;
                root.config.desktop_pane_effects = mode;
                root.config.desktop_rounded_workbar = round_bar;
                root.config.pane.titlebar = title;
                root.config.pane.border_style = border;
                if title == Integrated {
                    root.config.pane.title_style = CapStyle::Half;
                }
                let floating =
                    &mut root.startup_profile.as_mut().unwrap().profile.workspaces[0].panes[1];
                floating.floating = true;
                floating.rect = Some(crate::profiles::ProfileRect {
                    x: 25.,
                    y: 8.,
                    w: 40.,
                    h: 14.,
                });
                let mut profile = HostProfile::new(
                    120,
                    35,
                    PixelSize {
                        width: 10,
                        height: 20,
                    },
                );
                profile.max_surfaces = 32;
                #[cfg(feature = "native-pane")]
                {
                    profile.native_rendering = true;
                }
                let mut app = HostedApp::new(tui_lipan::App::new(), root, (), profile, ()).unwrap();
                let frame = app.frame().unwrap().unwrap();
                if border == HeavyTripleDashed {
                    // The TUI and desktop fallback retain the same dashed glyphs.
                    assert_eq!(frame.surfaces[0].cells.cell(0, 10).unwrap().symbol(), "┇");
                }
                let shadows = frame.surfaces.iter().filter(|s| s.shadow.is_some()).count();
                assert_eq!(
                    shadows,
                    usize::from(native_float),
                    "only the float casts a shadow in {effects:?} {mode:?}"
                );
                #[cfg(feature = "native-pane")]
                {
                    use tui_lipan::host::NativePrimitive;
                    if title == Integrated {
                        let float = frame.surfaces.iter().find(|s| s.shadow.is_some()).unwrap();
                        let cells = float.cells;
                        assert_eq!(cells.cell(1, 0).unwrap().symbol(), "▐");
                        assert_eq!(cells.cell(cells.width() - 2, 0).unwrap().symbol(), "▌");
                    }
                    // Workbar rounding and pane effects are independent within Full.
                    let workbar_inset =
                        frame.surfaces[0].primitives.iter().find_map(|op| match op {
                            NativePrimitive::Box {
                                rect,
                                radius,
                                stroke: None,
                                ..
                            } if rect.y == 0. && rect.height == 20. && *radius > 0. => Some(rect.x),
                            _ => None,
                        });
                    assert_eq!(workbar_inset, (round_bar && effects == Full).then_some(4.5));
                    // In a 10 px cell, the tile's stroke runs through x=5 and the float
                    // keeps its outline at the edge of its own surface.
                    let outline = |surface: &tui_lipan::host::Surface<'_>| {
                        surface.primitives.iter().find_map(|op| match op {
                            NativePrimitive::Box {
                                rect,
                                stroke: Some((_, width)),
                                ..
                            } => Some(rect.x + width / 2.0),
                            _ => None,
                        })
                    };
                    let native_tile = effects == Full && mode == All;
                    assert_eq!(
                        outline(&frame.surfaces[0]),
                        native_tile.then_some(5.0),
                        "{border:?} tile in {effects:?} {mode:?}"
                    );
                    assert_eq!(
                        frame.surfaces.iter().skip(1).find_map(outline),
                        native_float.then_some(0.5),
                        "float in {effects:?} {mode:?}"
                    );
                }
            }
        });
    }

    /// Rozi with two Spatial tiles, 40x15 cells each, in a window of 120x35 cells of 10x20 pixels.
    struct SpatialWindow {
        app: HostedApp<AppRoot>,
        /// Each tile's (left, top, width, height) in pixels, left to right, as last drawn.
        drawn: Vec<(i32, i32, i32, i32)>,
    }

    impl SpatialWindow {
        fn new(lefts: [i32; 2], animations: bool) -> Self {
            let mut root = AppRoot::default();
            root.config.input.modifier = crate::config::WmModifier::Alt;
            root.config.animations.enabled = animations;
            // Opening ends on a real timer, which this window's clock does not drive.
            root.config.animations.spawn = false;
            let mut root = with_test_workspaces(root);
            let build = &mut root.startup_profile.as_mut().unwrap().profile.workspaces[0];
            build.layout = crate::layout::model::LayoutKind::Spatial;
            for (pane, x) in build.panes.iter_mut().zip(lefts) {
                pane.place = Some(crate::layout::spatial::Place {
                    x,
                    y: 0,
                    cols: 40,
                    rows: 15,
                });
            }
            let cell = PixelSize {
                width: 10,
                height: 20,
            };
            let mut profile = HostProfile::new(120, 35, cell);
            profile.max_surfaces = 32;
            profile.clock = tui_lipan::ClockMode::Controlled;
            let app =
                HostedApp::new(tui_lipan::App::new(), root, (), profile, ()).expect("mount rozi");
            Self {
                app,
                drawn: Vec::new(),
            }
        }

        /// Advance by `after` milliseconds and return the tiles. An unchanged screen draws no
        /// frame and keeps the last one.
        fn tiles(&mut self, after: u64) -> Vec<(i32, i32, i32, i32)> {
            self.app.advance_clock(Duration::from_millis(after));
            self.app.advance().expect("advance");
            let Some(frame) = self.app.frame().expect("draw") else {
                return self.drawn.clone();
            };
            let floating = crate::view::animation::floating_pane_chrome()
                .shadow
                .expect("floating shadow");
            let mut rects: Vec<_> = frame
                .surfaces
                .iter()
                .skip(1)
                .filter(|surface| surface.shadow.is_some())
                .map(|surface| {
                    assert!(surface.corner_radius > 0.0);
                    assert!(surface.shadow.unwrap().opacity >= floating.opacity);
                    // A resized pane draws its right and bottom borders as strips of their own.
                    let (x, y) = (surface.origin.x, surface.origin.y);
                    let near = |other: &tui_lipan::host::PixelRect| {
                        (x..=x + surface.clip.width as i32).contains(&other.x)
                            && (y..=y + surface.clip.height as i32).contains(&other.y)
                    };
                    let (right, bottom) = frame.surfaces[1..]
                        .iter()
                        .map(|other| other.clip)
                        .filter(near)
                        .map(|other| (other.x + other.width as i32, other.y + other.height as i32))
                        .fold((x, y), |far, edge| (far.0.max(edge.0), far.1.max(edge.1)));
                    (x, y, right - x, bottom - y)
                })
                .collect();
            rects.sort_unstable();
            let generation = frame.generation;
            drop(frame);
            self.app.presented(generation, PresentOutcome::Presented);
            self.drawn.clone_from(&rects);
            rects
        }

        /// A pointer event at pixel `(x, y)`.
        fn point(&mut self, kind: tui_lipan::host::HostPointerKind, x: i32, y: i32, mods: KeyMods) {
            let mut pointer =
                tui_lipan::host::HostPointer::new(kind, (x / 10) as u16, (y / 20) as u16);
            pointer.sub_cell = Some(((x % 10) as u16, (y % 20) as u16));
            pointer.modifiers = mods;
            self.app.dispatch(HostEvent::Pointer(pointer));
        }
    }

    /// Spatial tiles look like floating panes on the desktop, and a slow pan, move or resize
    /// follows the pointer by the pixel instead of waiting for it to cross a cell.
    #[test]
    fn hosted_spatial_tiles_float_and_follow_the_pointer_by_the_pixel() {
        use tui_lipan::core::event::MouseButton;
        use tui_lipan::host::HostPointerKind;
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut app = SpatialWindow::new([0, 70], false);
            app.tiles(600);
            let rest = app.tiles(600);
            assert_eq!(rest.len(), 2, "both tiles float: {rest:?}");

            // Press, cross the drag threshold, then follow the pointer one pixel per event.
            let mut gesture =
                |button, (mut x, mut y): (i32, i32), mods, moved: &dyn Fn(i32) -> Vec<_>| {
                    app.point(HostPointerKind::Down(button), x, y, mods);
                    (x, y) = (x + 40, y + 40);
                    app.point(HostPointerKind::Drag(button), x, y, mods);
                    assert_eq!(app.tiles(16), moved(40));
                    for step in 41..=64 {
                        (x, y) = (x + 1, y + 1);
                        app.point(HostPointerKind::Drag(button), x, y, mods);
                        assert_eq!(app.tiles(16), moved(step), "step {step}");
                    }
                    app.point(HostPointerKind::Up(button), x, y, mods);
                    for _ in 0..20 {
                        app.tiles(16);
                    }
                    app.tiles(16)
                };
            let shifted = |rects: &[(i32, i32, i32, i32)], by: i32| -> Vec<_> {
                rects
                    .iter()
                    .map(|r| (r.0 + by, r.1 + by, r.2, r.3))
                    .collect()
            };
            let panned = gesture(MouseButton::Left, (500, 400), KeyMods::NONE, &|by| {
                shifted(&rest, by)
            });
            // 64 pixels are 6.4 columns and 3.2 rows: the canvas rests on whole cells.
            let on_grid: Vec<_> = rest
                .iter()
                .map(|r| (r.0 + 60, r.1 + 60, r.2, r.3))
                .collect();
            assert_eq!(panned, on_grid);

            let first = |moved: (i32, i32, i32, i32)| vec![moved, panned[1]];
            let (x, y, w, h) = panned[0];
            let dropped = gesture(MouseButton::Left, (x + 100, y + 100), KeyMods::ALT, &|by| {
                first((x + by, y + by, w, h))
            });
            assert_eq!(dropped, first((x + 60, y + 60, w, h)));

            let (x, y, w, h) = dropped[0];
            let corner = (x + w - 25, y + h - 45);
            let resized = gesture(MouseButton::Right, corner, KeyMods::ALT, &|by| {
                first((x, y, w + by, h + by))
            });
            assert_eq!(resized, first((x, y, w + 60, h + 60)));
        });
    }

    /// Resizing a tile that is partly off screen scrolls the canvas to it in one glide. The tile
    /// under the pointer must travel with the others instead of jumping ahead of them.
    #[test]
    fn hosted_spatial_resize_glides_the_whole_canvas_to_the_tile() {
        use tui_lipan::core::event::MouseButton;
        use tui_lipan::host::HostPointerKind;
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut app = SpatialWindow::new([50, 100], true);
            let settle = |app: &mut SpatialWindow| {
                for _ in 0..80 {
                    app.tiles(16);
                }
                app.tiles(16)
            };
            app.tiles(600);
            let rest = settle(&mut app);
            assert_eq!(rest.len(), 2, "{rest:?}");
            let gap = rest[1].0 - rest[0].0;
            assert_eq!(gap, 500);

            let right = MouseButton::Right;
            // In the visible left part of tile 2, so the drag holds its left edge.
            let (x, y) = (rest[1].0 + 60, rest[1].1 + 200);
            app.point(HostPointerKind::Down(right), x, y, KeyMods::ALT);
            app.point(HostPointerKind::Drag(right), x + 40, y, KeyMods::ALT);
            let mut path = vec![app.tiles(16)];
            for _ in 0..60 {
                path.push(app.tiles(16));
            }
            for tiles in &path {
                // The pointer took the left edge 40 pixels to the right.
                assert_eq!(tiles[1].0 - tiles[0].0, gap + 40, "{path:?}");
            }
            let lefts: Vec<_> = path.iter().map(|tiles| tiles[0].0).collect();
            assert!(lefts.is_sorted_by(|a, b| a >= b), "one way: {lefts:?}");
            let end = *lefts.last().unwrap();
            assert!(
                lefts.iter().any(|x| *x < rest[0].0 && *x > end),
                "a glide: {lefts:?}"
            );
            let shown = path.last().unwrap()[1];
            assert_eq!((shown.2, shown.0 + shown.2), (360, 1200), "fully on screen");
            app.point(HostPointerKind::Up(right), x + 40, y, KeyMods::ALT);
            assert_eq!(settle(&mut app), *path.last().unwrap());
        });
    }

    #[test]
    fn hosted_pane_geometry_uses_surfaces_only_when_the_host_supports_them() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let cell_width = 10;
            let tick = Duration::from_millis(24);

            for limit in [1, 8] {
                let mut app = hosted_test_app(true, limit);
                if let Some(frame) = app.frame().expect("draw initial layout") {
                    let generation = frame.generation;
                    assert_eq!(frame.surfaces.len(), 1);
                    app.presented(generation, PresentOutcome::Presented);
                }
                let toggle_fullscreen = |app: &mut HostedApp<AppRoot>| {
                    send_hosted_key(app, KeyCode::Char('b'), KeyMods::CTRL);
                    send_hosted_key(app, KeyCode::Char('f'), KeyMods::NONE);
                };
                toggle_fullscreen(&mut app);
                let mut saw_pane = false;
                let mut saw_fractional_clip = false;
                for _ in 0..24 {
                    app.advance_clock(tick);
                    app.advance().expect("advance pane motion");
                    if let Some(frame) = app.frame().expect("draw pane motion") {
                        saw_pane |= frame.surfaces.len() > 1;
                        saw_fractional_clip |= frame.surfaces.iter().skip(1).any(|surface| {
                            surface.clip.width % cell_width != 0 || surface.clip.height % 20 != 0
                        });
                        let generation = frame.generation;
                        app.presented(generation, PresentOutcome::Presented);
                    }
                }
                assert_eq!(saw_pane, limit > 1);
                assert_eq!(saw_fractional_clip, limit > 1);
                assert_eq!(
                    app.advance().expect("settled motion"),
                    tui_lipan::host::Wait::Idle
                );
            }
        });
    }

    use super::*;
    use std::path::PathBuf;
    use tui_lipan::CapStyle;
    use tui_lipan::{TestBackend, UiSnapshotOptions, UiWidgetKind};

    fn reconnect_root(enabled: bool) -> AppRoot {
        let mut root = AppRoot::default();
        root.config.remote.reconnect_on_launch = enabled;
        root.config.animations.enabled = false;
        root.config.session.picker_open_on = config::SessionPickerOpenOn::All;
        root.startup_tasks = true;
        root.update_checks = false;
        root.watch_hangup = false;
        root.startup_session = StartupSession::Picker {
            remote: None,
            last_session: None,
        };
        root
    }

    /// The first frame of `--remote` already belongs to a connection: `Enter` must not start a shell
    /// on a host nobody has reached, and a host that is not known yet has a row to carry a failure.
    #[test]
    fn a_remote_launch_is_connecting_from_the_first_frame() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _persist = crate::test_support::lock_persisted_state();
            let _restore = crate::test_support::empty_persisted_state();
            let target = crate::session::remote::RemoteTarget::Alias("launchbox".into());
            let mut root = reconnect_root(true);
            // The job would run ssh.
            root.startup_tasks = false;
            root.startup_session = StartupSession::Picker {
                remote: Some(target.clone()),
                last_session: None,
            };
            let mut backend = TestBackend::new(root);
            let probe = |backend: &TestBackend<AppRoot>| {
                let host = backend.state().remote.hosts.get(&target);
                host.expect("the host is listed").probe.clone()
            };
            assert_eq!(probe(&backend), state::HostProbe::InFlight);
            assert!(backend.state().remote.save_on_reach.contains(&target));
            backend.update_level(Msg::SessionPickerEphemeral).unwrap();
            let current = backend.state().current();
            assert!(current.pending_session_attach.is_none());

            let connection = backend.state().remote.connection(&target);
            let epoch = connection.expect("the launch connects").epoch;
            backend
                .update_level(Msg::Host(crate::msg::HostMsg::Answered {
                    epoch,
                    rows: Err("Permission denied".into()),
                }))
                .unwrap();
            assert!(probe(&backend).error().is_some());
        });
    }

    #[test]
    fn launch_reconnect_tabs_and_cached_rows_exist_on_the_first_frame_and_keep_their_position() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _persist = crate::test_support::lock_persisted_state();
            let _restore = crate::test_support::preserve_persisted_state();
            for target in crate::session::read_reconnect_hosts() {
                crate::session::forget_reconnect_host(&target).unwrap();
            }
            let target = crate::session::remote::RemoteTarget::Alias("launchbox".into());
            crate::session::add_reconnect_host(&target).unwrap();
            crate::session::record_host_sessions(
                &target,
                vec![crate::session::CachedHostSession {
                    name: "launch-work".into(),
                    origin: Default::default(),
                    ephemeral: false,
                    panes: 3,
                }],
            );
            for index in 0..11 {
                crate::session::record_recent_remote(&crate::session::remote::RemoteTarget::Alias(
                    format!("eviction-{index}"),
                ));
            }
            assert!(!crate::session::read_recent_remotes().contains(&target));
            let mut backend = TestBackend::new_with_viewport(
                reconnect_root(true),
                Rect {
                    x: 0,
                    y: 0,
                    w: 120,
                    h: 40,
                },
            );
            assert!(matches!(
                backend.state().remote.hosts.get(&target).unwrap().probe,
                state::HostProbe::InFlight
            ));
            let before = ops::session::session_picker_tabs(backend.state());
            assert!(
                before
                    .iter()
                    .any(|tab| tab.remote_target() == Some(&target))
            );
            let rendered = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(rendered.contains("launchbox"), "{rendered}");
            assert!(
                rendered.contains("launch-work") && rendered.contains("Last seen"),
                "{rendered}"
            );
            // Another window's disconnect affects future launches, not this client's snapshot.
            crate::session::forget_reconnect_host(&target).unwrap();
            assert!(backend.state().remote.reconnect_hosts.contains(&target));
            backend.state_mut().command_link = None;
            backend.state_mut().remote.monitors.push(
                crate::session::remote::monitor::Monitor::dormant(target.clone(), 55),
            );
            backend
                .update_level(Msg::HostMetadata {
                    target: target.clone(),
                    generation: 55,
                    rows: Ok(vec![crate::session::discovery::DiscoveredSession {
                        name: "launch-work".into(),
                        host: Some(target.display_label()),
                        remote_target: Some(target.clone()),
                        origin: Default::default(),
                        ephemeral: false,
                        status: crate::session::discovery::DiscoveredSessionStatus::Running {
                            terminal_engine: None,
                            panes: 3,
                            clients: 0,
                            has_layout: false,
                            effective_protocol: None,
                            rozi_version: None,
                        },
                    }]),
                    agents: Vec::new(),
                    projects: Vec::new(),
                })
                .unwrap();
            assert_eq!(ops::session::session_picker_tabs(backend.state()), before);
            assert!(
                !crate::session::read_reconnect_hosts().contains(&target),
                "background reach does not rewrite deliberate disconnect"
            );
        });
    }

    #[test]
    fn disabled_or_empty_launch_reconnect_never_seeds_inflight_hosts_and_preserves_the_file() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _persist = crate::test_support::lock_persisted_state();
            let _restore = crate::test_support::preserve_persisted_state();
            for target in crate::session::read_reconnect_hosts() {
                crate::session::forget_reconnect_host(&target).unwrap();
            }
            let empty = TestBackend::new(reconnect_root(true));
            assert!(empty.state().remote.reconnect_hosts.is_empty());
            assert!(empty.state().remote.monitors.is_empty());
            assert!(
                empty
                    .state()
                    .remote
                    .hosts
                    .iter()
                    .all(|host| !matches!(host.probe, state::HostProbe::InFlight))
            );
            let target = crate::session::remote::RemoteTarget::Alias("disabled-launchbox".into());
            crate::session::add_reconnect_host(&target).unwrap();
            let disabled = TestBackend::new(reconnect_root(false));
            assert!(disabled.state().remote.reconnect_hosts.is_empty());
            assert!(disabled.state().remote.monitors.is_empty());
            assert!(
                disabled
                    .state()
                    .remote
                    .hosts
                    .iter()
                    .all(|host| !matches!(host.probe, state::HostProbe::InFlight))
            );
            assert!(crate::session::read_reconnect_hosts().contains(&target));
            let mut no_tasks = reconnect_root(true);
            no_tasks.startup_tasks = false;
            assert!(
                TestBackend::new(no_tasks)
                    .state()
                    .remote
                    .reconnect_hosts
                    .is_empty()
            );
        });
    }

    #[test]
    fn global_remote_last_waits_for_a_live_snapshot_and_resumes_without_prompts_or_installation() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _persist = crate::test_support::lock_persisted_state();
            let _restore = crate::test_support::preserve_persisted_state();
            let target = crate::session::remote::RemoteTarget::Alias("resume-launchbox".into());
            crate::session::add_reconnect_host(&target).unwrap();
            for present in [false, true] {
                crate::session::record_host_sessions(
                    &target,
                    vec![crate::session::CachedHostSession {
                        name: "resume-work".into(),
                        origin: Default::default(),
                        ephemeral: false,
                        panes: 1,
                    }],
                );
                let mut root = reconnect_root(true);
                root.startup_session = StartupSession::RemoteLast {
                    target: target.clone(),
                    name: "resume-work".into(),
                };
                let mut backend = TestBackend::new(root);
                assert!(backend.state().current().pending_session_attach.is_none());
                assert_eq!(
                    backend
                        .state()
                        .session_picker
                        .as_ref()
                        .unwrap()
                        .tab
                        .remote_target(),
                    Some(&target)
                );
                assert!(
                    backend
                        .state()
                        .session_picker
                        .as_ref()
                        .unwrap()
                        .entries
                        .iter()
                        .any(|row| row.name == "resume-work")
                );
                backend.state_mut().command_link = None;
                backend.state_mut().remote.monitors.push(
                    crate::session::remote::monitor::Monitor::dormant(target.clone(), 85),
                );
                let rows = if present {
                    vec![crate::session::discovery::DiscoveredSession {
                        name: "resume-work".into(),
                        host: Some(target.display_label()),
                        remote_target: Some(target.clone()),
                        origin: Default::default(),
                        ephemeral: false,
                        status: crate::session::discovery::DiscoveredSessionStatus::Running {
                            terminal_engine: None,
                            panes: 1,
                            clients: 0,
                            has_layout: false,
                            effective_protocol: None,
                            rozi_version: None,
                        },
                    }]
                } else {
                    Vec::new()
                };
                backend
                    .update_level(Msg::HostMetadata {
                        target: target.clone(),
                        generation: 85,
                        rows: Ok(rows),
                        agents: Vec::new(),
                        projects: Vec::new(),
                    })
                    .unwrap();
                assert!(backend.state().remote.startup_resume.is_none());
                if present {
                    let request = &backend
                        .state()
                        .current()
                        .pending_session_attach
                        .as_ref()
                        .unwrap()
                        .request;
                    assert_eq!(request.name, "resume-work");
                    assert_eq!(
                        request.mode,
                        state::AttachMode::Join,
                        "this client never had the session, so this is a first attach"
                    );
                    assert_eq!(request.prompting, state::AttachPrompting::Forbidden);

                    // Landing is a new view, which is what seeds it rather than reconciling panes
                    // this client never had.
                    let revision = backend.state().session_view_revision;
                    let epoch = {
                        let (client, _outbound) =
                            crate::session::client::SessionClient::test_channel();
                        let pending = backend
                            .state_mut()
                            .current_mut()
                            .pending_session_attach
                            .as_mut()
                            .unwrap();
                        pending.client = Some(client);
                        pending.epoch
                    };
                    backend
                        .update_level(Msg::SessionAttached {
                            epoch,
                            session_instance: crate::session::protocol::SessionInstanceId::for_test(
                                "resume-work",
                            ),
                            session: "resume-work".into(),
                            client_id: 1,
                            panes: Vec::new(),
                            layout_rev: 0,
                            layout: None,
                            controller: Some(1),
                            clients: Vec::new(),
                            input_locked: false,
                            allow_takeover: false,
                            read_only: false,
                            origin: Default::default(),
                            handoff_claimed: None,
                        })
                        .unwrap();
                    assert_eq!(backend.state().session_view_revision, revision + 1);
                } else {
                    assert!(backend.state().current().pending_session_attach.is_none());
                    assert!(backend.state().show_session_picker);
                }
            }
        });
    }

    /// The monitor's snapshot can be out of date by the time the attach reaches the host. This
    /// client never held the session, so that is a failed attach and not a session lost.
    #[test]
    fn a_global_remote_last_that_vanishes_before_attaching_returns_to_sessions() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let _persist = crate::test_support::lock_persisted_state();
            let _restore = crate::test_support::preserve_persisted_state();
            let target = crate::session::remote::RemoteTarget::Alias("vanish-launchbox".into());
            crate::session::add_reconnect_host(&target).unwrap();
            let mut root = reconnect_root(true);
            root.startup_session = StartupSession::RemoteLast {
                target: target.clone(),
                name: "vanish-work".into(),
            };
            let mut backend = TestBackend::new(root);
            backend.state_mut().command_link = None;
            backend.state_mut().remote.monitors.push(
                crate::session::remote::monitor::Monitor::dormant(target.clone(), 86),
            );
            backend
                .update_level(Msg::HostMetadata {
                    target: target.clone(),
                    generation: 86,
                    rows: Ok(vec![crate::session::discovery::DiscoveredSession {
                        name: "vanish-work".into(),
                        host: Some(target.display_label()),
                        remote_target: Some(target.clone()),
                        origin: Default::default(),
                        ephemeral: false,
                        status: crate::session::discovery::DiscoveredSessionStatus::Running {
                            terminal_engine: None,
                            panes: 1,
                            clients: 0,
                            has_layout: false,
                            effective_protocol: None,
                            rozi_version: None,
                        },
                    }]),
                    agents: Vec::new(),
                    projects: Vec::new(),
                })
                .unwrap();
            let pending = backend
                .state()
                .current()
                .pending_session_attach
                .as_ref()
                .expect("the live snapshot starts the attach");
            assert!(!pending.request.is_reconnect());
            let epoch = pending.epoch;

            // Only an attachment this client already held can be lost.
            backend
                .update_level(Msg::SessionLost {
                    epoch,
                    message: "the original remote session is gone".into(),
                })
                .unwrap();
            assert!(backend.state().current().pending_session_attach.is_some());
            assert!(!backend.state().current().remote_session_lost);

            backend
                .update_level(Msg::SessionAttachFailed {
                    epoch,
                    message: "Session `vanish-work` is not running on the remote host".into(),
                })
                .unwrap();
            let state = backend.state();
            assert!(state.current().pending_session_attach.is_none());
            assert!(!state.current().remote_session_lost);
            assert!(state.is_launcher());
            assert_ne!(
                state.current().connection,
                state::ConnectionState::Unreachable,
                "the launcher is not an offline session"
            );
            assert!(state.show_session_picker);
        });
    }

    #[test]
    fn a_secondary_window_applies_the_current_opacity_on_mount() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut config = AppRoot::default().config;
            config.input.frontend = crate::config::InputFrontend::Desktop;
            config.desktop_background_opacity = 0.65;
            let mut root = AppRoot::secondary_desktop_window(
                config,
                None,
                SecondaryWindowStart::Picker { last_session: None },
            );
            root.startup_tasks = false;
            let backend = TestBackend::new(root);
            assert!(
                backend
                    .take_host_calls()
                    .iter()
                    .any(|call| matches!(call, tui_lipan::host::HostCall::BackgroundOpacity(0.65)))
            );
        });
    }

    #[test]
    fn the_first_frame_carries_the_configured_window_title() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut root = AppRoot::default();
            root.config.window_title = "devbox".into();
            assert_eq!(TestBackend::new(root).host_title(), Some("devbox"));

            let mut root = AppRoot::default();
            root.config.window_title.clear();
            assert_eq!(TestBackend::new(root).host_title(), None);
        });
    }

    #[test]
    fn second_ticks_land_just_past_the_next_wall_clock_second() {
        assert_eq!(
            delay_to_next_second(0),
            Duration::from_secs(1) + SECOND_TICK_MARGIN
        );
        assert_eq!(
            delay_to_next_second(700_000_000),
            Duration::from_millis(300) + SECOND_TICK_MARGIN
        );
        assert_eq!(
            delay_to_next_second(999_999_999),
            Duration::from_nanos(1) + SECOND_TICK_MARGIN
        );
    }

    /// The delays a tick chain re-arms with on a controlled runtime clock while the real wall clock
    /// stands at `phase` into a second, re-arming the way the tick handlers do.
    fn controlled_delays(phase: Duration, laps: usize) -> Vec<Duration> {
        let wall = Duration::from_secs(1_000) + phase;
        let mut anchor = None;
        let mut runtime = Duration::ZERO;
        (0..laps)
            .map(|_| {
                let (kept, now) = runtime_wall_time(anchor, runtime, wall);
                anchor = Some(kept);
                let delay = delay_to_next_second(now.subsec_nanos());
                runtime += delay;
                delay
            })
            .collect()
    }

    #[test]
    fn a_controlled_clock_ticks_once_per_second_whatever_the_wall_clock_phase() {
        for phase_ms in [0, 500, 990, 999] {
            let phase = Duration::from_millis(phase_ms);
            let delays = controlled_delays(phase, 10);
            assert_eq!(
                delays[0],
                delay_to_next_second(phase.subsec_nanos()),
                "real wall clock {phase_ms} ms into a second"
            );
            assert!(
                delays[1..]
                    .iter()
                    .all(|delay| *delay == Duration::from_secs(1)),
                "real wall clock {phase_ms} ms into a second: {delays:?}"
            );
        }
    }

    #[test]
    fn the_wall_anchor_is_retaken_only_when_the_wall_clock_runs_ahead() {
        let secs = Duration::from_secs;
        let (anchor, _) = runtime_wall_time(None, secs(10), secs(1_000));
        // The runtime advanced 5 s while the wall clock stood still, as under a controlled clock.
        let (kept, now) = runtime_wall_time(Some(anchor), secs(15), secs(1_000));
        assert_eq!((kept, now), (anchor, secs(1_005)));
        // The wall clock jumped an hour ahead of the runtime clock, as across a suspend.
        let (fresh, now) = runtime_wall_time(Some(anchor), secs(15), secs(4_600));
        assert_eq!(now, secs(4_600));
        assert_ne!(fresh, anchor);
    }

    fn client_with_memory(config: Config) -> AppRoot {
        AppRoot::new(
            config,
            None,
            Vec::new(),
            None,
            None,
            AppRoot::default().startup_session,
        )
    }

    #[test]
    fn agents_remembers_only_the_grouping_across_reopen_and_client_restart() {
        use crate::state::{AgentPickerFilter, AgentPickerTab};
        crate::test_support::on_deeper_stack(|| {
            let _persist = crate::test_support::lock_persisted_state();
            let _restore = crate::test_support::empty_persisted_state();
            let _docks = ops::client_memory::tests::MemoryFile::new();
            let open = Msg::RunAction(crate::input::Action::OpenAgentPicker);
            let mut client = TestBackend::new(AppRoot::default());
            client.state_mut().config.session.autosave = false;
            client.dispatch(open.clone()).unwrap();
            client.dispatch(Msg::AgentPickerCycleFilter).unwrap();
            client.dispatch(Msg::AgentPickerCycleFilter).unwrap();
            client.dispatch(Msg::AgentPickerTab(0)).unwrap();
            client
                .dispatch(Msg::AgentPickerQueryChanged("checkout".into()))
                .unwrap();
            client.dispatch(Msg::CloseAgentPicker).unwrap();
            client.dispatch(open).unwrap();
            let picker = client.state().agent_picker.as_ref().unwrap();
            assert_eq!(picker.tab, AgentPickerTab::All);
            assert!(picker.input.text().is_empty());
            assert_eq!(
                client.state().agent_picker_filter,
                AgentPickerFilter::Status
            );
            client.dispatch(Msg::Hangup).unwrap();

            // A second window that never changed its filter must not replace the first one's choice.
            let mut untouched = TestBackend::new(AppRoot::default());
            untouched.state_mut().config.session.autosave = false;
            untouched.dispatch(Msg::Hangup).unwrap();
            let restarted = client_with_memory(Config::default()).create_state(&());
            assert_eq!(restarted.agent_picker_filter, AgentPickerFilter::Status);
        });
    }

    #[test]
    fn client_startup_reads_dock_memory_once_and_startup_only_controls_showing_it() {
        crate::test_support::on_deeper_stack(|| {
            let _persist = crate::test_support::lock_persisted_state();
            let file = ops::client_memory::tests::MemoryFile::new();
            let mut config = Config::default();
            config
                .sidebar
                .layout
                .place("files", config::SidebarPosition::Right, 0);
            for startup in [false, true] {
                config.sidebar.startup = startup;
                for remembered in [[true, false], [false, true], [true, true]] {
                    ops::client_memory::save_docks(Some(remembered)).unwrap();
                    let client = client_with_memory(config.clone());
                    let mut state = client.create_state(&());
                    assert_eq!(
                        state.sidebar.shown,
                        if startup { remembered } else { [false, false] }
                    );
                    assert_eq!(state.sidebar.restore, remembered);
                    assert_eq!(
                        state.sidebar_slide.get(),
                        if startup && remembered[0] { 1.0 } else { 0.0 }
                    );
                    assert_eq!(
                        state.sidebar.right_slide.get(),
                        if startup && remembered[1] { 1.0 } else { 0.0 }
                    );
                    // Another client's exit is only observed by the next new client.
                    ops::client_memory::save_docks(Some([!remembered[0], true])).unwrap();
                    if !startup {
                        state.sidebar.show_restored();
                    }
                    assert_eq!(state.sidebar.shown, remembered);
                    let again = client.create_state(&());
                    assert_eq!(again.sidebar.restore, remembered);
                }
            }
            std::fs::remove_file(&file.path).unwrap();
            config.sidebar.startup = true;
            let first = client_with_memory(config.clone()).create_state(&());
            assert_eq!(first.sidebar.shown, [true, true]);
            ops::client_memory::save_docks(Some([true, false])).unwrap();
            let remembered = client_with_memory(config.clone()).create_state(&());
            assert_eq!(
                remembered.sidebar.shown,
                [true, false],
                "local memory overrides the startup default"
            );
            std::fs::write(&file.path, "broken memory").unwrap();
            let client = client_with_memory(config);
            assert!(
                client
                    .startup_messages
                    .iter()
                    .any(|message| message.contains("remembered sidebars"))
            );
            assert_eq!(client.create_state(&()).sidebar.shown, [true, true]);
        });
    }

    #[test]
    fn requested_startup_picker_opens_even_without_candidates() {
        crate::test_support::on_large_stack(|| {
            let root = AppRoot {
                startup_session: StartupSession::Picker {
                    remote: None,
                    last_session: None,
                },
                ..Default::default()
            };

            let backend = TestBackend::new(root);

            assert!(backend.state().show_session_picker);
            assert!(backend.state().is_launcher());
            assert!(backend.state().current().pending_session_attach.is_none());
        });
    }

    #[test]
    fn profile_picker_hints_reflow_without_splitting_pills() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 52,
                h: 18,
            });
            let mut picker =
                crate::state::ProfilePickerState::new(vec![crate::config::ProfileEntry {
                    name: "rust-dev".to_string(),
                    path: PathBuf::from("rust-dev.toml"),
                }]);
            picker.running.insert(
                "rust-dev".to_string(),
                crate::session::discovery::DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes: 2,
                    clients: 1,
                    has_layout: true,
                    effective_protocol: None,
                    rozi_version: None,
                },
            );
            backend.state_mut().config.profile.default = Some("rust-dev".to_string());
            backend.state_mut().current_mut().session_attached = true;
            backend.state_mut().profile_picker = Some(picker);
            backend.state_mut().show_profile_picker = true;
            backend.render();

            let lines = backend.capture_frame().to_fixed_grid_lines();
            assert!(lines.iter().any(|line| line.contains("attach Enter")));
            assert!(lines.iter().any(|line| line.contains("launch as Ctrl+O")));
            assert!(lines.iter().any(|line| line.contains("default Ctrl+F")));
            assert!(lines.iter().any(|line| line.contains("replace Ctrl+R")));
            assert!(lines.iter().any(|line| line.contains("○ rust-dev")));
            assert!(lines.iter().any(|line| line.contains("Default · Running")));
            assert!(lines.iter().any(|line| line.contains("new Ctrl+N")));

            let mut background = crate::state::Attachment::new();
            background.session_name = Some("rust-dev".into());
            background.session_attached = true;
            background.connection = crate::state::ConnectionState::Connected;
            backend.state_mut().background.insert(1, background);
            backend.render();
            let lines = backend.capture_frame().to_fixed_grid_lines();
            assert!(lines.iter().any(|line| line.contains("◐ rust-dev")));
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("Default · Background"))
            );
            // Enter says what it does to the session the row describes.
            assert!(lines.iter().any(|line| line.contains("switch Enter")));

            backend
                .state_mut()
                .background
                .get_mut(&1)
                .unwrap()
                .connection = crate::state::ConnectionState::Disconnected;
            backend.render();
            let lines = backend.capture_frame().to_fixed_grid_lines();
            // A held session that lost its connection reads as the Sessions picker reads it,
            // not as one this client does not hold.
            assert!(lines.iter().any(|line| line.contains("× rust-dev")));
            assert!(lines.iter().any(|line| line.contains("Default · Offline")));
            assert!(lines.iter().any(|line| line.contains("connect Enter")));

            backend.state_mut().background.clear();
            backend
                .state_mut()
                .profile_picker
                .as_mut()
                .unwrap()
                .running
                .insert(
                    "rust-dev".to_string(),
                    crate::session::discovery::DiscoveredSessionStatus::Restorable,
                );
            backend.render();
            let lines = backend.capture_frame().to_fixed_grid_lines();
            assert!(lines.iter().any(|line| line.contains("◌ rust-dev")));
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("Default · Restorable"))
            );
            assert!(lines.iter().any(|line| line.contains("restore Enter")));
        });
    }

    #[test]
    fn profile_picker_omits_replace_in_the_launcher() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 52,
                h: 18,
            });
            backend.state_mut().profile_picker = Some(crate::state::ProfilePickerState::new(vec![
                crate::config::ProfileEntry {
                    name: "rust-dev".to_string(),
                    path: PathBuf::from("rust-dev.toml"),
                },
            ]));
            backend.state_mut().show_profile_picker = true;
            assert!(!backend.state().current().session_attached);
            backend.render();

            let lines = backend.capture_frame().to_fixed_grid_lines();
            assert!(lines.iter().any(|line| line.contains("launch as Ctrl+O")));
            assert!(
                lines.iter().all(|line| !line.contains("replace")),
                "replace is not offered until a session is attached\n{}",
                lines.join("\n")
            );
        });
    }

    #[test]
    fn theme_picker_separates_groups_and_marks_signature_themes() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 60,
            });
            backend.state_mut().show_theme_picker = true;
            backend.render();

            let lines = backend.capture_frame().to_fixed_grid_lines();
            let rendered = lines.join("\n");
            assert!(rendered.contains("System"));
            assert!(rendered.contains("Dark"));
            assert!(rendered.contains("Light"));
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("Rozi") && line.contains("signature")),
                "{rendered}"
            );
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("Lipan") && line.contains("signature")),
                "{rendered}"
            );

            let row = |needle: &str| {
                let prefix = format!("│ {needle}");
                lines
                    .iter()
                    .position(|line| line.contains(&prefix))
                    .unwrap_or_else(|| panic!("missing {needle}: {rendered}"))
            };
            assert!(row("Dark") >= row("System") + 2, "{rendered}");
            assert!(row("Light") >= row("Zenburn") + 2, "{rendered}");
        });
    }

    #[test]
    fn selecting_theme_restores_focus_to_the_focused_pane() {
        crate::test_support::on_large_stack(|| {
            // Selecting a theme persists it; `test_support` has already pointed the writer at
            // this process's scratch root rather than the developer's own config.
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            let pane = &mut backend.state_mut().current_mut().workspaces[0].panes[0];
            pane.opening = false;
            pane.terminal_active = true;
            backend.render();
            backend.focus_next();

            let pane_key = crate::view::pane_terminal_key(1);
            assert_eq!(
                backend.focused_key().map(|key| key.as_ref()),
                Some(pane_key.as_str())
            );

            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenThemePicker))
                .expect("open theme picker");
            backend.dispatch(Msg::SelectTheme(0)).expect("select theme");

            assert_eq!(
                backend.focused_key().map(|key| key.as_ref()),
                Some(pane_key.as_str())
            );
        });
    }

    #[test]
    fn command_palette_modal_is_capped_to_sixty_five_percent_of_viewport() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 40,
            });
            backend.state_mut().show_palette = true;
            backend.render();

            let snapshot = backend.capture_ui_snapshot_with_options(&UiSnapshotOptions::default());
            let modal = snapshot
                .widgets
                .iter()
                .find(|widget| {
                    widget.kind == UiWidgetKind::Frame
                        && widget.title.as_deref() == Some("Commands")
                })
                .expect("commands modal frame");

            assert!(
                modal.rect.h <= 26,
                "commands modal height {} exceeded 65% of 40-row viewport\n{}",
                modal.rect.h,
                snapshot.to_markdown()
            );
        });
    }

    #[test]
    fn command_palette_empty_query_starts_with_new_pane() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 40,
            });
            backend.state_mut().show_palette = true;
            backend.render();

            let before = backend.state().current().workspaces[0].panes.len();
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .expect("activate first command");

            assert!(!backend.state().show_palette);
            let spawned = backend.state().focused_pane().expect("spawn takes focus");
            let panes = &backend.state().current().workspaces[0].panes;
            assert_eq!(panes.len(), before + 1);
            let pane = panes
                .iter()
                .find(|pane| pane.id == spawned)
                .expect("spawned pane");
            assert!(!pane.floating);
        });
    }

    #[test]
    fn holding_a_shortcut_runs_its_action_once() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let alt_enter = KeyEvent::new(KeyCode::Enter, KeyMods::ALT);
            let panes = |backend: &TestBackend<AppRoot>| {
                backend.state().current().workspaces[0].panes.len()
            };
            let before = panes(&backend);

            backend.send_key(alt_enter).expect("press");
            for _ in 0..3 {
                assert!(backend.send_key_repeat(alt_enter).expect("repeat"));
            }

            assert_eq!(panes(&backend), before + 1);
        });
    }

    #[test]
    fn holding_move_or_swap_keeps_sliding_a_floating_pane() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 40,
            });
            let alt_shift = KeyMods {
                shift: true,
                ..KeyMods::ALT
            };
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, alt_shift))
                .expect("open a floating pane");
            let focused = backend
                .state()
                .focused_pane()
                .expect("floating pane focused");
            let rect = |backend: &TestBackend<AppRoot>| {
                backend
                    .state()
                    .active_workspace_ref()
                    .panes
                    .iter()
                    .find(|pane| pane.id == focused && pane.floating)
                    .expect("floating pane")
                    .floating_rect
            };
            let move_right = KeyEvent::new(
                KeyCode::Right,
                KeyMods {
                    ctrl: true,
                    ..KeyMods::ALT
                },
            );
            let swap_down = KeyEvent::new(KeyCode::Char('j'), alt_shift);

            backend.send_key(move_right).expect("press move");
            let after_press = rect(&backend);
            backend.send_key_repeat(move_right).expect("repeat move");
            assert!(rect(&backend).x > after_press.x);

            backend.send_key(swap_down).expect("press swap");
            let after_press = rect(&backend);
            backend.send_key_repeat(swap_down).expect("repeat swap");
            assert!(rect(&backend).y > after_press.y);
        });
    }

    #[test]
    fn command_palette_lists_its_sections_in_order_with_extensions_and_custom_last() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 140,
            });
            let command = |id: &str, category: &str| crate::config::NamedCommand {
                id: id.to_string(),
                label: Some(format!("Probe {id}")),
                action: crate::config::UserCommandAction::Send("x".to_string()),
                category: category.to_string(),
                env: Vec::new(),
                default_key: None,
                hidden: false,
            };
            backend.state_mut().config.commands = vec![
                command("mine", "Custom"),
                // Titled like a built-in section, which it must not slip into.
                command("theirs", "Agents"),
            ];
            backend.state_mut().commands_dirty = true;
            backend
                .dispatch(Msg::RunAction(crate::input::Action::TogglePalette))
                .expect("open command palette");
            backend.render();

            let frame = backend.capture_frame().to_fixed_grid_lines();
            let rows: Vec<_> = frame
                .iter()
                .filter_map(|line| {
                    Some(line.trim().strip_prefix('│')?.trim_end_matches('│').trim())
                })
                .collect();
            let headings: Vec<_> = rows
                .iter()
                .enumerate()
                // A heading follows a blank line, or the rule under the search field.
                .filter(|(index, row)| {
                    *index > 0
                        && !row.is_empty()
                        && (rows[index - 1].is_empty() || rows[index - 1].starts_with('─'))
                })
                .map(|(_, row)| *row)
                .collect();
            assert_eq!(
                headings,
                [
                    "Panes",
                    "Workspaces",
                    "Text and scrollback",
                    "Sessions",
                    "Agents",
                    "Capture",
                    "Sidebar",
                    "App",
                    "Agents",
                    "Custom",
                ],
                "{}",
                frame.join("\n")
            );
            let last = |heading: &str| rows.iter().rposition(|row| *row == heading).unwrap();
            assert_eq!(rows[last("Agents") + 1], "Probe theirs");
            assert_eq!(rows[last("Custom") + 1], "Probe mine");
        });
    }

    #[test]
    fn command_palette_finds_commands_it_does_not_list() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 60,
            });
            backend
                .dispatch(Msg::RunAction(crate::input::Action::Spawn))
                .expect("second pane");
            backend.state_mut().current_mut().workspaces[2].name = Some("api".to_string());

            let open = |backend: &mut TestBackend<AppRoot>| {
                backend
                    .dispatch(Msg::RunAction(crate::input::Action::TogglePalette))
                    .expect("open command palette");
                backend.render();
            };
            let press = |backend: &mut TestBackend<AppRoot>, key: KeyCode| {
                backend
                    .send_key(KeyEvent::new(key, KeyMods::NONE))
                    .expect("key");
                backend.render();
            };
            let frame = |backend: &TestBackend<AppRoot>| {
                backend.capture_frame().to_fixed_grid_lines().join("\n")
            };
            // The first result, two lines under the search field.
            let first = |backend: &TestBackend<AppRoot>| {
                let frame = frame(backend);
                let mut lines = frame.lines().skip_while(|line| !line.contains("Commands"));
                lines.nth(3).unwrap_or_default().to_string()
            };

            // One key is enough to bring in the search-only rows, and Enter runs the first of
            // them, not what one key had matched in the browsable list.
            open(&mut backend);
            assert!(!frame(&backend).contains("Swap pane"));
            press(&mut backend, KeyCode::Char('m'));
            assert!(first(&backend).contains("Move pane"), "{}", frame(&backend));
            press(&mut backend, KeyCode::Enter);
            assert!(!backend.state().show_palette);
            assert_eq!(backend.state().mode, crate::state::Mode::Normal);
            assert!(!backend.state().has_modal_overlay());

            // Clearing the query goes back to browsing.
            open(&mut backend);
            for ch in "swap".chars() {
                press(&mut backend, KeyCode::Char(ch));
            }
            assert!(first(&backend).contains("Swap pane"), "{}", frame(&backend));
            for _ in 0..4 {
                press(&mut backend, KeyCode::Backspace);
            }
            assert!(!frame(&backend).contains("Swap pane"));
            press(&mut backend, KeyCode::Esc);

            // A workspace answers to its name, and going there comes before sending the pane.
            open(&mut backend);
            for ch in "api".chars() {
                press(&mut backend, KeyCode::Char(ch));
            }
            let row = first(&backend);
            assert!(
                row.contains("Switch to workspace 3:api"),
                "{}",
                frame(&backend)
            );
            let frame = frame(&backend);
            let mover = frame
                .lines()
                .find(|line| line.contains("Move pane to workspace 3:api"));
            assert!(
                mover.is_some_and(|line| line.contains("Shift+3")),
                "{frame}"
            );
            press(&mut backend, KeyCode::Enter);
            assert_eq!(backend.state().current().active_workspace, 2);
        });
    }

    #[test]
    fn command_palette_sidebar_query_selects_live_toggle_first() {
        crate::test_support::on_large_stack(|| {
            for initially_visible in [false, true] {
                let mut backend = TestBackend::new(AppRoot::default());
                backend.state_mut().config.animations.picker =
                    crate::layout::anim::PickerAnimationStyle::Off;
                backend.set_viewport(Rect {
                    x: 0,
                    y: 0,
                    w: 96,
                    h: 40,
                });
                if initially_visible {
                    backend
                        .dispatch(Msg::RunAction(crate::input::Action::ToggleSidebar))
                        .expect("show sidebar");
                }
                backend
                    .dispatch(Msg::RunAction(crate::input::Action::TogglePalette))
                    .expect("open command palette");
                backend.render();

                for ch in "sidebar".chars() {
                    backend
                        .send_key(KeyEvent::new(KeyCode::Char(ch), KeyMods::NONE))
                        .expect("type sidebar query");
                }
                backend.render();

                let rows: Vec<_> = backend
                    .capture_frame()
                    .to_fixed_grid_lines()
                    .into_iter()
                    .filter(|line| {
                        [
                            "Show sidebar",
                            "Hide sidebar",
                            "sidebar split",
                            "Focus sidebar",
                            "Next sidebar",
                            "Previous sidebar",
                        ]
                        .iter()
                        .any(|label| line.contains(label))
                    })
                    .collect();
                let expected = if initially_visible {
                    "Hide sidebar"
                } else {
                    "Show sidebar"
                };
                assert!(
                    rows.first().is_some_and(|row| row.contains(expected)),
                    "live toggle should be the first sidebar match: {rows:#?}"
                );

                backend
                    .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                    .expect("activate sidebar toggle");
                assert_eq!(backend.state().sidebar_shown(), !initially_visible);
                assert!(!backend.state().show_palette);
            }
        });
    }

    #[test]
    fn clearing_sidebar_query_restores_initial_command_selection() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 40,
            });
            backend.state_mut().show_palette = true;
            backend.render();

            for ch in "sidebar".chars() {
                backend
                    .send_key(KeyEvent::new(KeyCode::Char(ch), KeyMods::NONE))
                    .expect("type sidebar query");
            }
            for _ in 0.."sidebar".len() {
                backend
                    .send_key(KeyEvent::new(KeyCode::Backspace, KeyMods::NONE))
                    .expect("clear sidebar query");
            }
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .expect("activate restored first command");

            assert!(!backend.state().show_palette);
            let spawned = backend.state().focused_pane().expect("spawn takes focus");
            let pane = backend.state().current().workspaces[0]
                .panes
                .iter()
                .find(|pane| pane.id == spawned)
                .expect("spawned pane");
            assert!(!pane.floating);
        });
    }

    #[test]
    fn terminal_padding_editor_test_backend_flow_and_bounds() {
        use tui_lipan::core::event::{MouseButton, MouseKind};

        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 40,
            });
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.state_mut().show_settings = true;
            backend
                .dispatch(Msg::SettingsActivate(
                    crate::state::SettingsAction::EditPadding,
                ))
                .expect("open padding editor");

            assert_eq!(
                backend.focused_key().map(|key| key.as_ref()),
                Some(crate::view::settings_number_field_key(0))
            );
            let editor = backend
                .state()
                .settings_number_editor
                .as_ref()
                .expect("editor state");
            assert_eq!(editor.fields[0].input.selection(), Some((0, 1)));

            for (key, field) in [
                (KeyCode::Down, 1),
                (KeyCode::Char('k'), 0),
                (KeyCode::Char('j'), 1),
                (KeyCode::Up, 0),
                (KeyCode::Down, 1),
            ] {
                backend.send_key(KeyEvent::new(key, KeyMods::NONE)).unwrap();
                assert_eq!(
                    backend.focused_key().map(|key| key.as_ref()),
                    Some(crate::view::settings_number_field_key(field))
                );
            }
            let frame = backend.capture_frame().to_fixed_grid_lines();
            for (index, label) in ["Vertical", "Horizontal"].into_iter().enumerate() {
                let (y, row) = frame
                    .iter()
                    .enumerate()
                    .find(|(_, row)| row.contains(label))
                    .expect("padding field row");
                let x = row
                    .chars()
                    .position(|ch| ch == '+')
                    .expect("increment button");
                for kind in [
                    MouseKind::Down(MouseButton::Left),
                    MouseKind::Up(MouseButton::Left),
                ] {
                    backend
                        .send_mouse(MouseEvent {
                            x: x as u16,
                            y: y as u16,
                            kind,
                            mods: KeyMods::NONE,
                        })
                        .unwrap();
                }
                let editor = backend.state().settings_number_editor.as_ref().unwrap();
                assert_eq!(editor.fields[index].input.text(), "1");
                assert_eq!(editor.fields[index].input.selection(), None);
                assert_eq!(
                    backend.focused_key().map(|key| key.as_ref()),
                    Some(crate::view::settings_number_field_key(1)),
                    "clicking a step button must keep the active input"
                );
            }

            // A pasted multi-character value is rejected without changing the draft.
            backend.send_paste("12").expect("paste reaches input");
            assert_eq!(
                backend
                    .state()
                    .settings_number_editor
                    .as_ref()
                    .unwrap()
                    .fields[1]
                    .input
                    .text(),
                "1"
            );

            let snapshot = backend.capture_ui_snapshot_with_options(&UiSnapshotOptions::default());
            let frames: Vec<_> = snapshot
                .widgets
                .iter()
                .filter(|w| w.kind == UiWidgetKind::Frame)
                .collect();
            let settings = frames
                .iter()
                .position(|w| w.title.as_deref() == Some("Settings"))
                .expect("settings frame");
            let padding = frames
                .iter()
                .position(|w| w.title.as_deref() == Some("Terminal padding"))
                .expect("padding frame");
            assert!(
                padding > settings,
                "padding editor must be the topmost modal"
            );
            let settings_rect = frames[settings].rect;
            let rect = frames[padding].rect;
            assert_eq!(
                rect.y,
                settings_rect.y + 1,
                "padding card sits one row below Settings, like Change keybinding on Keybindings"
            );
            assert!(
                rect.w <= 46 && rect.x + rect.w as i16 <= 96 && rect.y + rect.h as i16 <= 40,
                "editor must fit wide viewport"
            );

            backend
                .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
                .expect("cancel editor");
            assert_eq!(backend.state().config.pane.padding, (0, 0, 0, 0));
            assert!(backend.state().settings_number_editor.is_none());

            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 28,
                h: 14,
            });
            backend
                .dispatch(Msg::SettingsActivate(
                    crate::state::SettingsAction::EditPadding,
                ))
                .expect("reopen editor");
            let snapshot = backend.capture_ui_snapshot_with_options(&UiSnapshotOptions::default());
            let rect = snapshot
                .widgets
                .iter()
                .find(|w| {
                    w.kind == UiWidgetKind::Frame && w.title.as_deref() == Some("Terminal padding")
                })
                .expect("narrow editor frame")
                .rect;
            assert!(
                rect.x + rect.w as i16 <= 28 && rect.y + rect.h as i16 <= 14,
                "editor must fit narrow viewport"
            );

            backend.state_mut().config.pane.padding = (1, 2, 3, 4);
            backend
                .dispatch(Msg::SettingsActivate(
                    crate::state::SettingsAction::EditPadding,
                ))
                .expect("open asymmetric editor");
            let editor = backend.state().settings_number_editor.as_ref().unwrap();
            assert!(
                editor.fields[0].input.text().is_empty()
                    && editor.fields[1].input.text().is_empty()
            );
            assert_eq!(editor.asymmetric_padding, Some((1, 2, 3, 4)));

            backend.send_paste("2").expect("set the vertical padding");
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .expect("try to apply with a missing horizontal value");
            assert_eq!(backend.state().config.pane.padding, (1, 2, 3, 4));
            assert_eq!(
                backend.focused_key().map(|key| key.as_ref()),
                Some(crate::view::settings_number_field_key(1))
            );
        });
    }

    #[test]
    fn command_palette_shrinks_to_filtered_matches_without_moving_its_top() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 40,
            });
            backend.state_mut().show_palette = true;
            backend.render();

            let commands_modal = |backend: &TestBackend<AppRoot>| {
                backend
                    .capture_ui_snapshot_with_options(&UiSnapshotOptions::default())
                    .widgets
                    .iter()
                    .find(|w| {
                        w.kind == UiWidgetKind::Frame && w.title.as_deref() == Some("Commands")
                    })
                    .expect("commands modal frame")
                    .rect
            };

            // Unfiltered: the full command list overflows, so the modal is capped at 65% of
            // the 40-row viewport (26 rows).
            let unfiltered = commands_modal(&backend);
            assert_eq!(unfiltered.h, 26, "unfiltered modal should hit the 65% cap");

            // Type a query that narrows to a couple of matches.
            for c in ['q', 'u', 'i', 't'] {
                backend
                    .send_key(KeyEvent::new(KeyCode::Char(c), KeyMods::NONE))
                    .expect("send key");
            }
            backend.render();

            let filtered = commands_modal(&backend);
            // The modal hugs the filtered rows (well under the cap)…
            assert!(
                filtered.h < unfiltered.h,
                "filtered modal height {} should shrink below the capped {}",
                filtered.h,
                unfiltered.h
            );
            // …while its top edge stays put instead of re-centering.
            assert_eq!(
                filtered.y, unfiltered.y,
                "filtered modal top drifted from {} to {}",
                unfiltered.y, filtered.y
            );
        });
    }

    #[test]
    fn scrollback_search_uses_shared_navigation_and_highlights_matches() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 120,
                h: 24,
            });

            let mut search = crate::state::ScrollbackSearchState::new(1);
            search.input.set_text("r");
            search.input.set_cursor(1);
            let text: std::sync::Arc<str> = std::sync::Arc::from("rozi master • prompt");
            search.matches.push(crate::state::ScrollbackMatch {
                offset: 0,
                line: 1,
                end_line: 1,
                start_col: 0,
                end_col: 1,
                start_byte: 0,
                end_byte: 1,
                text: std::sync::Arc::clone(&text),
                pane: 1,
            });
            search.matches.push(crate::state::ScrollbackMatch {
                offset: 0,
                line: 1,
                end_line: 1,
                start_col: 10,
                end_col: 11,
                start_byte: 10,
                end_byte: 11,
                text,
                pane: 1,
            });
            search.rebuild_items();
            search.refresh_match_status();
            backend.state_mut().search = Some(search);
            let match_fg = backend.state().theme.status.info;
            backend.render();

            let snapshot = backend.capture_ui_snapshot_with_options(&UiSnapshotOptions::default());
            let modal = snapshot
                .widgets
                .iter()
                .find(|widget| {
                    widget.kind == UiWidgetKind::Frame
                        && widget.title.as_deref() == Some("Search scrollback · pane")
                })
                .expect("scrollback search modal");
            assert_eq!(modal.rect.w, 90);
            assert!(!modal.title.as_deref().unwrap().contains("Tab"));

            let frame = backend.capture_frame();
            let lines = frame.to_fixed_grid_lines();
            let rendered = lines.join("\n");
            assert!(!rendered.contains("next Ctrl+N"), "{rendered}");
            assert!(!rendered.contains("previous Ctrl+P"), "{rendered}");
            assert!(rendered.contains("change scope Tab"), "{rendered}");
            assert!(rendered.contains("2/2"), "{rendered}");
            assert!(!rendered.contains("scope:"), "{rendered}");
            assert!(!rendered.contains("pane 1 · row"), "{rendered}");

            let rows = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.contains("rozi master"))
                .map(|(row, _)| row)
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), 2, "{rendered}");
            let second_row = rows[1];
            let label_byte = lines[second_row].find("rozi master").expect("result label");
            let label = lines[second_row][..label_byte].chars().count();
            let description_byte = lines[second_row].find("row 2").expect("description");
            let description = lines[second_row][..description_byte].chars().count();
            assert_ne!(frame.cell(label as u16, second_row as u16).fg, match_fg);
            assert_eq!(
                frame.cell((label + 10) as u16, second_row as u16).fg,
                match_fg,
                "the exact second occurrence should be highlighted"
            );
            assert_ne!(
                frame.cell(description as u16, second_row as u16).fg,
                match_fg,
                "metadata should not inherit query highlighting"
            );
        });
    }

    #[test]
    fn scrollback_search_groups_broader_scopes_by_visible_workspace_and_pane_identity() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 120,
                h: 24,
            });
            let target = backend
                .state()
                .current()
                .focused_pane
                .expect("focused pane");
            // A fixed location, so the title fits the frame whatever directory the tests run in.
            crate::pane::lifecycle::find_pane_mut(backend.state_mut(), target)
                .expect("target pane")
                .terminal
                .display_path = Some("~/src/repo".to_string());
            let title = crate::pane::lifecycle::find_pane(backend.state(), target)
                .expect("target pane")
                .titlebar_title(false);
            let mut search = crate::state::ScrollbackSearchState::new(target);
            search.scope = crate::state::SearchScope::Workspace;
            search.input.set_text("needle");
            search.matches.push(crate::state::ScrollbackMatch {
                offset: 0,
                line: 2,
                end_line: 2,
                start_col: 0,
                end_col: 6,
                start_byte: 0,
                end_byte: 6,
                text: std::sync::Arc::from("needle result"),
                pane: target,
            });
            search.rebuild_items();
            backend.state_mut().search = Some(search);
            backend.render();

            let workspace = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                workspace.contains(&format!("Pane 1 · {title}")),
                "{workspace}"
            );
            assert!(workspace.contains("row 3 · col 1"), "{workspace}");
            assert!(!workspace.contains("pane 1 · row"), "{workspace}");

            backend.state_mut().current_mut().workspaces[0].name = Some("dev".to_string());
            backend.state_mut().search.as_mut().expect("search").scope =
                crate::state::SearchScope::All;
            backend.render();
            let all = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(
                all.contains(&format!("Workspace 1:dev · Pane 1 · {title}")),
                "{all}"
            );
        });
    }

    #[test]
    fn scrollback_search_keeps_metadata_visible_beside_long_line_labels() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 24,
            });

            let mut search = crate::state::ScrollbackSearchState::new(1);
            search.input.set_text("needle");
            search.input.set_cursor(6);
            search.matches.push(crate::state::ScrollbackMatch {
                offset: 0,
                line: 8,
                end_line: 8,
                start_col: 0,
                end_col: 6,
                start_byte: 0,
                end_byte: 6,
                text: std::sync::Arc::from(format!(
                    "needle {}",
                    "a very long terminal line that must yield to metadata".repeat(3)
                )),
                pane: 1,
            });
            search.rebuild_items();
            search.refresh_match_status();
            backend.state_mut().search = Some(search);
            let match_fg = backend.state().theme.status.info;
            backend.render();

            let frame = backend.capture_frame();
            let lines = frame.to_fixed_grid_lines();
            let row_index = lines
                .iter()
                .position(|line| line.contains("row 9 · col 1"))
                .unwrap_or_else(|| panic!("long result row with complete metadata: {lines:#?}"));
            let row = &lines[row_index];
            assert!(
                row.contains("needle"),
                "query prefix should remain visible: {row}"
            );
            assert!(row.contains('…'), "long label should be truncated: {row}");
            let query_byte = row.find("needle").expect("query prefix");
            let query_column = row[..query_byte].chars().count() as u16;
            assert_eq!(frame.cell(query_column, row_index as u16).fg, match_fg);
        });
    }

    #[test]
    fn scrollback_search_renders_newest_matches_first_and_keeps_navigation_aligned() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 120,
                h: 24,
            });
            let target = backend
                .state()
                .current()
                .focused_pane
                .expect("focused pane");
            let output = (0..150)
                .map(|index| match index {
                    0 => "needle alpha\r\n".to_string(),
                    1 => "needle bravo\r\n".to_string(),
                    149 => "needle\r\n".to_string(),
                    index => format!("needle filler-{index:03}\r\n"),
                })
                .collect::<String>();
            crate::pane::lifecycle::find_pane_mut(backend.state_mut(), target)
                .expect("target pane")
                .terminal
                .process_server_output(output.as_bytes());

            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenSearch))
                .expect("open search");
            for ch in "needle".chars() {
                backend
                    .send_key(KeyEvent::new(KeyCode::Char(ch), KeyMods::NONE))
                    .expect("type search query");
            }
            while backend
                .state()
                .search
                .as_ref()
                .is_some_and(|search| search.scan.is_some())
            {
                let epoch = backend.state().search_scan_epoch;
                let _ = crate::ops::search::advance_search_scan(
                    backend.state_mut(),
                    epoch,
                    crate::ops::search::SEARCH_LINES_PER_CHUNK,
                );
            }
            backend.render();

            let lines = backend.capture_frame().to_fixed_grid_lines();
            let result_rows: Vec<_> = lines
                .iter()
                .filter(|line| line.contains("row ") && line.contains(" · col "))
                .collect();
            assert!(
                result_rows.len() >= 3,
                "expected visible result rows: {lines:#?}"
            );
            assert!(
                result_rows[0].contains("needle") && !result_rows[0].contains("filler-"),
                "{result_rows:#?}"
            );
            assert!(
                result_rows[1].contains("needle filler-148"),
                "{result_rows:#?}"
            );
            assert!(
                result_rows[2].contains("needle filler-147"),
                "{result_rows:#?}"
            );

            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .expect("next scanned row");
            assert_eq!(backend.state().search.as_ref().expect("search").current, 1);
            backend
                .send_key(KeyEvent::new(KeyCode::Up, KeyMods::NONE))
                .expect("previous scanned row");
            assert_eq!(backend.state().search.as_ref().expect("search").current, 0);

            let expected_offset =
                backend.state().search.as_ref().expect("search").matches[149].offset;
            backend
                .send_key(KeyEvent::new(KeyCode::End, KeyMods::NONE))
                .expect("select last scanned row");
            assert_eq!(
                backend.state().search.as_ref().expect("search").current,
                149
            );
            assert!(
                backend.state().search.as_ref().expect("search").matches[149]
                    .text
                    .contains("needle alpha")
            );
            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .expect("activate selected row");
            assert!(backend.state().search.is_none());
            assert_eq!(
                crate::pane::lifecycle::find_pane(backend.state(), target)
                    .expect("target pane")
                    .terminal
                    .scrollback_offset(),
                expected_offset
            );
        });
    }

    #[test]
    fn scrollback_palette_keeps_selection_and_activation_aligned_past_100_rows() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let target = backend
                .state()
                .current()
                .focused_pane
                .expect("focused pane");
            let output = (0..150)
                .map(|index| format!("needle-{index:03}\r\n"))
                .collect::<String>();
            crate::pane::lifecycle::find_pane_mut(backend.state_mut(), target)
                .expect("target pane")
                .terminal
                .process_server_output(output.as_bytes());

            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenSearch))
                .expect("open search");
            backend
                .dispatch(Msg::SearchQueryChanged("needle".to_string()))
                .expect("search query");
            // Read the generation rather than the live scan: `recompute_search` queues the
            // first chunk as a command, so a small corpus can finish the whole scan before
            // this line runs and leave `scan` already `None`.
            let epoch = backend.state().search_scan_epoch;
            while backend
                .state()
                .search
                .as_ref()
                .is_some_and(|search| search.scan.is_some())
            {
                let _ = crate::ops::search::advance_search_scan(
                    backend.state_mut(),
                    epoch,
                    crate::ops::search::SEARCH_LINES_PER_CHUNK,
                );
            }
            backend.render();
            assert_eq!(
                backend.state().search.as_ref().expect("search").items.len(),
                150
            );

            backend
                .dispatch(Msg::SearchSelect(120))
                .expect("select row past sync default");
            backend
                .send_key(KeyEvent::new(KeyCode::Down, KeyMods::NONE))
                .expect("next row");
            assert_eq!(
                backend.state().search.as_ref().expect("search").current,
                121
            );
            backend
                .send_key(KeyEvent::new(KeyCode::Up, KeyMods::NONE))
                .expect("previous row");
            let expected = {
                let search = backend.state().search.as_ref().expect("search");
                assert_eq!(search.current, 120);
                search.matches[120].clone()
            };

            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .expect("activate selected row");
            assert!(backend.state().search.is_none());
            assert_eq!(
                crate::pane::lifecycle::find_pane(backend.state(), target)
                    .expect("target pane")
                    .terminal
                    .scrollback_offset(),
                expected.offset
            );
        });
    }

    #[test]
    fn scrollback_search_empty_state_tracks_restart_progress_and_completion() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenSearch))
                .expect("open search");
            let target = backend
                .state()
                .current()
                .focused_pane
                .expect("focused pane");
            let pane_end = crate::pane::lifecycle::find_pane(backend.state(), target)
                .expect("target pane")
                .terminal
                .search_line_count();
            let epoch = backend.state().search_scan_epoch.wrapping_add(1);
            backend.state_mut().search_scan_epoch = epoch;
            {
                let search = backend.state_mut().search.as_mut().expect("search");
                search.input.set_text("absent");
                search.scan = Some(crate::state::ScrollbackSearchScan {
                    epoch,
                    query: std::sync::Arc::from("absent"),
                    panes: std::sync::Arc::from([target]),
                    pane_ends: std::sync::Arc::from([pane_end]),
                    pane_index: 0,
                    line_cursor: 0,
                    first_jump_done: false,
                });
                search.refresh_match_status();
            }

            backend.render();
            let started = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(started.contains("Scanning…"), "{started}");
            assert!(!started.contains("No matches"), "{started}");
            assert_eq!(
                backend.state().search.as_ref().expect("search").status,
                "0 matches… (pane)"
            );

            assert!(matches!(
                crate::ops::search::advance_search_scan(backend.state_mut(), epoch, 1),
                crate::ops::search::SearchScanAdvance::Running { .. }
            ));
            backend.render();
            let progressing = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(progressing.contains("Scanning…"), "{progressing}");
            assert!(!progressing.contains("No matches"), "{progressing}");

            while backend
                .state()
                .search
                .as_ref()
                .is_some_and(|search| search.scan.is_some())
            {
                let _ = crate::ops::search::advance_search_scan(
                    backend.state_mut(),
                    epoch,
                    crate::ops::search::SEARCH_LINES_PER_CHUNK,
                );
            }
            backend.render();
            let completed = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(completed.contains("No matches for `absent`"), "{completed}");
            assert!(!completed.contains("Scanning…"), "{completed}");
            assert_eq!(
                backend.state().search.as_ref().expect("search").status,
                "0 matches (pane)"
            );

            let restarted_epoch = backend.state().search_scan_epoch.wrapping_add(1);
            backend.state_mut().search_scan_epoch = restarted_epoch;
            {
                let search = backend.state_mut().search.as_mut().expect("search");
                search.input.set_text("still-absent");
                search.replace_results(Vec::new(), false);
                search.current = 0;
                search.scan = Some(crate::state::ScrollbackSearchScan {
                    epoch: restarted_epoch,
                    query: std::sync::Arc::from("still-absent"),
                    panes: std::sync::Arc::from([target]),
                    pane_ends: std::sync::Arc::from([pane_end]),
                    pane_index: 0,
                    line_cursor: 0,
                    first_jump_done: false,
                });
                search.refresh_match_status();
            }
            backend.render();
            let restarted = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(restarted.contains("Scanning…"), "{restarted}");
            assert!(!restarted.contains("No matches"), "{restarted}");
        });
    }

    #[test]
    fn progressive_search_append_keeps_controlled_selection_bound_to_source_match() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            let target = backend
                .state()
                .current()
                .focused_pane
                .expect("focused pane");
            let output = (0..700)
                .map(|index| {
                    if index < 520 {
                        format!("zzzz candidate {index:03} needle\r\n")
                    } else {
                        format!("needle {index:03}\r\n")
                    }
                })
                .collect::<String>();
            crate::pane::lifecycle::find_pane_mut(backend.state_mut(), target)
                .expect("target pane")
                .terminal
                .process_server_output(output.as_bytes());
            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenSearch))
                .expect("open search");
            let pane_end = crate::pane::lifecycle::find_pane(backend.state(), target)
                .expect("target pane")
                .terminal
                .search_line_count();
            let epoch = backend.state().search_scan_epoch.wrapping_add(1);
            backend.state_mut().search_scan_epoch = epoch;
            {
                let search = backend.state_mut().search.as_mut().expect("search");
                search.input.set_text("needle");
                search.scan = Some(crate::state::ScrollbackSearchScan {
                    epoch,
                    query: std::sync::Arc::from("needle"),
                    panes: std::sync::Arc::from([target]),
                    pane_ends: std::sync::Arc::from([pane_end]),
                    pane_index: 0,
                    line_cursor: 0,
                    first_jump_done: false,
                });
                search.refresh_match_status();
            }

            let _ = crate::ops::search::advance_search_scan(
                backend.state_mut(),
                epoch,
                crate::ops::search::SEARCH_LINES_PER_CHUNK,
            );
            backend.render();
            let first_len = backend
                .state()
                .search
                .as_ref()
                .expect("search")
                .matches
                .len();
            assert!(first_len > 100);
            backend
                .dispatch(Msg::SearchSelect(120))
                .expect("select source row");
            backend.render();
            let expected = {
                let search = backend.state().search.as_ref().expect("search");
                assert_eq!(search.current, 120);
                search.matches[120].clone()
            };

            let _ = crate::ops::search::advance_search_scan(
                backend.state_mut(),
                epoch,
                crate::ops::search::SEARCH_LINES_PER_CHUNK,
            );
            backend.render();
            let search = backend.state().search.as_ref().expect("search");
            assert!(search.matches.len() > first_len);
            assert_eq!(search.current, 120);
            assert_eq!(search.matches[search.current], expected);

            backend
                .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .expect("activate controlled selection");
            assert!(backend.state().search.is_none());
            assert_eq!(
                crate::pane::lifecycle::find_pane(backend.state(), target)
                    .expect("target pane")
                    .terminal
                    .scrollback_offset(),
                expected.offset
            );
        });
    }

    #[test]
    fn session_picker_shows_clients_on_other_sessions_and_aligns_descriptions() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 30,
            });

            let session_name = "eph-test".to_string();
            backend.state_mut().current_mut().session_name = Some(session_name.clone());
            backend.state_mut().current_mut().session_attached = true;
            let selection_bg = tui_lipan::Color::Rgb(135, 202, 190);
            let tab_bg = tui_lipan::Color::Rgb(184, 164, 203);
            let chrome = crate::state::RoziChrome {
                picker_selection: Some(selection_bg),
                tab_active: Some(tab_bg),
                workspace_active: Some(tui_lipan::Color::Yellow),
                ..Default::default()
            };
            backend.state_mut().theme = backend.state().theme.clone().with_extension(chrome);
            backend.state_mut().config.pane.picker_selection_style = CapStyle::Arrow;
            backend.state_mut().show_session_picker = true;
            backend.state_mut().session_picker = Some(crate::state::SessionPickerState::new(vec![
                crate::session::discovery::DiscoveredSession {
                    name: session_name,
                    origin: Default::default(),
                    ephemeral: true,
                    host: None,
                    remote_target: None,
                    status: crate::session::discovery::DiscoveredSessionStatus::Running {
                        terminal_engine: None,
                        panes: 1,
                        clients: 1,
                        has_layout: true,
                        effective_protocol: None,
                        rozi_version: None,
                    },
                },
                crate::session::discovery::DiscoveredSession {
                    name: "shared-dev".to_string(),
                    origin: Default::default(),
                    ephemeral: false,
                    host: None,
                    remote_target: None,
                    status: crate::session::discovery::DiscoveredSessionStatus::Running {
                        terminal_engine: None,
                        panes: 2,
                        clients: 1,
                        has_layout: true,
                        effective_protocol: None,
                        rozi_version: None,
                    },
                },
                crate::session::discovery::DiscoveredSession {
                    name: "remote-dev".to_string(),
                    origin: Default::default(),
                    ephemeral: false,
                    host: Some("workbox".to_string()),
                    remote_target: Some(crate::session::remote::RemoteTarget::Alias(
                        "workbox".to_string(),
                    )),
                    status: crate::session::discovery::DiscoveredSessionStatus::Running {
                        terminal_engine: None,
                        panes: 3,
                        clients: 0,
                        has_layout: true,
                        effective_protocol: None,
                        rozi_version: None,
                    },
                },
            ]));
            let target = crate::session::remote::RemoteTarget::Alias("workbox".into());
            let state = backend.state_mut();
            state.remote.hosts.seed(
                &state.config.remote,
                std::slice::from_ref(&target),
                &[],
                &[],
            );
            state.remote.hosts.get_mut(&target).unwrap().probe = crate::state::HostProbe::Reached;
            backend.render();

            let frame = backend.capture_frame();
            let lines = frame.to_fixed_grid_lines();
            let row = lines
                .iter()
                .find(|line| line.contains("ephemeral") && line.contains("1 pane"))
                .unwrap_or_else(|| panic!("session row missing pane count\n{}", lines.join("\n")));
            let current_col = row.find('●').expect("current gutter marker");
            let pane_col = row.find("1 pane").expect("right pane count");
            assert!(
                row.contains("\u{e0b2}● ephemeral"),
                "selection cap should sit flush against the status marker\n{row}"
            );
            assert!(
                !row.contains("\u{e0b2} ●"),
                "selection cap should not leave a gap before the marker\n{row}"
            );
            assert!(
                pane_col > current_col + 12,
                "pane count should be right-aligned, not inline\n{row}"
            );
            let shared_row = lines
                .iter()
                .find(|line| line.contains("shared-dev"))
                .unwrap_or_else(|| panic!("shared session row missing\n{}", lines.join("\n")));
            assert!(
                shared_row.contains("2 panes · shared with 1 other"),
                "occupied session should identify the other client sharing it\n{shared_row}"
            );
            let tab_y = lines
                .iter()
                .position(|line| line.contains("Local") && line.contains("workbox"))
                .unwrap_or_else(|| panic!("one tab per machine\n{}", lines.join("\n")));
            assert!(
                !lines.iter().any(|line| line.contains("remote-dev")),
                "the Local tab lists only this machine's sessions\n{}",
                lines.join("\n")
            );

            let tab_x = lines[tab_y].split_once("Local").unwrap().0.chars().count();
            assert_eq!(frame.cell(tab_x as u16, tab_y as u16).bg, tab_bg);
            let cap_x = row.split_once('\u{e0b2}').unwrap().0.chars().count();
            let ephemeral_y = lines
                .iter()
                .position(|line| line.contains("ephemeral"))
                .expect("ephemeral row") as u16;
            assert_eq!(frame.cell(cap_x as u16, ephemeral_y).fg, selection_bg);
            let ephemeral_byte_x = lines[ephemeral_y as usize]
                .find("ephemeral")
                .expect("ephemeral column");
            let ephemeral_x = lines[ephemeral_y as usize][..ephemeral_byte_x]
                .chars()
                .count() as u16;
            assert_eq!(
                frame.cell(ephemeral_x, ephemeral_y).bg,
                selection_bg,
                "selected custom-rendered row should use the picker selection background"
            );

            backend
                .state_mut()
                .session_picker
                .as_mut()
                .expect("session picker")
                .selected = 1;
            backend.render();
            let frame = backend.capture_frame();
            let lines = frame.to_fixed_grid_lines();
            let shared_y = lines
                .iter()
                .position(|line| line.contains("shared-dev"))
                .expect("shared session row") as u16;
            let shared_byte_x = lines[shared_y as usize]
                .find("shared-dev")
                .expect("shared session column");
            let shared_x = lines[shared_y as usize][..shared_byte_x].chars().count() as u16;
            assert_eq!(
                frame.cell(shared_x, shared_y).bg,
                selection_bg,
                "selected default-rendered row should match the custom-rendered row"
            );
        });
    }

    #[test]
    fn session_picker_restorable_hints_lead_with_restore_and_forget() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.state_mut().config.animations.picker =
                crate::layout::anim::PickerAnimationStyle::Off;
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 96,
                h: 18,
            });
            backend.state_mut().current_mut().session_name = Some("eph-test".to_string());
            backend.state_mut().current_mut().session_attached = true;
            backend.state_mut().show_session_picker = true;
            backend.state_mut().session_picker = Some(crate::state::SessionPickerState::new(vec![
                crate::session::discovery::DiscoveredSession {
                    name: "saved".to_string(),
                    origin: Default::default(),
                    ephemeral: false,
                    host: None,
                    remote_target: None,
                    status: crate::session::discovery::DiscoveredSessionStatus::Restorable,
                },
            ]));
            backend.render();

            let lines = backend.capture_frame().to_fixed_grid_lines();
            let joined = lines.join("\n");
            assert!(
                lines.iter().any(|line| line.contains("restore Enter")),
                "restorable Enter should restore, not connect\n{joined}"
            );
            assert!(
                lines.iter().any(|line| line.contains("forget Ctrl+K")),
                "restorable Ctrl+K should forget the snapshot\n{joined}"
            );
            assert!(
                lines.iter().any(|line| line.contains("new Ctrl+N")),
                "{joined}"
            );
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("name current Ctrl+S")),
                "{joined}"
            );
            assert!(
                lines.iter().any(|line| line.contains("hosts Ctrl+R")),
                "{joined}"
            );
            assert!(
                lines.iter().all(|line| !line.contains("restart")),
                "a snapshot has no live server to restart\n{joined}"
            );
            assert!(
                lines.iter().all(|line| !line.contains("kill")),
                "forgetting a snapshot is not a live kill\n{joined}"
            );
        });
    }

    #[test]
    fn desktop_shift_changes_the_pointer_over_a_mouse_tracking_pane_without_motion() {
        use tui_lipan::PointerShape;
        use tui_lipan::core::event::{MouseEvent, MouseKind};

        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut root = AppRoot::default();
            root.config.input.frontend = config::InputFrontend::Desktop;
            root.config.animations.enabled = false;
            let (client, _rx) = crate::session::client::SessionClient::test_channel();
            root.test_session_client = Some(client);
            let mut backend = TestBackend::new(root);
            backend.render();
            let id = backend.state().focused_pane().unwrap();
            let pane = crate::pane::lifecycle::find_pane_mut(backend.state_mut(), id).unwrap();
            pane.terminal.process_server_output(b"\x1b[?1000h");
            backend
                .send_mouse(MouseEvent {
                    kind: MouseKind::Moved,
                    x: 30,
                    y: 10,
                    mods: KeyMods::NONE,
                })
                .unwrap();
            assert_eq!(backend.pointer_shape(), Some(PointerShape::Default));
            assert!(backend.modifier_key_reporting_enabled());
            backend.set_held_modifiers(KeyMods::SHIFT).unwrap();
            assert_eq!(backend.pointer_shape(), Some(PointerShape::Text));
            assert_ne!(backend.pointer_shape_at(30, 0), Some(PointerShape::Text));
            backend.set_held_modifiers(KeyMods::NONE).unwrap();
            assert_eq!(backend.pointer_shape(), Some(PointerShape::Default));
            backend.set_held_modifiers(KeyMods::SHIFT).unwrap();
            backend.set_window_focused(false).unwrap();
            assert_eq!(
                backend.pointer_shape_at(30, 10),
                Some(PointerShape::Default)
            );
        });
    }

    #[test]
    fn delayed_hosted_clipboard_paste_orders_before_following_enter() {
        use crate::session::client::{ClientOutbound, SessionClient};
        use std::cell::RefCell;
        use std::rc::Rc;
        use tui_lipan::host::{ClipboardFormat, ClipboardSelection, HostServices, Reply};

        #[derive(Clone, Default)]
        struct DelayedClipboardHost {
            pending: Rc<RefCell<Vec<Reply<Option<tui_lipan::ClipboardContent>>>>>,
        }

        impl HostServices for DelayedClipboardHost {
            fn read_clipboard(
                &mut self,
                _selection: ClipboardSelection,
                _format: ClipboardFormat,
                reply: Reply<Option<tui_lipan::ClipboardContent>>,
            ) {
                self.pending.borrow_mut().push(reply);
            }
        }

        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let (client, rx) = SessionClient::test_channel();
            let host = DelayedClipboardHost::default();
            let config = tui_lipan::App::new()
                .key_dispatch_policy(tui_lipan::KeyDispatchPolicy::AppCommandsFirst)
                .terminal_key_policy(tui_lipan::TerminalKeyPolicy::AppCommandsThenTerminal);
            let mut root = AppRoot::default();
            root.config.animations.enabled = false;
            root.test_session_client = Some(client);
            let profile = HostProfile::new(
                100,
                30,
                PixelSize {
                    width: 10,
                    height: 20,
                },
            );
            let mut hosted = HostedApp::new(config, root, (), profile, host.clone()).unwrap();
            hosted.advance().unwrap();
            present_hosted_frame(&mut hosted);
            while rx.try_recv().is_ok() {}

            let drain_inputs = || {
                rx.try_iter()
                    .filter_map(|message| match message {
                        ClientOutbound::PaneInput { bytes, .. } => Some(bytes),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };

            // Invoke prefix paste (`Ctrl+B` then `v`), leaving the host reply pending.
            send_hosted_key(&mut hosted, KeyCode::Char('b'), KeyMods::CTRL);
            send_hosted_key(&mut hosted, KeyCode::Char('v'), KeyMods::NONE);
            assert_eq!(
                host.pending.borrow().len(),
                1,
                "paste should start an asynchronous host clipboard read"
            );

            // Press Enter before the clipboard reply arrives: it must not reach the PTY yet.
            send_hosted_key(&mut hosted, KeyCode::Enter, KeyMods::NONE);
            assert!(
                drain_inputs().is_empty(),
                "Enter must wait behind the outstanding clipboard read"
            );

            // Answer the clipboard read and advance: pasted text must arrive before Enter.
            let reply = host.pending.borrow_mut().remove(0);
            reply.answer(Ok(Some(tui_lipan::ClipboardContent::Text(
                "echo hello".into(),
            ))));
            hosted.advance().unwrap();
            present_hosted_frame(&mut hosted);

            assert_eq!(
                drain_inputs(),
                vec![b"echo hello".to_vec(), b"\r".to_vec()],
                "pasted text must reach the PTY ahead of the buffered Enter"
            );
        });
    }

    #[test]
    fn unattended_bell_plays_sound_and_requests_host_attention() {
        use crate::platform::sound::{Cue, RecordedCue};
        use tui_lipan::host::HostCall;

        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let recorder = crate::platform::sound::record_for_test();

            let run_case = |sounds_enabled: bool,
                            dnd: bool,
                            bell_file: Option<&str>,
                            player: Option<&str>|
             -> (usize, Vec<RecordedCue>) {
                let mut root = AppRoot::default();
                root.config.animations.enabled = false;
                root.config.notifications.bell = true;
                root.config.sounds.enabled = sounds_enabled;
                root.config.sounds.bell = true;
                root.config.sounds.bell_file = bell_file.map(std::path::PathBuf::from);
                root.config.sounds.player = player.map(str::to_string);
                let app = super::entry::client_app(&root.config);
                let mut backend = TestBackend::new_with_app(app, root, ());
                backend.state_mut().do_not_disturb = dnd;

                let epoch = backend.state().runtime_epoch;
                let pane_id = backend
                    .state()
                    .current()
                    .focused_pane
                    .expect("fresh pane focus");
                let generation = 7;
                {
                    let pane = crate::pane::lifecycle::find_pane_mut(backend.state_mut(), pane_id)
                        .unwrap();
                    pane.pty_generation = generation;
                    pane.terminal.bind_session(pane_id, generation);
                }
                backend
                    .set_window_focused(false)
                    .expect("lose host-window focus");
                let _ = backend.take_host_calls();
                let _ = recorder.take();

                backend
                    .dispatch(Msg::SessionOutput {
                        media: None,
                        metadata: crate::session::protocol::OutputMetadata::default(),
                        epoch,
                        pane_id,
                        local: false,
                        generation,
                        bytes: vec![7],
                    })
                    .expect("deliver BEL while unfocused");

                let host_bells = backend
                    .take_host_calls()
                    .into_iter()
                    .filter(|call| matches!(call, HostCall::RingBell))
                    .count();
                (host_bells, recorder.take())
            };

            assert_eq!(
                run_case(true, false, None, None),
                (
                    1,
                    vec![RecordedCue {
                        cue: Cue::Bell,
                        override_file: None,
                        player: None,
                    }]
                ),
                "default bell on a host with ring_bell must still play bell.wav alongside visual attention"
            );
            assert_eq!(
                run_case(
                    true,
                    false,
                    Some("/custom/bell.wav"),
                    Some("/custom/player")
                ),
                (
                    1,
                    vec![RecordedCue {
                        cue: Cue::Bell,
                        override_file: Some(std::path::PathBuf::from("/custom/bell.wav")),
                        player: Some("/custom/player".to_string()),
                    }]
                ),
                "configured bell_file and player must reach sound playback while keeping host attention"
            );
            assert_eq!(
                run_case(false, false, None, None),
                (1, Vec::new()),
                "host attention must work even when sounds are disabled"
            );
            assert_eq!(
                run_case(true, true, None, None),
                (0, Vec::new()),
                "do-not-disturb must suppress both host attention and bell sound"
            );
        });
    }

    #[test]
    fn finished_session_wave_releases_its_backdrop_effect() {
        // A reveal left running holds the wave's backdrop-reading effect over every pane, and a
        // desktop host then cannot give a dragged pane its own surface after any session switch.
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut root = AppRoot::default();
            root.config.animations.enabled = true;
            root.config.animations.session = crate::layout::anim::SessionAnimationStyle::Wave;
            let mut backend = TestBackend::new(root);
            backend.render();
            backend.state_mut().session_view_revision += 1;
            backend.render();
            assert!(backend.state().session_reveal_started.get().is_some());

            backend.advance(std::time::Duration::from_secs(5));
            backend.render();
            assert!(backend.state().session_reveal_started.get().is_none());
        });
    }

    #[test]
    fn hosted_desktop_surfaces_cover_modals_popovers_drag_and_resize() {
        use std::time::Duration;
        use tui_lipan::core::event::MouseButton;
        use tui_lipan::host::{BackdropChannels, BackdropTransform, HostPointer, HostPointerKind};

        const ACTIVE_OPACITY: f32 = 0.75;
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let config = tui_lipan::App::new()
                .key_dispatch_policy(tui_lipan::KeyDispatchPolicy::AppCommandsFirst)
                .terminal_key_policy(tui_lipan::TerminalKeyPolicy::AppCommandsThenTerminal);
            let mut root = AppRoot::default();
            root.config.desktop_floating_active_opacity = ACTIVE_OPACITY;
            root.config.animations.enabled = true;
            root.config.animations.picker = crate::layout::anim::PickerAnimationStyle::Fade;
            root.config.animations.pane_open_style =
                crate::layout::anim::PaneAnimationStyle::Portal;
            root.config.animations.pane_close_style =
                crate::layout::anim::PaneAnimationStyle::Particles;
            root.config.animations.session = crate::layout::anim::SessionAnimationStyle::Wave;
            root.config.animations.cursor_trail.mode = crate::layout::anim::CursorTrailMode::Jump;
            root.config.animations.cursor_trail.style =
                crate::layout::anim::CursorTrailStyle::Sparks;
            root.config.animations.cursor_trail.settle = tui_lipan::CursorTrailSettle::DEFAULT;
            root.config.pane.workbar_at_bottom = true;
            root.config.theme.name = "gruvbox-light".into();
            root.startup_profile = Some(super::startup::StartupProfile {
                profile: Profile {
                    workspaces: vec![WorkspaceProfile {
                        index: 0,
                        name: Some("Main".into()),
                        focused_pane: Some(1),
                        panes: vec![
                            PaneProfile {
                                id: 1,
                                title: Some("Left".into()),
                                ..Default::default()
                            },
                            PaneProfile {
                                id: 2,
                                title: Some("TopRight".into()),
                                ..Default::default()
                            },
                            PaneProfile {
                                id: 3,
                                title: Some("BottomRight".into()),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                name: "test".into(),
                path: std::path::PathBuf::new(),
                records_origin: false,
            });
            let mut profile = HostProfile::new(
                120,
                35,
                PixelSize {
                    width: 10,
                    height: 20,
                },
            );
            profile.max_surfaces = 16;
            profile.clock = tui_lipan::ClockMode::Controlled;
            let mut app = HostedApp::new(config, root, (), profile, ()).expect("mount rozi");

            // Settle initial startup frame.
            app.advance().expect("initial advance");
            present_hosted_frame(&mut app);
            app.advance_clock(Duration::from_millis(600));
            app.advance().expect("settle startup");
            present_hosted_frame(&mut app);

            // 1. Open Command Palette with Fade: verify GPU surface, see-through fade opacity,
            // rounded corners, soft shadow, and GPU backdrop dim.
            send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
            app.dispatch(HostEvent::Key(KeyEvent::new(
                KeyCode::Char('p'),
                KeyMods::NONE,
            )));
            app.advance().expect("open palette");
            present_hosted_frame(&mut app);
            app.advance_clock(Duration::from_millis(40));
            app.advance().expect("mid-fade palette");
            {
                let frame = app.frame().expect("mid-fade frame").expect("frame");
                assert!(
                    frame.surfaces.len() >= 2,
                    "palette modal must split into its own GPU surface even with cursor_trail enabled, got {} surfaces",
                    frame.surfaces.len()
                );
                let modal = frame
                    .surfaces
                    .iter()
                    .skip(1)
                    .find(|surface| surface.backdrop.is_some())
                    .expect("modal surface with GPU backdrop");
                assert!(
                    modal.opacity > 0.0 && modal.opacity < 1.0,
                    "fade modal must be GPU-translucent mid-enter, got opacity={}",
                    modal.opacity
                );
                assert!(modal.corner_radius > 0.0, "modal must have rounded corners");
                assert!(modal.shadow.is_some(), "modal must have a soft drop shadow");
                assert!(
                    matches!(modal.backdrop, Some(BackdropTransform::Dim(_))),
                    "modal must use GPU backdrop dim, got {:?}",
                    modal.backdrop
                );
                assert_eq!(
                    modal.backdrop_channels,
                    BackdropChannels::All,
                    "the dim must reach terminal text and workbar glyphs, not just backgrounds"
                );
                let gen_id = frame.generation;
                drop(frame);
                app.presented(gen_id, PresentOutcome::Presented);
            }
            // Close palette and settle.
            send_hosted_key(&mut app, KeyCode::Esc, KeyMods::NONE);
            app.advance_clock(Duration::from_millis(500));
            app.advance().expect("close palette");
            present_hosted_frame(&mut app);

            // 2. Context Menu (Popover): right-click bottom workbar workspace tab 1 -> must split
            // with shadow and rounded corners.
            let mut rclick = HostPointer::new(HostPointerKind::Down(MouseButton::Right), 8, 34);
            rclick.sub_cell = Some((4, 10));
            app.dispatch(HostEvent::Pointer(rclick));
            let mut rup = HostPointer::new(HostPointerKind::Up(MouseButton::Right), 8, 34);
            rup.sub_cell = Some((4, 10));
            app.dispatch(HostEvent::Pointer(rup));
            app.advance().expect("open context menu");
            present_hosted_frame(&mut app);
            app.advance_clock(Duration::from_millis(200));
            app.advance().expect("settle context menu");
            {
                let frame = app.frame().expect("context menu frame").expect("frame");
                assert!(
                    frame.surfaces.len() >= 2,
                    "context menu popover must split into its own GPU surface, got {} surfaces",
                    frame.surfaces.len()
                );
                let pop = frame
                    .surfaces
                    .iter()
                    .skip(1)
                    .find(|surface| surface.shadow.is_some())
                    .expect("popover surface with drop shadow");
                assert!(
                    pop.corner_radius > 0.0,
                    "context menu popover must have rounded corners"
                );
                let gen_id = frame.generation;
                drop(frame);
                app.presented(gen_id, PresentOutcome::Presented);
            }
            send_hosted_key(&mut app, KeyCode::Esc, KeyMods::NONE);
            app.advance_clock(Duration::from_millis(200));
            app.advance().expect("close context menu");
            present_hosted_frame(&mut app);

            // 3. Tiled pane Alt+Left drag across 30 consecutive 1px steps in a 3-pane workspace
            // (crossing multiple cell boundaries and the live split-resize strip between panes 2 &
            // 3, with 16ms frame ticks): the dragged pane must stay promoted on EVERY single frame
            // with exact 1px motion, shadow, rounded corners, and translucent opacity.
            let ptr = |kind, col, row, sub, mods| {
                let mut p = HostPointer::new(kind, col, row);
                p.sub_cell = Some(sub);
                p.modifiers = mods;
                HostEvent::Pointer(p)
            };
            app.dispatch(ptr(
                HostPointerKind::Down(MouseButton::Left),
                15,
                10,
                (2, 4),
                KeyMods::ALT,
            ));
            app.advance().expect("drag down");
            present_hosted_frame(&mut app);
            // Cross 1-cell threshold to start drag.
            app.dispatch(ptr(
                HostPointerKind::Drag(MouseButton::Left),
                17,
                11,
                (2, 4),
                KeyMods::ALT,
            ));
            app.advance().expect("drag start");
            let mut prev_origin = {
                let frame = app.frame().expect("drag1 frame").expect("frame");
                let dragged = frame
                    .surfaces
                    .iter()
                    .skip(1)
                    .find(|surface| surface.shadow.is_some())
                    .expect("dragged tiled pane must promote with shadow on start");
                assert!(dragged.corner_radius > 0.0);
                assert!(dragged.opacity < 0.99);
                let origin = dragged.origin;
                let gen_id = frame.generation;
                drop(frame);
                app.presented(gen_id, PresentOutcome::Presented);
                origin
            };
            let mut px = 17 * 10 + 2;
            let mut py = 11 * 20 + 4;
            for step in 1..=30 {
                px += 1;
                py += 1;
                app.advance_clock(Duration::from_millis(16));
                app.dispatch(ptr(
                    HostPointerKind::Drag(MouseButton::Left),
                    (px / 10) as u16,
                    (py / 20) as u16,
                    ((px % 10) as u16, (py % 20) as u16),
                    KeyMods::ALT,
                ));
                app.advance().expect("drag subcell step");
                let frame = app.frame().expect("drag frame").expect("frame");
                let dragged = frame
                    .surfaces
                    .iter()
                    .skip(1)
                    .find(|surface| surface.shadow.is_some())
                    .unwrap_or_else(|| {
                        panic!(
                            "dragged tiled pane lost GPU surface/shadow on step {step} (surfaces={})",
                            frame.surfaces.len()
                        )
                    });
                assert_eq!(
                    dragged.origin.x,
                    prev_origin.x + 1,
                    "tiled drag x must advance by exact +1px on step {step}"
                );
                assert_eq!(
                    dragged.origin.y,
                    prev_origin.y + 1,
                    "tiled drag y must advance by exact +1px on step {step}"
                );
                assert!(
                    dragged.corner_radius > 0.0,
                    "tiled drag lost rounded corners on step {step}"
                );
                assert!(
                    dragged.opacity < 0.99,
                    "tiled drag lost translucency on step {step}, opacity={}",
                    dragged.opacity
                );
                prev_origin = dragged.origin;
                let gen_id = frame.generation;
                drop(frame);
                app.presented(gen_id, PresentOutcome::Presented);
            }
            app.dispatch(ptr(
                HostPointerKind::Up(MouseButton::Left),
                (px / 10) as u16,
                (py / 20) as u16,
                ((px % 10) as u16, (py % 20) as u16),
                KeyMods::ALT,
            ));
            app.advance().expect("drag up");
            present_hosted_frame(&mut app);
            app.advance_clock(Duration::from_millis(500));
            app.advance().expect("settle after drag");
            present_hosted_frame(&mut app);

            // 4. Toggle floating on pane 1 (`Ctrl+B t`), settle the lift-off animation, verify
            // floating drag is pixel-smooth, then resize its UpperLeft corner pixel-by-pixel
            // across a full cell height and verify the bottom edge pixel never flickers.
            send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
            send_hosted_key(&mut app, KeyCode::Char('t'), KeyMods::NONE);
            let mut resized_float_frames = 0;
            for _ in 0..10 {
                app.advance_clock(Duration::from_millis(80));
                app.advance().expect("settle float");
                let Some(frame) = app.frame().expect("float frame") else {
                    continue;
                };
                // Shrinking into a float, the pane keeps its old cells under a narrowing clip;
                // its shadow and corners must follow the visible box, edge strips included.
                if let Some(body) = frame.surfaces.iter().find(|s| s.shadow.is_some()) {
                    let chrome_box = body.chrome_box.expect("a shadowed pane names its box");
                    let visible_right = frame
                        .surfaces
                        .iter()
                        .filter(|s| s.chrome_box == Some(chrome_box))
                        .map(|s| s.clip.x + s.clip.width as i32)
                        .max();
                    assert_eq!(
                        Some(chrome_box.x + chrome_box.width as i32),
                        visible_right,
                        "the shadow is cast from where the pane is shown, not its old cells"
                    );
                    assert!(
                        frame
                            .surfaces
                            .iter()
                            .filter(|s| s.chrome_box == Some(chrome_box))
                            .all(|s| s.corner_radius == body.corner_radius),
                        "every piece of the pane clips to the same corners"
                    );
                    resized_float_frames +=
                        u32::from(u32::from(body.cells.width()) * 10 > chrome_box.width);
                }
                let generation = frame.generation;
                drop(frame);
                app.presented(generation, PresentOutcome::Presented);
            }
            assert!(
                resized_float_frames > 0,
                "the pane never shrank under its old cells"
            );

            // Drag the floating pane across 30 consecutive 1px steps and verify exact 1px motion,
            // shadow, square double-border corners, and translucency on every single frame.
            app.dispatch(ptr(
                HostPointerKind::Down(MouseButton::Left),
                25,
                10,
                (1, 2),
                KeyMods::ALT,
            ));
            app.advance().expect("float drag down");
            present_hosted_frame(&mut app);
            app.dispatch(ptr(
                HostPointerKind::Drag(MouseButton::Left),
                27,
                11,
                (1, 2),
                KeyMods::ALT,
            ));
            app.advance().expect("float drag start");
            let mut float_prev = {
                let frame = app.frame().expect("float drag1").expect("frame");
                let dragged = frame
                    .surfaces
                    .iter()
                    .skip(1)
                    .find(|s| s.shadow.is_some())
                    .expect("dragged floating pane must promote to a shadowed GPU surface");
                assert_eq!(dragged.corner_radius, 0.0);
                assert_eq!(
                    dragged.opacity,
                    crate::config::DEFAULT_FLOATING_INACTIVE_OPACITY,
                    "a carried pane looks like one without focus"
                );
                let origin = dragged.origin;
                let gen_id = frame.generation;
                drop(frame);
                app.presented(gen_id, PresentOutcome::Presented);
                origin
            };
            let mut fpx = 27 * 10 + 1;
            let mut fpy = 11 * 20 + 2;
            for step in 1..=30 {
                fpx += 1;
                fpy += 1;
                app.advance_clock(Duration::from_millis(16));
                app.dispatch(ptr(
                    HostPointerKind::Drag(MouseButton::Left),
                    (fpx / 10) as u16,
                    (fpy / 20) as u16,
                    ((fpx % 10) as u16, (fpy % 20) as u16),
                    KeyMods::ALT,
                ));
                app.advance().expect("float drag subcell");
                let frame = app.frame().expect("float drag frame").expect("frame");
                let dragged = frame
                    .surfaces
                    .iter()
                    .skip(1)
                    .find(|s| s.shadow.is_some())
                    .unwrap_or_else(|| {
                        panic!(
                            "dragged floating pane lost GPU surface/shadow on step {step} (surfaces={})",
                            frame.surfaces.len()
                        )
                    });
                assert_eq!(
                    dragged.origin.x,
                    float_prev.x + 1,
                    "floating pane x must move +1px on step {step}"
                );
                assert_eq!(
                    dragged.origin.y,
                    float_prev.y + 1,
                    "floating pane y must move +1px on step {step}"
                );
                assert_eq!(
                    dragged.corner_radius, 0.0,
                    "floating drag clipped double border corners on step {step}"
                );
                assert_eq!(
                    dragged.opacity,
                    crate::config::DEFAULT_FLOATING_INACTIVE_OPACITY,
                    "floating drag must stay as translucent as a pane without focus"
                );
                float_prev = dragged.origin;
                let gen_id = frame.generation;
                drop(frame);
                app.presented(gen_id, PresentOutcome::Presented);
            }
            app.dispatch(ptr(
                HostPointerKind::Up(MouseButton::Left),
                (fpx / 10) as u16,
                (fpy / 20) as u16,
                ((fpx % 10) as u16, (fpy % 20) as u16),
                KeyMods::ALT,
            ));
            app.advance().expect("float drag up");
            // The drop eases the pane onto its cell from where the pointer left it.
            struct FloatSurface {
                origin: tui_lipan::host::PixelPoint,
                corner_radius: f32,
                opacity: f32,
                shadow_clip: Option<tui_lipan::host::PixelRect>,
            }
            let float_surface = |frame: &tui_lipan::host::PresentationFrame<'_>, what: &str| {
                let surface = frame
                    .surfaces
                    .iter()
                    .skip(1)
                    .find(|s| s.shadow.is_some())
                    .unwrap_or_else(|| panic!("floating pane lost its shadowed surface {what}"));
                FloatSurface {
                    origin: surface.origin,
                    corner_radius: surface.corner_radius,
                    opacity: surface.opacity,
                    shadow_clip: surface.shadow_clip,
                }
            };
            {
                let frame = app.frame().expect("drop frame").expect("frame");
                let dropped = float_surface(&frame, "on drop");
                assert_eq!(
                    dropped.origin, float_prev,
                    "a dropped pane must start its settle where the pointer left it"
                );
                let gen_id = frame.generation;
                drop(frame);
                app.presented(gen_id, PresentOutcome::Presented);
            }
            let settle_frames = |app: &mut HostedApp<AppRoot>, what: &str| {
                let mut last = None;
                for _ in 0..10 {
                    app.advance_clock(Duration::from_millis(30));
                    app.advance().expect("settle");
                    if let Some(frame) = app.frame().expect("settle frame") {
                        last = Some(float_surface(&frame, what));
                        let gen_id = frame.generation;
                        drop(frame);
                        app.presented(gen_id, PresentOutcome::Presented);
                    }
                }
                last.expect("a settling frame")
            };
            {
                let settled = settle_frames(&mut app, "at rest");
                assert_ne!(settled.origin, float_prev, "the drop never settled");
                assert_eq!(
                    (settled.origin.x % 10, settled.origin.y % 20),
                    (0, 0),
                    "a settled pane sits on the cell grid, got {:?}",
                    settled.origin
                );
                assert_eq!(
                    settled.corner_radius, 0.0,
                    "a floating pane at rest keeps double border corners"
                );
                assert_eq!(settled.opacity, ACTIVE_OPACITY);
                let clip = settled
                    .shadow_clip
                    .expect("a pane shadow is clipped to the workspace");
                assert!(
                    clip.y + clip.height as i32 <= 34 * 20,
                    "the floating pane's shadow must stay off the workbar on row 34, clip {clip:?}"
                );
            }

            // Focus leaves the floating pane: it turns translucent.
            send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
            send_hosted_key(&mut app, KeyCode::Char('l'), KeyMods::NONE);
            {
                let unfocused = settle_frames(&mut app, "without focus");
                assert!(
                    (unfocused.opacity - crate::config::DEFAULT_FLOATING_INACTIVE_OPACITY).abs()
                        < 1e-3,
                    "a floating pane without focus is translucent, got {}",
                    unfocused.opacity
                );
            }
            send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
            send_hosted_key(&mut app, KeyCode::Char('h'), KeyMods::NONE);
            app.advance_clock(Duration::from_millis(300));
            app.advance().expect("refocus float");
            present_hosted_frame(&mut app);

            // A workspace slide moves the whole page on one surface; the floating pane on it
            // keeps its own surface, shadow and all, for the whole slide.
            for (digit, settle) in [('2', false), ('1', true)] {
                send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
                send_hosted_key(&mut app, KeyCode::Char(digit), KeyMods::NONE);
                let mut sliding_frames = 0;
                for _ in 0..12 {
                    app.advance_clock(Duration::from_millis(16));
                    app.advance().expect("workspace slide");
                    let Some(frame) = app.frame().expect("slide frame") else {
                        continue;
                    };
                    let page_moving = frame
                        .surfaces
                        .iter()
                        .skip(1)
                        .any(|s| s.shadow.is_none() && s.cells.width() >= 100);
                    if page_moving {
                        sliding_frames += 1;
                        assert!(
                            frame.surfaces.iter().any(|s| s.shadow.is_some()),
                            "the floating pane lost its shadow mid-slide"
                        );
                    }
                    let generation = frame.generation;
                    drop(frame);
                    app.presented(generation, PresentOutcome::Presented);
                }
                if settle {
                    assert!(sliding_frames > 0, "the workspace never slid on a surface");
                }
                app.advance_clock(Duration::from_millis(600));
                app.advance().expect("settle slide");
                present_hosted_frame(&mut app);
            }

            // Press near the upper-left corner of the floating pane (using its actual origin) and
            // resize diagonally pixel-by-pixel across more than a full cell height and width.
            let ul_col = (float_prev.x / 10 + 3).clamp(1, 118) as u16;
            let ul_row = (float_prev.y / 20 + 3).clamp(2, 33) as u16;
            app.dispatch(ptr(
                HostPointerKind::Down(MouseButton::Right),
                ul_col,
                ul_row,
                (0, 0),
                KeyMods::ALT,
            ));
            app.advance().expect("resize down");
            present_hosted_frame(&mut app);
            let mut expected_bottom: Option<i32> = None;
            let mut expected_right: Option<i32> = None;
            let mut prev_top: Option<i32> = None;
            for (dcol, sub_x, drow, sub_y) in [
                // Start on a cell boundary, then resize in subcell steps.
                (1u16, 0u16, 1u16, 0u16),
                (1, 2, 1, 2),
                (1, 4, 1, 6),
                (1, 6, 1, 10),
                (1, 8, 1, 14),
                (2, 1, 1, 18),
                (2, 3, 2, 2),
                (2, 5, 2, 8),
                (2, 7, 2, 16),
            ] {
                let col = ul_col + dcol;
                let row = ul_row + drow;
                app.dispatch(ptr(
                    HostPointerKind::Drag(MouseButton::Right),
                    col,
                    row,
                    (sub_x, sub_y),
                    KeyMods::ALT,
                ));
                app.advance().expect("resize float");
                let frame = app.frame().expect("resize frame").expect("frame");
                assert_eq!(
                    float_surface(&frame, "during resize").opacity,
                    ACTIVE_OPACITY
                );
                let top_px = frame.surfaces[1..]
                    .iter()
                    .map(|s| s.clip.y)
                    .min()
                    .expect("surface top");
                let bottom_px = frame.surfaces[1..]
                    .iter()
                    .map(|s| s.clip.y + s.clip.height as i32)
                    .max()
                    .expect("surface bottom");
                let right_px = frame.surfaces[1..]
                    .iter()
                    .map(|s| s.clip.x + s.clip.width as i32)
                    .max()
                    .expect("surface right");
                if let Some(prev) = prev_top {
                    assert!(
                        top_px > prev,
                        "top edge must move smoothly downward: prev={prev}, cur={top_px}"
                    );
                }
                prev_top = Some(top_px);
                if let Some(prev) = expected_bottom {
                    assert_eq!(
                        bottom_px, prev,
                        "bottom edge flickered at ({drow}, {sub_y}): expected {prev}, got {bottom_px}"
                    );
                } else {
                    expected_bottom = Some(bottom_px);
                }
                if let Some(prev) = expected_right {
                    assert_eq!(
                        right_px, prev,
                        "right edge flickered at ({dcol}, {sub_x}): expected {prev}, got {right_px}"
                    );
                } else {
                    expected_right = Some(right_px);
                }
                let gen_id = frame.generation;
                drop(frame);
                app.presented(gen_id, PresentOutcome::Presented);
            }
            app.dispatch(ptr(
                HostPointerKind::Up(MouseButton::Right),
                ul_col + 2,
                ul_row + 2,
                (7, 16),
                KeyMods::ALT,
            ));
            app.advance().expect("resize up");
            present_hosted_frame(&mut app);
            app.advance_clock(Duration::from_millis(600));
            app.advance().expect("settle resize");
            present_hosted_frame(&mut app);

            // Pinning a tiled pane moves it to the pinned layer. Its surface starts afresh there,
            // and must glide over from the tile rather than jump.
            send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
            send_hosted_key(&mut app, KeyCode::Char('l'), KeyMods::NONE);
            app.advance_clock(Duration::from_millis(300));
            app.advance().expect("focus tile");
            present_hosted_frame(&mut app);
            // The floating pane already on screen stays where it is; collect where it sits.
            let mut settled_floats = Vec::new();
            for _ in 0..4 {
                app.advance_clock(Duration::from_millis(16));
                app.advance().expect("before pin");
                let Some(frame) = app.frame().expect("before pin frame") else {
                    continue;
                };
                settled_floats.extend(
                    frame
                        .surfaces
                        .iter()
                        .filter(|s| s.shadow.is_some())
                        .map(|s| s.origin),
                );
                let generation = frame.generation;
                drop(frame);
                app.presented(generation, PresentOutcome::Presented);
            }
            send_hosted_key(&mut app, KeyCode::Char('b'), KeyMods::CTRL);
            send_hosted_key(&mut app, KeyCode::Char('T'), KeyMods::SHIFT);
            let mut pinned_origins = Vec::new();
            for _ in 0..20 {
                app.advance_clock(Duration::from_millis(16));
                app.advance().expect("pin glide");
                let Some(frame) = app.frame().expect("pin frame") else {
                    continue;
                };
                for surface in frame.surfaces.iter().skip(1) {
                    // The newly pinned pane has focus.
                    if surface.shadow.is_some()
                        && surface.opacity == ACTIVE_OPACITY
                        && !settled_floats.contains(&surface.origin)
                        && !pinned_origins.contains(&surface.origin)
                    {
                        pinned_origins.push(surface.origin);
                    }
                }
                let generation = frame.generation;
                drop(frame);
                app.presented(generation, PresentOutcome::Presented);
            }
            assert!(
                pinned_origins.len() >= 3,
                "a newly pinned pane must glide into place, got origins {pinned_origins:?}"
            );
        });
    }

    #[test]
    fn desktop_system_theme_tracks_the_reported_color_scheme() {
        let mut root = AppRoot::default();
        root.config.input.frontend = config::InputFrontend::Desktop;
        root.config.theme.name = "system".into();
        let mut backend = TestBackend::new(root);
        let colors = tui_lipan::HostTerminalColors::from_theme(&ThemePreset::ROZI.theme())
            .expect("rozi resolves to rgb");
        assert!(backend.set_host_terminal_colors(colors).unwrap());
        assert_eq!(
            backend.state().theme.surface.backdrop,
            ThemePreset::ROZI.theme().surface.backdrop,
            "an unreported scheme uses the dark pair"
        );

        assert!(
            backend
                .set_host_color_scheme(tui_lipan::ColorScheme::Light)
                .unwrap()
        );
        assert_eq!(
            backend.state().theme.surface.backdrop,
            ThemePreset::ROZI_LIGHT.theme().surface.backdrop,
            "a light report selects theme.light"
        );

        backend.state_mut().config.theme.name = "nord".into();
        assert!(
            backend
                .set_host_color_scheme(tui_lipan::ColorScheme::Dark)
                .unwrap()
        );
        assert_eq!(
            backend.state().theme.surface.backdrop,
            ThemePreset::parse("nord").unwrap().theme().surface.backdrop,
            "an explicit theme keeps its colors when the OS appearance changes"
        );
    }
}
