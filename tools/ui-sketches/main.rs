//! Visual reference sketches: headless renders of chrome whose correctness is a colour or layout
//! judgement rather than an assertion, written as PNGs for side-by-side review.
//!
//! These used to be `#[test]` functions with no assertions. They are tools, not regressions, so they
//! live here and run only when asked:
//!
//! ```bash
//! cargo run --features ui-snapshot --example ui_sketches            # list scenarios
//! cargo run --features ui-snapshot --example ui_sketches -- all
//! cargo run --features ui-snapshot --example ui_sketches -- worktree-picker
//! ```
//!
//! Output goes to `target/ui-sketches/`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rozi::config::{SidebarTab, SidebarTabId};
use rozi::git::worktrees::{WorktreeInfo, WorktreeLock};
use rozi::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};
use rozi::session::origin::{SessionOrigin, WorktreeOrigin};
use rozi::session::protocol::WorktreeSession;
use rozi::state::{AlertMode, Pane, WorktreePickerState};
use rozi::{AppRoot, Msg};
use tui_lipan::TestBackend;
use tui_lipan::core::event::{MouseEvent, MouseKind};
use tui_lipan::{FloatRect, KeyMods, Rect};

const SCENARIOS: [(&str, &str, fn()); 26] = [
    (
        "dialogs",
        "one real example of each shared dialog, written beside the rozi-ui skill",
        dialogs,
    ),
    (
        "session-compatibility",
        "in-window version badge, Upgrade session, and capability-disabled actions",
        session_compatibility,
    ),
    (
        "welcome",
        "the first-install card, its words and keys, part 1's wrap-up card, and the reminder",
        welcome,
    ),
    (
        "profile-picker",
        "attached, background, running, inactive, and default profiles",
        profile_picker,
    ),
    (
        "session-picker",
        "All, host browsing, and tab-scoped session search",
        session_picker,
    ),
    (
        "session-picker-hosts",
        "the Hosts tab, a search across sessions and hosts, a connecting, a failed, and an edited host",
        session_picker_hosts,
    ),
    (
        "session-picker-cached-hosts",
        "cached hosts in All without historical host tabs",
        session_picker_cached_hosts,
    ),
    (
        "session-picker-no-results",
        "unmatched local and remote search with contextual recovery actions",
        session_picker_no_results,
    ),
    (
        "session-picker-settings",
        "Sessions opening preference and its choice editor",
        session_picker_settings,
    ),
    (
        "desktop-settings-editors",
        "the desktop font-size and background-opacity editors",
        desktop_settings_editors,
    ),
    (
        "cursor-settings",
        "the Cursor group in General: blink, trail, and the trail style choice",
        cursor_settings,
    ),
    (
        "agent-picker",
        "agent identity, checkout context, and status at three sizes",
        agent_picker,
    ),
    (
        "worktree-detail-dimming",
        "the real Worktrees sidebar with 0%, 20%, 40%, and 60% detail dimming",
        worktree_detail_dimming,
    ),
    (
        "floating-title-caps",
        "floating titlebar caps over dim and decorated terminal text",
        floating_title_caps,
    ),
    (
        "workbar-alerts",
        "workspace-tab alert markers at both ends of the breathe, and hovered",
        workbar_alerts,
    ),
    (
        "sidebar-files",
        "Files tree with global Nerd icons enabled and disabled",
        sidebar_files,
    ),
    (
        "sidebar-sessions",
        "current, background, running, and restorable session labels",
        sidebar_sessions,
    ),
    (
        "sidebar-activity",
        "project headings, two-line agents, and an agent cluster across panes, open and folded",
        sidebar_activity,
    ),
    (
        "sidebar-agents",
        "the Agents tab inbox: blocked, failed, and unread agents, working ones left out",
        sidebar_agents,
    ),
    (
        "sidebar-activity-worktrees",
        "worktrees of one long-named repository beside a lone checkout, both layouts",
        sidebar_activity_worktrees,
    ),
    (
        "sidebar-panes",
        "workspace headings with their panes, programs, and locations",
        sidebar_panes,
    ),
    (
        "sidebar-custom-trees",
        "command and extension-style stream trees with long labels and descriptions",
        sidebar_custom_trees,
    ),
    (
        "sidebar-projects",
        "compact project trees, long branches, status icons, and collapsed rows",
        sidebar_projects,
    ),
    (
        "sidebar-worktrees",
        "the Worktrees sidebar tab with a hovered and an armed row",
        sidebar_worktrees,
    ),
    (
        "sidebar-drop-zones",
        "dynamic sidebar panel drop zones at rest, hovering New panel, and hovering an empty dock",
        sidebar_drop_zones,
    ),
    (
        "worktree-picker",
        "the worktree picker at three sizes, and its new-checkout form",
        worktree_picker,
    ),
];

fn main() {
    let requested: Vec<String> = std::env::args().skip(1).collect();
    if requested.is_empty() {
        println!("usage: ui_sketches <scenario>... | all\n");
        for (name, about, _) in SCENARIOS {
            println!("  {name:<18} {about}");
        }
        return;
    }
    let all = requested.iter().any(|name| name == "all");
    for name in &requested {
        if name != "all" && !SCENARIOS.iter().any(|(known, _, _)| known == name) {
            eprintln!("unknown scenario {name:?}; run without arguments to list them");
            std::process::exit(2);
        }
    }
    rozi::test_support::isolate_user_dirs();
    // Showing a host as connected or connecting starts a real ssh to it, and the names in the
    // sketches may exist on somebody's network. With nothing on PATH none can start.
    // SAFETY: no other thread is running yet.
    unsafe { std::env::set_var("PATH", "") };
    for (name, _, run) in SCENARIOS {
        if all || requested.iter().any(|requested| requested == name) {
            // Rendering the full app tree needs more stack than a default thread has.
            std::thread::Builder::new()
                .stack_size(16 * 1024 * 1024)
                .spawn(run)
                .expect("spawn sketch thread")
                .join()
                .expect("sketch completes");
        }
    }
}

fn write_png(backend: &mut TestBackend<AppRoot>, name: &str) {
    let png = backend
        .capture_ui_snapshot()
        .to_png_default()
        .expect("encode png");
    let dir: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/ui-sketches");
    std::fs::create_dir_all(&dir).expect("create sketch dir");
    let path = dir.join(format!("{name}.png"));
    std::fs::write(&path, png).expect("write png");
    std::fs::write(
        path.with_extension("txt"),
        backend.capture_frame().to_fixed_grid_lines().join("\n"),
    )
    .expect("write rendered grid");
    println!("wrote {}", path.display());
}

/// Where the `dialogs` gallery goes: checked in beside the skill that tells agents to reuse these
/// dialogs, so they can see what each one looks like before building a screen.
const DIALOG_GALLERY: &str = ".agents/skills/rozi-ui/references/dialogs";

/// One representative of each shared dialog, rendered from the production views through the same
/// messages a user's keys send. The text is the grid an agent reads; the PNG keeps colour, the
/// selection pill and the armed state, which text drops.
fn dialogs() {
    use rozi::input::Action;
    use rozi::msg::HostMsg;
    use rozi::session::remote::RemoteTarget;
    use rozi::state::SessionPickerState;
    use tui_lipan::{KeyCode, KeyEvent};

    fn backend() -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(viewport(100, 30));
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.config.animations.picker = rozi::layout::anim::PickerAnimationStyle::Off;
        state.current_mut().session_name = Some("dev".into());
        backend
    }
    fn write(backend: &mut TestBackend<AppRoot>, name: &str) {
        backend.render();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(DIALOG_GALLERY);
        std::fs::create_dir_all(&dir).expect("create the gallery");
        let png = backend
            .capture_ui_snapshot()
            .to_png_default()
            .expect("encode png");
        let path = dir.join(format!("{name}.png"));
        std::fs::write(&path, png).expect("write png");
        // Trailing blanks trimmed: they carry nothing, and Git flags them.
        let lines = backend.capture_frame().to_fixed_grid_lines();
        let mut text: String = lines
            .iter()
            .map(|line| format!("{}\n", line.trim_end()))
            .collect();
        text.truncate(text.trim_end().len());
        text.push('\n');
        std::fs::write(path.with_extension("txt"), text).expect("write text");
        println!("wrote {}", path.display());
    }
    fn session_picker(backend: &mut TestBackend<AppRoot>) {
        let state = backend.state_mut();
        state.show_session_picker = true;
        let host = RemoteTarget::Alias("workbox".into());
        state
            .remote
            .hosts
            .seed(&state.config.remote, std::slice::from_ref(&host), &[], &[]);
        state.remote.hosts.get_mut(&host).unwrap().probe = rozi::state::HostProbe::Reached;
        state.session_picker = Some(SessionPickerState::new(
            [
                ("dev", None, 3),
                ("notes", None, 1),
                ("api", Some("workbox"), 2),
            ]
            .into_iter()
            .map(|(name, host, panes)| DiscoveredSession {
                name: name.into(),
                host: host.map(str::to_string),
                remote_target: host.map(|host| RemoteTarget::Alias(host.into())),
                origin: Default::default(),
                ephemeral: false,
                status: DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes,
                    clients: 0,
                    has_layout: true,
                    effective_protocol: None,
                    rozi_version: None,
                },
            })
            .collect(),
        ));
    }
    let key = |code| KeyEvent::new(code, KeyMods::NONE);

    let mut picker = backend();
    picker
        .dispatch(Msg::RunAction(Action::TogglePalette))
        .unwrap();
    write(&mut picker, "search-picker");

    let mut tabs = backend();
    // Without a command link no monitor starts on the connected host, whose failure would disarm
    // the row. The first message installs it.
    tabs.dispatch(Msg::RefreshPaintLayers).unwrap();
    tabs.state_mut().command_link = None;
    session_picker(&mut tabs);
    write(&mut tabs, "tabbed-picker");
    tabs.send_key(key(KeyCode::Down)).unwrap();
    tabs.send_key(KeyEvent::new(KeyCode::Char('k'), KeyMods::CTRL))
        .unwrap();
    write(&mut tabs, "armed-row");

    let mut prompt = backend();
    prompt.dispatch(Msg::RunAction(Action::RenamePane)).unwrap();
    write(&mut prompt, "text-prompt");

    let mut launcher = backend();
    launcher.state_mut().launcher_picker = Some(rozi::state::LauncherPicker {
        epoch: launcher.state().runtime_epoch,
        agents: Some(Vec::new()),
        query: String::new(),
        selected: None,
        reveal: None,
        pending_delete: None,
        target: None,
        cwd: None,
        project_query: None,
        projects: Vec::new(),
        worktree: None,
    });
    launcher.render();
    launcher
        .send_key(KeyEvent::new(KeyCode::Char('n'), KeyMods::CTRL))
        .unwrap();
    launcher.render();
    launcher.send_key(key(KeyCode::Tab)).unwrap();
    write(&mut launcher, "compact-form");

    let mut dialog = backend();
    // Reset all asks only when there is an override to remove.
    dialog.state_mut().config.key_sources.insert(
        "close".into(),
        rozi::config::KeyOverrideSpec::replace(Vec::new()),
    );
    dialog.dispatch(Msg::RunAction(Action::ToggleHelp)).unwrap();
    dialog.dispatch(Msg::KeybindingResetAll).unwrap();
    write(&mut dialog, "choice-dialog");

    let mut progress = backend();
    let install = rozi::session::remote::AskpassKind::Install {
        probe_epoch: None,
        plan: rozi::session::remote::InstallPlan { downloads: true },
    };
    let session = "install".to_string();
    let question =
        "Host: workbox\nDestination: ~/.local/share/rozi/remote/1.0.0/rozi\nVersion: 1.0.0";
    for msg in [
        Msg::RemoteAskpassPrompt {
            id: 1,
            session: session.clone(),
            attach_epoch: None,
            connect_epoch: None,
            kind: install,
            prompt: question.into(),
        },
        Msg::AnswerRemoteAskpass(true),
        Msg::Host(HostMsg::TaskAdvanced {
            session: session.clone(),
            step: 1,
        }),
        Msg::Host(HostMsg::TaskProgressed {
            session,
            done: 12 << 20,
            total: 20 << 20,
        }),
    ] {
        progress.dispatch(msg).unwrap();
    }
    write(&mut progress, "progress-dialog");

    let mut settings = backend();
    settings
        .dispatch(Msg::RunAction(Action::OpenSettings))
        .unwrap();
    write(&mut settings, "settings-list");

    let mut card = backend();
    card.state_mut().current_mut().session_attached = true;
    card.dispatch(Msg::RunAction(Action::OpenTutorial)).unwrap();
    card.state_mut().tutorial.as_mut().unwrap().stage = rozi::state::TutorialStage::Reference;
    write(&mut card, "card");

    let mut toast = backend();
    toast
        .dispatch(Msg::BackgroundError {
            title: "Could not save the layout",
            message: "The profile file is read-only.".into(),
        })
        .unwrap();
    write(&mut toast, "toast");
}

fn welcome() {
    use rozi::state::TutorialStage;

    for (width, height) in [(140, 42), (80, 24), (60, 18)] {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(viewport(width, height));
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.current_mut().session_attached = true;
        for (name, stage) in [
            ("welcome", TutorialStage::Welcome),
            ("welcome-words", TutorialStage::Reference),
            ("welcome-complete", TutorialStage::Complete),
        ] {
            backend
                .dispatch(Msg::RunAction(rozi::input::Action::OpenTutorial))
                .expect("open the welcome");
            backend.state_mut().tutorial.as_mut().unwrap().stage = stage;
            backend.render();
            write_png(&mut backend, &format!("{name}-{width}x{height}"));
        }
        backend.dispatch(Msg::CloseWelcome).expect("close the card");
        backend.render();
        write_png(&mut backend, &format!("welcome-reminder-{width}x{height}"));
    }
}

fn viewport(width: u16, height: u16) -> Rect {
    Rect {
        x: 0,
        y: 0,
        w: width,
        h: height,
    }
}

fn profile_picker() {
    let mut backend = TestBackend::new(AppRoot::default());
    let state = backend.state_mut();
    state.config.animations.picker = rozi::layout::anim::PickerAnimationStyle::Off;
    state.current_mut().session_name = Some("dev".into());
    state.config.profile.default = Some("dev".into());
    let mut picker = rozi::state::ProfilePickerState::new(
        [
            "dev",
            "review",
            "background",
            "scratch",
            "very-long-profile-name-for-another-project",
        ]
        .into_iter()
        .map(|name| rozi::config::ProfileEntry {
            name: name.into(),
            path: format!("/profiles/{name}.toml").into(),
        })
        .collect(),
    );
    picker.running.insert(
        "review".into(),
        DiscoveredSessionStatus::Running {
            terminal_engine: None,
            panes: 2,
            clients: 0,
            has_layout: true,
            effective_protocol: None,
            rozi_version: None,
        },
    );
    let mut background = rozi::state::Attachment::new();
    background.session_name = Some("background".into());
    background.session_attached = true;
    background.connection = rozi::state::ConnectionState::Connected;
    state.background.insert(1, background);
    state.profile_picker = Some(picker);
    state.show_profile_picker = true;
    if std::env::var_os("TUI_LIPAN_SNAPSHOT_DIAGNOSTIC").is_some() {
        println!(
            "{}",
            backend
                .capture_ui_snapshot_with_options(&tui_lipan::UiSnapshotOptions::diagnostic())
                .to_markdown()
        );
    }
    for (width, height) in [(100, 30), (60, 20)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(&mut backend, &format!("profile-picker-{width}x{height}"));
    }
    backend.state_mut().profile_picker.as_mut().unwrap().input =
        tui_lipan::TextInput::new("review");
    backend.render();
    write_png(&mut backend, "profile-picker-filtered");
}

fn worktree(path: &str, branch: &str, linked: bool, locked: bool) -> WorktreeInfo {
    WorktreeInfo {
        path: path.into(),
        branch: Some(branch.into()),
        detached: false,
        bare: false,
        prunable: false,
        linked,
        lock: locked.then(|| WorktreeLock {
            reason: String::new(),
            stale: false,
        }),
    }
}

fn work_statuses(trees: &[WorktreeInfo]) -> rozi::git::pull_requests::WorktreeStatuses {
    use rozi::git::pull_requests::{PullRequestStatus, WorkStatus, WorktreeStatuses};
    let states = [
        WorkStatus::Passed,
        WorkStatus::Failed,
        WorkStatus::Merged,
        WorkStatus::Running,
        WorkStatus::Open,
        WorkStatus::Draft,
    ];
    WorktreeStatuses {
        checkouts: trees
            .iter()
            .filter(|tree| tree.linked)
            .zip(states)
            .enumerate()
            .map(|(index, (tree, status))| {
                (
                    tree.path.clone(),
                    PullRequestStatus {
                        number: 114 + index as u64,
                        status,
                    },
                )
            })
            .collect(),
        unavailable: false,
        ..Default::default()
    }
}

// --- workbar-alerts --------------------------------------------------------------------------

fn live_pane(id: u32) -> Pane {
    let mut pane = Pane::new(
        id,
        100,
        FloatRect {
            x: 0.0,
            y: 0.0,
            w: 80.0,
            h: 10.0,
        },
    );
    pane.opening = false;
    pane.terminal_active = true;
    pane
}

/// Workspace 1 active and quiet, 2 blocked, 3 finished-unseen: one tab per marker plus an unmarked
/// neighbour, which is what makes "is this subtle enough" answerable at a glance. The pulse chain
/// is armed at the start of the backend's clock.
fn workbar_backend() -> TestBackend<AppRoot> {
    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(viewport(80, 6));
    let state = backend.state_mut();
    state.config.pane.show_workbar = true;
    state.config.workbar.alert.mode = AlertMode::Pulse;
    state.config.animations.enabled = true;
    state.alert_pulse_armed = true;
    state.alert_pulse_armed_at = Duration::ZERO;
    state.alert_pulse_half = rozi::layout::anim::alert_pulse_half_period(state.config.animations);

    state.current_mut().workspaces[0].panes.push(live_pane(10));
    state.current_mut().workspaces[0].focused_pane = Some(10);
    state.current_mut().focused_pane = Some(10);

    let mut blocked = live_pane(11);
    blocked.terminal.reported_status = Some(rozi::session::protocol::PaneStatus {
        value: "blocked".into(),
        reason: None,
        set_at: 0,
    });
    state.current_mut().workspaces[1].panes.push(blocked);

    let mut finished = live_pane(12);
    finished.terminal.finished_unseen = true;
    state.current_mut().workspaces[2].panes.push(finished);

    backend
}

/// `half_periods` is where on the pulse's timeline to capture, in half periods since the chain
/// armed: the tabs breathe by the clock, so the frame is chosen by advancing it.
///
/// `hover_x` puts the mouse over a tab. Hover is the case worth capturing because the hover style
/// layers over whatever the tab already resolved to: an absolute colour there silently discards the
/// alert, and only a rendered frame shows whether it survived.
fn workbar_capture(name: &str, half_periods: u32, hover_x: Option<u16>) {
    let mut backend = workbar_backend();
    backend.render();
    let half = backend.state().alert_pulse_half;
    backend.advance(half * half_periods);
    if let Some(x) = hover_x {
        backend.render();
        backend
            .send_mouse(MouseEvent {
                x,
                y: 0,
                kind: MouseKind::Moved,
                mods: KeyMods::NONE,
            })
            .expect("hover the workbar");
    }
    backend.render();
    write_png(&mut backend, name);
}

fn workbar_alerts() {
    // Blocked runs at the urgent rate and finished at the calm one, so the interesting frames are
    // the three the two rates actually produce together. Both hold their peak until their first
    // fade begins: the urgent one after one half period, reaching its trough after two, and the
    // calm one after two, reaching its trough after four.
    workbar_capture("workbar-alert-both-peak", 0, None);
    workbar_capture("workbar-alert-urgent-trough", 2, None);
    workbar_capture("workbar-alert-both-trough", 4, None);
    // Hovering the blocked tab must lift its colour, not replace it.
    workbar_capture("workbar-alert-hovered", 0, Some(21));
}

// --- sidebar-worktrees -----------------------------------------------------------------------

/// The shape of a real repository: a primary checkout, a sibling with a running session, a nested
/// agent checkout named after its branch, one whose folder differs from its branch, and a locked
/// one whose session can only be restored.
fn sidebar_worktrees() {
    let mut backend = sidebar_worktrees_fixture();
    for (width, height) in [(72, 22), (100, 26), (140, 40)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(&mut backend, &format!("sidebar-worktrees-{width}x{height}"));
    }
    {
        let state = backend.state_mut();
        // The pointer on `feat/login` (header, master, then it) shows what Enter would do.
        state.sidebar.panels[0].hovered_row = Some(2);
        state.sidebar.pending_row_close = Some(rozi::state::SidebarClose::Worktree {
            path: "/home/me/src/rozi/.claude/worktrees/extensions-spinner".into(),
            force: false,
        });
    }
    backend.render();
    write_png(&mut backend, "sidebar-worktrees-armed");
}

fn worktree_detail_dimming() {
    let mut backend = sidebar_worktrees_fixture();
    let mut comparisons = Vec::new();
    for (name, amount) in [
        ("current", 0.0),
        ("light", 0.2),
        ("medium", 0.4),
        ("strong", 0.6),
    ] {
        backend.state_mut().sidebar.worktrees.detail_dim_preview = Some(amount);
        for (width, height) in [(72, 22), (100, 26)] {
            backend.set_viewport(viewport(width, height));
            backend.render();
            write_png(
                &mut backend,
                &format!("worktree-detail-{name}-{width}x{height}"),
            );
            if width == 72 {
                comparisons.push((
                    format!("{name} · {:.0}%", amount * 100.0),
                    backend.capture_frame(),
                ));
            }
        }
    }
    // Assemble captured terminal cells, preserving the real sidebar rendering and colours,
    // while leaving out the empty workspace area for a compact visual comparison.
    let panel_width = 31;
    let height = 16;
    let width = (panel_width + 2) * comparisons.len() as u16 - 2;
    let mut blank = comparisons[0].1.cell(1, 1).clone();
    blank.symbol = " ".into();
    let mut frame = tui_lipan::CapturedFrame {
        viewport: viewport(width, height),
        width,
        height,
        cells: vec![blank; usize::from(width * height)],
        cursor: None,
        images: Vec::new(),
    };
    for (index, (label, sidebar)) in comparisons.iter().enumerate() {
        let offset = index as u16 * (panel_width + 2);
        for (x, ch) in label.chars().enumerate() {
            let cell = &mut frame.cells[usize::from(offset) + x];
            cell.symbol = ch.to_string();
            cell.fg = sidebar.cell(2, 3).fg;
        }
        for y in 0..height - 2 {
            for x in 0..panel_width {
                frame.cells[usize::from((y + 2) * width + offset + x)] = sidebar.cell(x, y).clone();
            }
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-sketches/worktree-detail-comparison.png");
    std::fs::write(
        &path,
        frame.to_png(&tui_lipan::PngOptions::default()).unwrap(),
    )
    .unwrap();
    println!("wrote {}", path.display());
}

fn sidebar_worktrees_fixture() -> TestBackend<AppRoot> {
    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(viewport(100, 26));
    {
        let state = backend.state_mut();
        state.sidebar.shown = [true, false];
        state.config.animations.sidebar = false;
        state.sidebar.panels.truncate(1);
        state.config.sidebar.tabs = vec![SidebarTab::Worktrees];
        state.sidebar.panels[0].tabs = vec![SidebarTabId::new("worktrees")];
        state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("worktrees"));
        let listing = &mut state.sidebar.worktrees;
        listing.source = Some((None, "/home/me/src/rozi".into()));
        listing.loaded = true;
        listing.entries = vec![
            worktree("/home/me/src/rozi", "master", false, false),
            worktree(
                "/home/me/src/rozi-worktrees/feat-login",
                "feat/login",
                true,
                false,
            ),
            worktree(
                "/home/me/src/rozi/.claude/worktrees/extensions-spinner",
                "worktree-extensions-spinner",
                true,
                false,
            ),
            worktree(
                "/home/me/src/rozi/.claude/worktrees/session-fade-duration",
                "fix/config-test-race",
                true,
                false,
            ),
            worktree(
                "/home/me/src/rozi-worktrees/release",
                "release/0.1",
                true,
                true,
            ),
        ];
        listing.statuses = work_statuses(&listing.entries);
        let session = |name: &str, running: bool| WorktreeSession {
            name: name.into(),
            running,
        };
        listing.sessions.insert(
            "/home/me/src/rozi-worktrees/feat-login".into(),
            vec![session("wt-feat-login", true)],
        );
        listing
            .sessions
            .insert("/home/me/src/rozi".into(), vec![session("dev", true)]);
        listing.sessions.insert(
            "/home/me/src/rozi-worktrees/release".into(),
            vec![session("release", false)],
        );
    }
    backend
}

// --- worktree-picker -------------------------------------------------------------------------

/// The shape of a real repository with agent worktrees nested inside it, one of them carrying a
/// session that can be restored.
/// Keys come before any host is opened, and `update_level` after: a key would also deliver the
/// failure of the connection opening a host starts.
fn session_picker_hosts() {
    use rozi::msg::HostMsg;
    use rozi::session::remote::RemoteTarget;
    use rozi::state::{ConnectStage, HostProbe, SessionPickerState};

    let alias = |name: &str| RemoteTarget::Alias(name.into());
    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(viewport(100, 30));
    let state = backend.state_mut();
    state.config.animations.enabled = false;
    state.config.animations.picker = rozi::layout::anim::PickerAnimationStyle::Off;
    state.current_mut().session_name = Some("dev".into());
    let hosts = ["workbox", "buildbox", "laptop"].map(alias);
    state.remote.added_hosts = hosts.to_vec();
    state
        .remote
        .hosts
        .seed(&state.config.remote, &hosts, &[], &[]);
    state.remote.ssh_config_hosts = ["worklab", "staging"].map(alias).to_vec();
    let session = |name: &str, host: Option<&str>, panes| DiscoveredSession {
        name: name.into(),
        host: host.map(str::to_string),
        remote_target: host.map(alias),
        origin: Default::default(),
        ephemeral: false,
        status: DiscoveredSessionStatus::Running {
            terminal_engine: None,
            panes,
            clients: 0,
            has_layout: true,
            effective_protocol: None,
            rozi_version: None,
        },
    };
    let open = |backend: &mut TestBackend<AppRoot>, target: &RemoteTarget| {
        backend
            .update_level(Msg::Host(HostMsg::Open(target.clone())))
            .unwrap();
        backend.state().remote.connection(target).unwrap().epoch
    };
    let shot = |backend: &mut TestBackend<AppRoot>, name: &str| {
        backend.render();
        write_png(backend, &format!("session-picker-hosts-{name}"));
    };

    let state = backend.state_mut();
    state.show_session_picker = true;
    state.session_picker = Some(SessionPickerState::new(vec![
        session("dev", None, 3),
        session("workspace-notes", None, 1),
    ]));
    // Typed rather than set: the search field owns its text while its tab stays open.
    for (query, name) in [
        ("work", "search"),
        ("ssh -p 2222 dev@10.0.0.5", "typed"),
        ("ssh -J jump dev", "refused"),
    ] {
        backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
        backend.render();
        backend.update_level(Msg::SessionPickerTab(0)).unwrap();
        backend.render();
        for character in query.chars() {
            backend
                .send_key(tui_lipan::KeyEvent::new(
                    tui_lipan::KeyCode::Char(character),
                    KeyMods::NONE,
                ))
                .unwrap();
        }
        shot(&mut backend, name);
    }
    // Without a command link no monitor starts on a reached host.
    backend.state_mut().command_link = None;
    backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
    let epoch = open(&mut backend, &hosts[2]);
    backend
        .update_level(Msg::Host(HostMsg::Answered {
            epoch,
            rows: Err("connect to host laptop port 22: Connection timed out".into()),
        }))
        .unwrap();
    shot(&mut backend, "failed");
    let epoch = open(&mut backend, &hosts[0]);
    backend
        .update_level(Msg::Host(HostMsg::Answered {
            epoch,
            rows: Ok(vec![
                session("api", Some("workbox"), 2),
                session("review", Some("workbox"), 4),
            ]),
        }))
        .unwrap();
    assert_eq!(
        backend.state().remote.hosts.get(&hosts[0]).unwrap().probe,
        HostProbe::Reached
    );
    shot(&mut backend, "opened");
    let epoch = open(&mut backend, &hosts[1]);
    backend
        .update_level(Msg::Host(HostMsg::Advanced {
            epoch,
            stage: ConnectStage::FindingRozi,
        }))
        .unwrap();
    shot(&mut backend, "connecting");
    backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
    shot(&mut backend, "tab");
    backend.update_level(Msg::Host(HostMsg::Browse)).unwrap();
    backend.update_level(Msg::Host(HostMsg::Add)).unwrap();
    shot(&mut backend, "form");
}

fn worktree_picker() {
    let mut backend = TestBackend::new(AppRoot::default());
    backend.state_mut().config.animations.picker = rozi::layout::anim::PickerAnimationStyle::Off;
    let mut picker = WorktreePickerState::new("/home/me/src/rozi".into(), None);
    picker.entries = vec![
        worktree("/home/me/src/rozi", "master", false, false),
        worktree(
            "/home/me/src/rozi/.claude/worktrees/extensions-checking-spinner",
            "worktree-extensions-checking-spinner",
            true,
            true,
        ),
        worktree(
            "/home/me/src/rozi/.claude/worktrees/session-fade-duration",
            "fix/config-test-race",
            true,
            false,
        ),
        worktree(
            "/home/me/src/rozi-worktrees/feat-login",
            "feat/login",
            true,
            false,
        ),
    ];
    picker.entries.extend([
        worktree(
            "/home/me/src/rozi-worktrees/floating-drag",
            "fix/follower-floating-drag-live",
            true,
            false,
        ),
        worktree(
            "/home/me/src/rozi-worktrees/keep-links",
            "fix/keep-links-alive-across-suspend",
            true,
            false,
        ),
        worktree(
            "/home/me/src/rozi-worktrees/sidebar",
            "fix/sidebar-mode-polish",
            true,
            false,
        ),
    ]);
    picker.statuses = work_statuses(&picker.entries);
    picker.sessions.push(DiscoveredSession {
        name: "review".into(),
        origin: SessionOrigin {
            worktree: Some(WorktreeOrigin {
                path: "/home/me/src/rozi-worktrees/feat-login".into(),
            }),
            ..Default::default()
        },
        ephemeral: false,
        host: None,
        remote_target: None,
        status: DiscoveredSessionStatus::Restorable,
    });
    picker.selected = 2;
    backend.state_mut().worktree_picker = Some(picker);

    for (width, height) in [(72, 22), (100, 30), (140, 40)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(&mut backend, &format!("worktree-picker-{width}x{height}"));
        let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
        picker.pending_remove = Some(rozi::state::PendingWorktreeRemove {
            path: picker.entries[picker.selected].path.clone(),
            kind: rozi::state::PendingWorktreeRemoveKind::Clean,
        });
        backend.render();
        write_png(
            &mut backend,
            &format!("worktree-picker-armed-{width}x{height}"),
        );
        backend
            .state_mut()
            .worktree_picker
            .as_mut()
            .unwrap()
            .pending_remove = None;
    }

    let (entries, statuses) = {
        let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
        let statuses = std::mem::take(&mut picker.statuses);
        picker.statuses.unavailable = true;
        (picker.entries.clone(), statuses)
    };
    backend.set_viewport(viewport(72, 22));
    backend.render();
    write_png(&mut backend, "worktree-picker-unavailable");
    for (name, error, pending) in [
        ("empty", None, None),
        ("loading", None, Some(999)),
        ("error", Some("Repository unavailable"), None),
    ] {
        let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
        picker.entries.clear();
        picker.pending_list = pending;
        picker.error = error.map(str::to_string);
        backend.render();
        write_png(&mut backend, &format!("worktree-picker-{name}"));
    }
    {
        let picker = backend.state_mut().worktree_picker.as_mut().unwrap();
        picker.entries = entries;
        picker.statuses = statuses;
        picker.error = None;
        picker.pending_list = None;
    }

    backend.dispatch(Msg::WorktreeNew).expect("open the form");
    {
        let form = backend
            .state_mut()
            .worktree_picker
            .as_mut()
            .and_then(|picker| picker.form.as_mut())
            .expect("new-checkout form");
        form.branch.set_text("feat/login".to_string());
        form.path
            .set_text("/home/me/src/rozi/.worktrees/feat-login".to_string());
        form.unignored = Some(".worktrees".into());
    }
    for (width, height) in [(72, 22), (100, 30)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(&mut backend, &format!("worktree-form-{width}x{height}"));
    }
    {
        let form = backend
            .state_mut()
            .worktree_picker
            .as_mut()
            .unwrap()
            .form
            .as_mut()
            .unwrap();
        form.choosing_branch = true;
        form.branch_query.set_text("feat");
        form.branches = vec![
            rozi::git::worktrees::WorktreeBranch {
                name: "feat/current".into(),
                checkout: Some("/home/me/src/rozi".into()),
            },
            rozi::git::worktrees::WorktreeBranch {
                name: "feat/available".into(),
                checkout: None,
            },
        ];
    }
    backend.render();
    write_png(&mut backend, "worktree-branches");
}

fn floating_title_caps() {
    use rozi::layout::tiling::build_dwindle_tree;
    use rozi::pane::chrome::PaneTitlebarMode;
    use tui_lipan::CapStyle;

    for (width, height) in [(48, 12), (80, 24)] {
        for mode in [PaneTitlebarMode::Bar, PaneTitlebarMode::Integrated] {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(viewport(width, height));
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            state.config.pane.show_workbar = false;
            state.config.pane.titlebar = mode;
            state.config.pane.title_style = CapStyle::Half;
            state.config.pane.padding = (0, 0, 0, 0);
            let workspace = &mut state.current_mut().workspaces[0];
            workspace.panes = vec![live_pane(10)];
            workspace.tile_tree =
                build_dwindle_tree(&[10], workspace.start_axis, &workspace.split_ratios);
            backend.render();
            let output = (1..height - 2)
                .map(|row| {
                    format!(
                        "\x1b[{row};1H\x1b[1;2;3;4;7;9m{}",
                        "dimmed output ".repeat(5)
                    )
                })
                .collect::<String>();
            backend.state_mut().current_mut().workspaces[0].panes[0]
                .terminal
                .process_server_output(output.as_bytes());
            let mut floating = live_pane(11);
            floating.floating = true;
            floating.floating_rect = FloatRect {
                x: 8.0,
                y: 4.0,
                w: 28.0,
                h: 6.0,
            };
            floating.set_custom_title("floating cap");
            backend.state_mut().current_mut().workspaces[0]
                .panes
                .push(floating);
            backend.state_mut().current_mut().focused_pane = Some(11);
            backend.state_mut().current_mut().workspaces[0].focused_pane = Some(11);
            backend.render();
            write_png(
                &mut backend,
                &format!("floating-title-caps-{mode:?}-{width}x{height}"),
            );
        }
    }
}

// --- agent-picker ---------------------------------------------------------------------------

fn agent_picker() {
    use rozi::session::protocol::{
        AgentIdentity, AgentRef, DetectedAgent, DetectedAgentState, PaneRef, PublishedRow,
        SessionInstanceId,
    };
    use rozi::state::{AgentLocation, AgentPickerState, AgentPickerTab};

    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.hide_all();
        state.current_mut().session_name = Some("eph-1234".into());
        let mut pane = Pane::new(
            1,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 24.0,
            },
        );
        pane.terminal.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: AgentIdentity::new("claude", "Claude Code").into(),
            state: DetectedAgentState::Working,
        });
        pane.terminal.cwd = Some("/home/me/src/rozi".into());
        pane.terminal.project_root = Some("/home/me/src/rozi".into());
        pane.terminal.git_branch = Some("feat/worktree-work-status".into());
        for (id, title, status) in [
            ("review", "github issue review", "working"),
            ("fix", "fix login redirect", "blocked"),
            ("unicode", "Review 日本語 changes", "idle"),
        ] {
            pane.terminal.published_rows.push(PublishedRow {
                publisher: "sketch".into(),
                kind: rozi::session::protocol::PublisherKind::Agent,
                live_session: None,
                reported: false,
                id: id.into(),
                title: title.into(),
                status: status.into(),
                reason: None,
                active: id == "review",
                work_started_at: None,
                cwd: None,
                project: None,
                native_session: None,
            });
            let incarnation = pane.agents.len() as u64 + 1;
            pane.agents.push(
                AgentRef {
                    pane: PaneRef {
                        session_instance: SessionInstanceId::generate(),
                        pane_id: 1,
                        generation: 0,
                    },
                    slot: Some(rozi::session::protocol::RowKey::new("sketch", id)),
                    incarnation,
                }
                .into(),
            );
        }
        state.current_mut().workspaces[0].panes = vec![pane];
        state.agent_picker = Some(AgentPickerState::new(Some(AgentLocation::Here {
            pane: 1,
            row: Some(rozi::session::protocol::RowKey::new("sketch", "fix")),
        })));
    }
    backend.state_mut().local_agent_snapshot = Some(rozi::session::discovery::LocalAgentSnapshot {
        sessions: Vec::new(),
        projects: Vec::new(),
        agents: vec![rozi::session::protocol::AgentSummary {
            handle: None,
            numbered: false,
            answered: 0,
            held: 0,
            awaiting: 0,
            helper: false,
            background: false,
            follow_ups: None,
            seen: None,
            blocker: None,
            session: "backend".into(),
            reference: AgentRef {
                pane: PaneRef {
                    session_instance: SessionInstanceId::generate(),
                    pane_id: 9,
                    generation: 0,
                },
                slot: None,
                incarnation: 1,
            },
            agent: "codex".into(),
            label: "Codex".into(),
            state: rozi::session::protocol::AgentState::Blocked,
            reason: None,
            task: None,
            completions: 0,
            changed_at: 0,
            screen_title: None,
        }],
    });
    for (width, height) in [(64, 22), (100, 30), (180, 40)] {
        backend.set_viewport(viewport(width, height));
        backend.dispatch(Msg::RefreshPaintLayers).unwrap();
        backend.render();
        write_png(&mut backend, &format!("agent-picker-{width}x{height}"));
    }
    for mode in ["project", "status"] {
        backend.dispatch(Msg::AgentPickerCycleFilter).unwrap();
        for (width, height) in [(64, 22), (100, 30)] {
            backend.set_viewport(viewport(width, height));
            backend.dispatch(Msg::RefreshPaintLayers).unwrap();
            backend.render();
            write_png(
                &mut backend,
                &format!("agent-picker-{mode}-{width}x{height}"),
            );
        }
    }
    backend.dispatch(Msg::AgentPickerCycleFilter).unwrap();
    backend.state_mut().agent_picker.as_mut().unwrap().tab = AgentPickerTab::Session {
        target: None,
        session: "eph-1234".into(),
    };
    for (width, height) in [(64, 22), (100, 30)] {
        backend.set_viewport(viewport(width, height));
        backend.dispatch(Msg::RefreshPaintLayers).unwrap();
        backend.render();
        write_png(
            &mut backend,
            &format!("agent-picker-session-{width}x{height}"),
        );
    }
    backend.state_mut().agent_picker.as_mut().unwrap().tab = AgentPickerTab::Session {
        target: None,
        session: "backend".into(),
    };
    backend.dispatch(Msg::RefreshPaintLayers).unwrap();
    backend.render();
    write_png(&mut backend, "agent-picker-other-session");
    backend.state_mut().agent_picker.as_mut().unwrap().tab = AgentPickerTab::All;
    backend.set_viewport(viewport(180, 40));
    backend.state_mut().current_mut().workspaces[0].panes[0].terminal.published_rows[0].title =
        "Investigate a very long activity title that exceeds the available terminal width and must truncate cleanly".into();
    backend.dispatch(Msg::RefreshPaintLayers).unwrap();
    backend.render();
    write_png(&mut backend, "agent-picker-overflow");
    backend.state_mut().local_agent_snapshot = None;
    for (width, height) in [(64, 22), (100, 30)] {
        backend.set_viewport(viewport(width, height));
        backend.dispatch(Msg::RefreshPaintLayers).unwrap();
        backend.render();
        write_png(
            &mut backend,
            &format!("agent-picker-single-session-{width}x{height}"),
        );
    }
    backend.state_mut().current_mut().workspaces[0]
        .panes
        .clear();
    backend.dispatch(Msg::RefreshPaintLayers).unwrap();
    backend.render();
    write_png(&mut backend, "agent-picker-empty");
}

fn session_picker_cached_hosts() {
    use rozi::session::remote::RemoteTarget;
    use rozi::state::{Attachment, HostProbe, SessionPickerState, SessionPickerTab};
    let mut backend = TestBackend::new(AppRoot::default());
    let workbox = RemoteTarget::Alias("workbox".into());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        *state.current_mut() = Attachment::new();
        state.show_session_picker = true;
        state.remote.hosts.seed(
            &state.config.remote,
            std::slice::from_ref(&workbox),
            &[],
            &[],
        );
        state.session_picker = Some(SessionPickerState::new(
            [
                ("api", None),
                ("docs", Some("workbox")),
                ("backend", Some("laptop")),
            ]
            .into_iter()
            .map(|(name, host)| DiscoveredSession {
                name: name.into(),
                host: host.map(str::to_string),
                remote_target: host.map(|host| RemoteTarget::Alias(host.into())),
                origin: Default::default(),
                ephemeral: false,
                status: DiscoveredSessionStatus::LastSeen { panes: 3 },
            })
            .collect(),
        ));
        state.session_picker.as_mut().unwrap().entries[0].status =
            DiscoveredSessionStatus::Running {
                terminal_engine: None,
                panes: 1,
                clients: 0,
                has_layout: false,
                effective_protocol: None,
                rozi_version: None,
            };
    }
    for connected in [false, true] {
        let state = backend.state_mut();
        state.remote.hosts.get_mut(&workbox).unwrap().probe = if connected {
            HostProbe::Reached
        } else {
            HostProbe::Idle
        };
        state.session_picker.as_mut().unwrap().entries[1].status = if connected {
            DiscoveredSessionStatus::Running {
                terminal_engine: None,
                panes: 2,
                clients: 0,
                has_layout: true,
                effective_protocol: None,
                rozi_version: None,
            }
        } else {
            DiscoveredSessionStatus::LastSeen { panes: 2 }
        };
        for (name, tab) in [
            ("local", SessionPickerTab::Host(None)),
            ("all", SessionPickerTab::All),
        ] {
            let picker = backend.state_mut().session_picker.as_mut().unwrap();
            picker.tab = tab;
            picker.keep_selection_in_tab();
            for (width, height) in [(64, 22), (100, 30)] {
                backend.set_viewport(viewport(width, height));
                backend.render();
                write_png(
                    &mut backend,
                    &format!("session-picker-cached-hosts-{connected}-{name}-{width}x{height}"),
                );
            }
        }
    }
}

fn session_picker() {
    use rozi::session::remote::RemoteTarget;
    use rozi::state::{SessionPickerState, SessionPickerTab};
    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.show_session_picker = true;
        let hosts = ["workbox", "buildbox"].map(|host| RemoteTarget::Alias(host.into()));
        state
            .remote
            .hosts
            .seed(&state.config.remote, &hosts, &[], &[]);
        for target in &hosts {
            state.remote.hosts.get_mut(target).unwrap().probe = rozi::state::HostProbe::Reached;
        }
        state.session_picker = Some(SessionPickerState::new(
            [
                ("dev", None),
                ("dev", Some("workbox")),
                ("backend", Some("buildbox")),
            ]
            .into_iter()
            .map(|(name, host)| DiscoveredSession {
                name: name.into(),
                host: host.map(str::to_string),
                remote_target: host.map(|host| RemoteTarget::Alias(host.into())),
                origin: Default::default(),
                ephemeral: false,
                status: DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes: 3,
                    clients: 1,
                    has_layout: true,
                    effective_protocol: None,
                    rozi_version: None,
                },
            })
            .collect(),
        ));
    }
    backend
        .state_mut()
        .remote
        .killing_sessions
        .push(("dev".into(), RemoteTarget::Alias("workbox".into())));
    backend.state_mut().session_picker.as_mut().unwrap().tab = SessionPickerTab::All;
    for (width, height) in [(64, 22), (100, 30)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(
            &mut backend,
            &format!("session-picker-killing-{width}x{height}"),
        );
    }
    backend.state_mut().remote.killing_sessions.clear();
    for (name, tab, query) in [
        ("all", SessionPickerTab::All, ""),
        (
            "host",
            SessionPickerTab::Host(Some(RemoteTarget::Alias("workbox".into()))),
            "",
        ),
        ("local-search", SessionPickerTab::Host(None), "dev"),
        ("all-search", SessionPickerTab::All, "dev@workbox"),
        (
            "host-search",
            SessionPickerTab::Host(Some(RemoteTarget::Alias("workbox".into()))),
            "dev",
        ),
        (
            "local-search-empty",
            SessionPickerTab::Host(None),
            "dev@workbox",
        ),
    ] {
        let picker = backend.state_mut().session_picker.as_mut().unwrap();
        picker.tab = tab;
        picker.input.set_text("");
        picker.keep_selection_in_tab();
        backend
            .update_level(Msg::SessionPickerQueryChanged(query.into()))
            .unwrap();
        for (width, height) in [(64, 22), (100, 30)] {
            backend.set_viewport(viewport(width, height));
            backend.render();
            write_png(
                &mut backend,
                &format!("session-picker-{name}-{width}x{height}"),
            );
        }
    }
    let url_target = RemoteTarget::Url {
        user: None,
        host: "workbox".into(),
        port: None,
    };
    {
        let state = backend.state_mut();
        let hosts = [RemoteTarget::Alias("workbox".into()), url_target.clone()];
        state
            .remote
            .hosts
            .seed(&state.config.remote, &hosts, &[], &[]);
        for target in &hosts {
            state.remote.hosts.get_mut(target).unwrap().probe = rozi::state::HostProbe::Reached;
        }
    }
    let picker = backend.state_mut().session_picker.as_mut().unwrap();
    let mut url = picker.entries[1].clone();
    url.remote_target = Some(RemoteTarget::Url {
        user: None,
        host: "workbox".into(),
        port: None,
    });
    picker.entries.retain(|entry| entry.name == "dev");
    picker.entries.push(url);
    picker.selected = 0;
    picker.tab = SessionPickerTab::All;
    picker.input.set_text(String::new());
    backend.state_mut().show_session_picker = false;
    backend.render();
    backend.state_mut().show_session_picker = true;
    backend.set_viewport(viewport(120, 30));
    backend.render();
    write_png(&mut backend, "session-picker-colliding-targets");
    backend.state_mut().remote.hosts = Default::default();
    let picker = backend.state_mut().session_picker.as_mut().unwrap();
    picker.entries.retain(|entry| entry.remote_target.is_none());
    picker.tab = SessionPickerTab::Host(None);
    for (width, height) in [(64, 22), (100, 30)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(
            &mut backend,
            &format!("session-picker-local-{width}x{height}"),
        );
    }
}

fn desktop_settings_editors() {
    use rozi::config::InputFrontend;
    use rozi::state::{SettingsAction, SettingsTab};

    for (action, name) in [
        (SettingsAction::DesktopSize, "font-size"),
        (
            SettingsAction::DesktopBackgroundOpacity,
            "background-opacity",
        ),
    ] {
        let mut backend = TestBackend::new(AppRoot::default());
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.config.input.frontend = InputFrontend::Desktop;
        state.config.desktop_font.points = 12.5;
        state.config.desktop_background_opacity = 0.72;
        state.show_session_picker = false;
        state.session_picker = None;
        state.show_settings = true;
        state.settings_navigation.tab = SettingsTab::Desktop;
        backend.set_viewport(viewport(88, 24));
        backend.render();
        backend.dispatch(Msg::SettingsActivate(action)).unwrap();
        for (width, height) in [(88, 24), (52, 16)] {
            backend.set_viewport(viewport(width, height));
            backend.render();
            write_png(&mut backend, &format!("settings-{name}-{width}x{height}"));
        }
    }
}

fn cursor_settings() {
    use rozi::layout::anim::{CursorTrailMode, CursorTrailStyle};
    use rozi::state::SettingsAction::CycleCursorTrailStyle;
    let mut backend = TestBackend::new(AppRoot::default());
    backend.state_mut().config.animations.picker = rozi::layout::anim::PickerAnimationStyle::Off;
    backend.state_mut().config.animations.cursor_trail.mode = CursorTrailMode::Jump;
    backend.state_mut().config.animations.cursor_trail.style = CursorTrailStyle::Smear;
    backend.state_mut().show_settings = true;
    backend.state_mut().settings_navigation.tab = rozi::state::SettingsTab::Motion;
    backend.state_mut().settings_selected = Some(CycleCursorTrailStyle);
    backend.set_viewport(viewport(64, 40));
    backend.render();
    write_png(&mut backend, "cursor-settings-64x40");
    backend
        .update_level(Msg::SettingsActivate(CycleCursorTrailStyle))
        .unwrap();
    backend.render();
    write_png(&mut backend, "cursor-settings-style-choice-64x40");
}

fn session_picker_settings() {
    let mut backend = TestBackend::new(AppRoot::default());
    backend.state_mut().config.animations.enabled = false;
    backend.state_mut().show_session_picker = false;
    backend.state_mut().session_picker = None;
    backend.state_mut().show_settings = true;
    backend.state_mut().settings_navigation.tab = rozi::state::SettingsTab::Sessions;
    backend.state_mut().settings_selected =
        Some(rozi::state::SettingsAction::CycleSessionPickerOpenOn);
    for (width, height) in [(64, 22), (100, 30)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(
            &mut backend,
            &format!("session-picker-settings-{width}x{height}"),
        );
    }
    backend
        .update_level(Msg::SettingsActivate(
            rozi::state::SettingsAction::CycleSessionPickerOpenOn,
        ))
        .unwrap();
    for (width, height) in [(64, 22), (100, 30)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(
            &mut backend,
            &format!("session-picker-opening-choice-{width}x{height}"),
        );
    }
    backend.update_level(Msg::SettingsChoiceCancel).unwrap();
    backend.state_mut().settings_selected = Some(rozi::state::SettingsAction::CycleSessionOnAttach);
    for (width, height) in [(64, 22), (100, 30)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(
            &mut backend,
            &format!("shared-attach-settings-{width}x{height}"),
        );
    }
    backend
        .update_level(Msg::SettingsActivate(
            rozi::state::SettingsAction::CycleSessionOnAttach,
        ))
        .unwrap();
    for (width, height) in [(64, 22), (100, 30)] {
        backend.set_viewport(viewport(width, height));
        backend.render();
        write_png(
            &mut backend,
            &format!("shared-attach-choice-{width}x{height}"),
        );
    }
}

fn session_picker_no_results() {
    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        *state.current_mut() = rozi::state::Attachment::new();
        state.current_mut().session_name = Some(rozi::session::naming::ephemeral_session_name());
        state.current_mut().session_attached = true;
        state.show_session_picker = true;
    }
    for (name, target) in [
        ("local", None),
        (
            "host",
            Some(rozi::session::remote::RemoteTarget::Alias("workbox".into())),
        ),
    ] {
        let mut picker = rozi::state::SessionPickerState::new(Vec::new()).on_tab(target);
        picker.input.set_text("Efefef");
        backend.state_mut().session_picker = Some(picker);
        for (width, height) in [(64, 22), (100, 30)] {
            backend.set_viewport(viewport(width, height));
            backend.render();
            write_png(
                &mut backend,
                &format!("session-picker-no-results-{name}-{width}x{height}"),
            );
        }
    }
}

fn sidebar_custom_trees() {
    let snapshot: rozi::state::SidebarSnapshot = serde_json::from_str(r#"{
        "rows": [
            {"id":"root","label":"Build pipeline","heading":true,"description":"main"},
            {"id":"api","parent":"root","label":"api-integration-and-contract-tests","description":"Running · 42 tests","tone":"working","meta":"3m12s"},
            {"id":"review","parent":"root","label":"review","description":"Waiting for approval","tone":"blocked"},
            {"id":"ui","parent":"root","label":"frontend-production-build","description":"Passed","tone":"success"},
            {"id":"deploys","label":"Deploys","expanded":false},
            {"id":"eu","parent":"deploys","label":"eu-west-1","description":"Failed","tone":"error"},
            {"id":"us","parent":"deploys","label":"us-east-1","description":"Live","tone":"success"}
        ]
    }"#).unwrap();
    for stream in [false, true] {
        let mut backend = TestBackend::new(AppRoot::default());
        let id = SidebarTabId::new("pipeline");
        let (sender, _events) = std::sync::mpsc::sync_channel(64);
        {
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            state.sidebar.shown = [true, false];
            let tab = if stream {
                SidebarTab::Stream {
                    name: id.clone(),
                    label: "Extension".into(),
                }
            } else {
                SidebarTab::Command {
                    name: id.clone(),
                    label: "Command".into(),
                    command: "true".into(),
                    interval_secs: 30,
                    on_click: None,
                    group_prefix: None,
                    env: Vec::new(),
                    format: rozi::config::SidebarCommandFormat::Json,
                }
            };
            state.config.sidebar.tabs = vec![tab];
            state
                .config
                .sidebar
                .layout
                .place(id.as_str(), rozi::config::SidebarPosition::Left, 0);
            state.sidebar.apply_configured_panels(&state.config.sidebar);
            state.sidebar.panels[0].tabs = vec![id.clone()];
            state.sidebar.panels[0].active_tab = Some(id.clone());
            if stream {
                let key = rozi::state::SidebarProducerKey {
                    binding: None,
                    name: None,
                };
                state.sidebar_streams.tabs.entry(id).or_default().insert(
                    key.id(),
                    rozi::state::SidebarProducer {
                        key,
                        extension: Some("pipeline-demo".into()),
                        stream_id: 1,
                        sender,
                        rows: snapshot.rows.clone(),
                        actions: Vec::new(),
                        visible: None,
                        wedged: std::cell::Cell::new(false),
                    },
                );
            } else {
                state.sidebar.command_output.insert(
                    id,
                    rozi::state::SidebarCommandOutput {
                        epoch: 1,
                        rows: Vec::new(),
                        tree: Some(snapshot.rows.clone()),
                        cwd: state.sidebar.command_cwd.clone(),
                    },
                );
            }
        }
        for width in [24, 32, 44] {
            backend.state_mut().config.sidebar.layout.left.width = width;
            backend.set_viewport(viewport(100, 24));
            backend.render();
            write_png(
                &mut backend,
                &format!(
                    "sidebar-{}-tree-{width}",
                    if stream { "extension" } else { "command" }
                ),
            );
        }
    }
}

/// One project with Claude Code publishing four sessions beside a Codex pane, and a second project
/// with one agent: a harness open, then folded with its tally and tinted arrow.
fn sidebar_activity() {
    use rozi::session::protocol::{
        AgentIdentity, AgentRef, DetectedAgent, DetectedAgentState, PaneRef, PaneStatus,
        PublishedRow, PublisherKind, RowKey, SessionInstanceId,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let agent_ref = |pane_id: u32, slot: Option<&str>, incarnation: u64| AgentRef {
        pane: PaneRef {
            session_instance: SessionInstanceId::generate(),
            pane_id,
            generation: 0,
        },
        slot: slot.map(|id| RowKey::new("sessions", id)),
        incarnation,
    };
    let agent_pane = |id: u32, label: &str, status: &str, cwd: &str| {
        let mut pane = live_pane(id);
        pane.terminal.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: AgentIdentity::new(label.to_lowercase(), label).into(),
            state: DetectedAgentState::Idle,
        });
        pane.terminal.reported_status = Some(PaneStatus {
            value: status.to_string(),
            reason: None,
            set_at: now.saturating_sub(180),
        });
        pane.agents = vec![agent_ref(id, None, 1).into()];
        pane.terminal.cwd = Some(cwd.to_string());
        pane
    };
    let session = |id: &str, title: &str, status: &str, active: bool| PublishedRow {
        publisher: "sessions".into(),
        kind: PublisherKind::Agent,
        live_session: None,
        reported: false,
        id: id.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        reason: None,
        active,
        work_started_at: Some(now.saturating_sub(120)),
        cwd: None,
        project: None,
        native_session: None,
    };
    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.shown = [true, false];
        state.config.sidebar.tabs = vec![SidebarTab::activity()];
        state.sidebar.apply_configured_panels(&state.config.sidebar);
        state.sidebar.panels[0].active_tab = Some(SidebarTab::activity().id());
        let mut claude = agent_pane(10, "Claude Code", "idle", "/home/me/src/rozi");
        claude.terminal.published_rows = vec![
            session("a", "fix login redirect", "blocked", false),
            session("b", "github issue review", "working", true),
            session("c", "sidebar audit", "done", false),
            session("d", "notes", "idle", false),
        ];
        claude.agents = ["a", "b", "c", "d"]
            .into_iter()
            .enumerate()
            .map(|(index, slot)| agent_ref(10, Some(slot), index as u64 + 1).into())
            .collect();
        let codex = agent_pane(11, "Codex", "working", "/home/me/src/rozi");
        let opencode = agent_pane(12, "OpenCode", "error", "/home/me/src/tui-lipan");
        // A second Claude Code in the same checkout, on another workspace: its run joins the
        // cluster rather than standing beside it.
        let mut second = agent_pane(13, "Claude Code", "working", "/home/me/src/rozi");
        second.terminal.title = Some("✳ Refactor sidebar".into());
        let workspaces = &mut state.current_mut().workspaces;
        workspaces[0].panes = vec![claude, codex];
        workspaces[1].panes = vec![opencode, second];
        workspaces[0].focused_pane = Some(10);
        state.current_mut().focused_pane = Some(10);
    }
    for width in [28, 36, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.set_viewport(viewport(100, 22));
        backend.render();
        write_png(&mut backend, &format!("sidebar-activity-{width}"));
    }
    backend
        .dispatch(Msg::SidebarRowExpanded {
            panel: 0,
            index: 1,
            expanded: false,
        })
        .expect("fold the harness");
    backend.state_mut().config.sidebar.layout.left.width = 36;
    backend.render();
    write_png(&mut backend, "sidebar-activity-folded");
}

/// The Agents tab: every agent under the checkout it works in. Claude Code runs twice in `rozi`, a
/// blocked session that named its work and said why and a finished run nobody has read, so it
/// clusters; Codex works alone in `tui-lipan`; another session works in `api`, one run failed.
fn sidebar_agents() {
    use rozi::session::protocol::{
        AgentIdentity, AgentRecord, AgentRef, AgentState, AgentSummary, DetectedAgent,
        DetectedAgentState, PaneRef, PaneStatus, ProjectSummary, PublishedRow, PublisherKind,
        RowKey, SessionInstanceId,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let reference = |pane_id: u32, slot: Option<&str>| AgentRef {
        pane: PaneRef {
            session_instance: SessionInstanceId::generate(),
            pane_id,
            generation: 0,
        },
        slot: slot.map(|id| RowKey::new("sessions", id)),
        incarnation: 1,
    };
    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.shown = [true, false];
        state.config.sidebar.tabs = vec![SidebarTab::agents()];
        state.sidebar.apply_configured_panels(&state.config.sidebar);
        state.sidebar.panels[0].active_tab = Some(SidebarTab::agents().id());
        state.current_mut().session_name = Some("dev".into());

        let mut claude = live_pane(10);
        claude.terminal.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: AgentIdentity::new("claude", "Claude Code").into(),
            state: DetectedAgentState::Idle,
        });
        claude.terminal.cwd = Some("/home/me/src/rozi".into());
        claude.terminal.project_root = Some("/home/me/src/rozi".into());
        claude.terminal.git_branch = Some("master".into());
        let session = |id: &str, title: &str, status: &str, reason: Option<&str>| PublishedRow {
            publisher: "sessions".into(),
            kind: PublisherKind::Agent,
            live_session: None,
            reported: false,
            id: id.to_string(),
            title: title.to_string(),
            status: status.to_string(),
            reason: reason.map(str::to_string),
            active: id == "fix",
            work_started_at: Some(now.saturating_sub(200)),
            cwd: None,
            project: None,
            native_session: None,
        };
        claude.terminal.published_rows = vec![
            session(
                "fix",
                "Fix SSH reconnect",
                "blocked",
                Some("Permission required"),
            ),
            session("watch", "Add filesystem watcher", "idle", None),
        ];
        claude.agents = vec![
            reference(10, Some("fix")).into(),
            AgentRecord {
                handle: None,
                answered: 0,
                held: 0,
                awaiting: 0,
                helper: false,
                follow_ups: None,
                seen: None,
                request_task: None,
                task_updated_at_unix_ms: None,
                reference: reference(10, Some("watch")),
                completions: 1,
            },
        ];
        state
            .agent_attention
            .observe_records(&claude.agents, rozi::state::FirstSighting::New);

        let mut codex = live_pane(11);
        codex.terminal.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: AgentIdentity::new("codex", "Codex").into(),
            state: DetectedAgentState::Idle,
        });
        codex.terminal.reported_status = Some(PaneStatus {
            value: "working".into(),
            reason: None,
            set_at: now.saturating_sub(65),
        });
        codex.terminal.cwd = Some("/home/me/src/tui-lipan".into());
        codex.terminal.project_root = Some("/home/me/src/tui-lipan".into());
        codex.terminal.git_branch = Some("fix/cursor-blink".into());
        codex.agents = vec![reference(11, None).into()];
        state.current_mut().workspaces[0].panes = vec![claude, codex];
        state.current_mut().workspaces[0].focused_pane = Some(10);
        state.current_mut().focused_pane = Some(10);

        state.local_agent_snapshot = Some(rozi::session::discovery::LocalAgentSnapshot {
            sessions: Vec::new(),
            agents: vec![
                AgentSummary {
                    handle: None,
                    numbered: false,
                    answered: 0,
                    held: 0,
                    awaiting: 0,
                    helper: false,
                    background: false,
                    follow_ups: None,
                    seen: None,
                    blocker: None,
                    session: "backend".into(),
                    reference: reference(4, Some("review")),
                    agent: "claude".into(),
                    label: "Claude Code".into(),
                    state: AgentState::Working,
                    reason: None,
                    task: Some("Review graphics PR".into()),
                    completions: 0,
                    changed_at: 0,
                    screen_title: None,
                },
                AgentSummary {
                    handle: None,
                    numbered: false,
                    answered: 0,
                    held: 0,
                    awaiting: 0,
                    helper: false,
                    background: false,
                    follow_ups: None,
                    seen: None,
                    blocker: None,
                    session: "backend".into(),
                    reference: reference(5, Some("migrate")),
                    agent: "codex".into(),
                    label: "Codex".into(),
                    state: AgentState::Error,
                    reason: Some("Thread failed".into()),
                    task: Some("Migrate the schema".into()),
                    completions: 0,
                    changed_at: 0,
                    screen_title: None,
                },
            ],
            projects: vec![ProjectSummary {
                session: "backend".into(),
                root: "/srv/api".into(),
                repository: None,
                branch: Some("main".into()),
                panes: vec![4],
                rows: Vec::new(),
            }],
        });
    }
    for width in [28, 36, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.set_viewport(viewport(100, 22));
        backend.render();
        write_png(&mut backend, &format!("sidebar-agents-{width}"));
    }
}

/// Activity headings where the repository name repeats: the branch keeps its room and its tail,
/// and the name shortens to a stub. A lone checkout beside them keeps its name whole. Then the same
/// checkouts with `worktrees = "repository"`: the repository named once, a branch line each, and
/// the lone checkout under its usual heading.
fn sidebar_activity_worktrees() {
    use rozi::session::protocol::{
        AgentIdentity, AgentRef, DetectedAgent, DetectedAgentState, PaneRef, PaneStatus,
        SessionInstanceId,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let agent_pane = |id: u32, label: &str, root: &str, branch: &str| {
        let mut pane = live_pane(id);
        pane.terminal.detected_agent = Some(DetectedAgent {
            blocker: None,
            agent: AgentIdentity::new(label.to_lowercase(), label).into(),
            state: DetectedAgentState::Idle,
        });
        pane.terminal.reported_status = Some(PaneStatus {
            value: "working".into(),
            reason: None,
            set_at: now.saturating_sub(90),
        });
        pane.agents = vec![
            AgentRef {
                pane: PaneRef {
                    session_instance: SessionInstanceId::generate(),
                    pane_id: id,
                    generation: 0,
                },
                slot: None,
                incarnation: 1,
            }
            .into(),
        ];
        pane.terminal.cwd = Some(root.to_string());
        pane.terminal.project_root = Some(root.to_string());
        pane.terminal.git_branch = Some(branch.to_string());
        pane
    };
    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.shown = [true, false];
        state.config.sidebar.tabs = vec![SidebarTab::activity()];
        state.sidebar.apply_configured_panels(&state.config.sidebar);
        state.sidebar.panels[0].active_tab = Some(SidebarTab::activity().id());
        let repo = "/home/me/src/very-long-repository-name";
        let worktree = "/home/me/src/very-long-repository-name/.worktrees/status";
        let primary = agent_pane(10, "Claude Code", repo, "master");
        let mut linked = agent_pane(11, "Claude Code", worktree, "feat/worktree-work-status");
        linked.terminal.repository = Some(repo.to_string());
        let second_worktree = "/home/me/src/very-long-repository-name/.worktrees/ssh";
        let mut second = agent_pane(13, "Codex", second_worktree, "fix/ssh-reconnect");
        second.terminal.repository = Some(repo.to_string());
        let lone = agent_pane(12, "Codex", "/home/me/src/tui-lipan", "fix/cursor-blink");
        state.current_mut().workspaces[0].panes = vec![primary, linked, second, lone];
    }
    for width in [28, 32, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.set_viewport(viewport(100, 24));
        backend.render();
        write_png(&mut backend, &format!("sidebar-activity-worktrees-{width}"));
    }
    backend.state_mut().config.sidebar.tabs = vec![SidebarTab::Activity {
        config: rozi::config::SidebarActivityConfig {
            worktrees: rozi::config::WorktreeLayout::Repository,
            agents: false,
        },
    }];
    for width in [28, 32, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.render();
        write_png(
            &mut backend,
            &format!("sidebar-activity-worktrees-repository-{width}"),
        );
    }
}

/// Two workspaces: the focused one with an editor, an agent, and a build, and a second with one
/// shell, so headings, nesting, and the focused-pane marker all show.
fn sidebar_panes() {
    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.shown = [true, false];
        state.config.sidebar.tabs = vec![SidebarTab::Panes];
        state.sidebar.apply_configured_panels(&state.config.sidebar);
        state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("panes"));
        let pane = |id: u32, title: &str, program: &str, cwd: &str| {
            let mut pane = live_pane(id);
            pane.set_custom_title(title);
            pane.terminal.foreground_program = Some(program.to_string());
            pane.terminal.cwd = Some(cwd.to_string());
            pane
        };
        let workspaces = &mut state.current_mut().workspaces;
        workspaces[0].panes = vec![
            pane(10, "editor", "nvim", "/home/me/src/rozi/src/view"),
            pane(11, "claude", "claude", "/home/me/src/rozi"),
            pane(12, "tests", "cargo", "/home/me/src/rozi"),
        ];
        workspaces[0].focused_pane = Some(10);
        workspaces[1].panes = vec![pane(13, "docs", "zsh", "/home/me/src/tui-lipan/docs")];
        state.current_mut().focused_pane = Some(10);
    }
    for width in [24, 32, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.set_viewport(viewport(100, 20));
        backend.render();
        write_png(&mut backend, &format!("sidebar-panes-{width}"));
    }
}

fn sidebar_drop_zones() {
    use rozi::config::SidebarPosition::{Left, Right};
    use rozi::state::SidebarTabDrag;

    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(viewport(120, 28));
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.shown = [true, true];
        state.sidebar.right_slide.set(1.0);
        state.sidebar.apply_configured_panels(&state.config.sidebar);
    }
    backend.render();
    write_png(&mut backend, "sidebar-drop-zones-resting");

    backend.state_mut().sidebar.tab_drag = Some(SidebarTabDrag {
        tab_id: SidebarTabId::new("panes"),
        hovered_drop_dock: Some(Left),
    });
    backend.render();
    write_png(&mut backend, "sidebar-drop-zones-new-panel-hover");

    backend.state_mut().sidebar.tab_drag = Some(SidebarTabDrag {
        tab_id: SidebarTabId::new("panes"),
        hovered_drop_dock: Some(Right),
    });
    backend.render();
    write_png(&mut backend, "sidebar-drop-zones-empty-dock-hover");
}

fn sidebar_sessions() {
    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.shown = [true, false];
        state.config.sidebar.tabs = vec![SidebarTab::Sessions];
        state.sidebar.apply_configured_panels(&state.config.sidebar);
        state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("sessions"));
        state.current_mut().session_name = Some("dev".into());
        state.sidebar.sessions = ["dev", "review", "build", "saved"]
            .into_iter()
            .map(|name| DiscoveredSession {
                name: name.into(),
                origin: Default::default(),
                status: if name == "saved" {
                    DiscoveredSessionStatus::Restorable
                } else {
                    DiscoveredSessionStatus::Running {
                        terminal_engine: None,
                        panes: 2,
                        clients: 0,
                        has_layout: true,
                        effective_protocol: None,
                        rozi_version: None,
                    }
                },
                ephemeral: false,
                host: None,
                remote_target: None,
            })
            .collect();
        let mut background = rozi::state::Attachment::new();
        background.session_name = Some("review".into());
        background.connection = rozi::state::ConnectionState::Connected;
        state.background.insert(1, background);
    }
    for width in [24, 32, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.set_viewport(viewport(100, 24));
        backend.render();
        write_png(&mut backend, &format!("sidebar-sessions-{width}"));
    }
    backend.state_mut().sidebar.sessions[1].name = "review-with-a-long-session-name".into();
    backend
        .state_mut()
        .background
        .get_mut(&1)
        .unwrap()
        .session_name = Some("review-with-a-long-session-name".into());
    for width in [24, 32, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.render();
        write_png(&mut backend, &format!("sidebar-sessions-long-{width}"));
    }
}

fn sidebar_projects() {
    use rozi::session::discovery::LocalAgentSnapshot;
    use rozi::session::protocol::ProjectSummary;
    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.shown = [true, false];
        state.sidebar.panels.truncate(1);
        state.sidebar.panels[0].tabs = vec![SidebarTabId::new("projects")];
        state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("projects"));
        state.config.sidebar.tabs = vec![SidebarTab::Projects];
        state.current_mut().session_name = Some("eph-sketch".into());
        let mut pane = live_pane(1);
        pane.terminal.project_root = Some("/src/rozi".into());
        pane.terminal.git_branch = Some("feat/cursor-blink".into());
        let mut second = live_pane(3);
        second.terminal.project_root = pane.terminal.project_root.clone();
        second.terminal.git_branch = pane.terminal.git_branch.clone();
        state.current_mut().workspaces[0].panes = vec![pane, second];
        state.current_mut().focused_pane = Some(1);
        state.local_agent_snapshot = Some(LocalAgentSnapshot {
            sessions: Vec::new(),
            agents: Vec::new(),
            projects: vec![ProjectSummary {
                session: "eph-other".into(),
                root: "/src/tui-lipan".into(),
                repository: None,
                branch: Some("fix/cursor-blink".into()),
                panes: vec![2],
                rows: Vec::new(),
            }],
        });
    }
    for width in [24, 32, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.set_viewport(viewport(100, 24));
        backend.render();
        write_png(&mut backend, &format!("sidebar-projects-{width}"));
    }
    backend
        .state_mut()
        .local_agent_snapshot
        .as_mut()
        .unwrap()
        .projects[0]
        .session = "review-with-a-long-session-name".into();
    for width in [24, 32, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.render();
        write_png(
            &mut backend,
            &format!("sidebar-projects-long-session-{width}"),
        );
    }
    {
        let snapshot = backend.state_mut().local_agent_snapshot.as_mut().unwrap();
        snapshot.projects[0].session = "eph-other".into();
        snapshot.projects[0].branch = Some("fix/long-branch-name-with-unicode-修正".into());
        snapshot.agents.push(rozi::session::protocol::AgentSummary {
            handle: None,
            numbered: false,
            answered: 0,
            held: 0,
            awaiting: 0,
            helper: false,
            background: false,
            follow_ups: None,
            seen: None,
            blocker: None,
            session: "eph-other".into(),
            reference: rozi::session::protocol::AgentRef {
                pane: rozi::session::protocol::PaneRef {
                    session_instance: rozi::session::protocol::SessionInstanceId::generate(),
                    pane_id: 2,
                    generation: 0,
                },
                slot: None,
                incarnation: 1,
            },
            agent: "codex".into(),
            label: "Codex".into(),
            state: rozi::session::protocol::AgentState::Blocked,
            reason: None,
            task: None,
            completions: 0,
            changed_at: 0,
            screen_title: None,
        });
    }
    backend.state_mut().config.sidebar.layout.left.width = 32;
    backend.render();
    write_png(&mut backend, "sidebar-projects-status");
    // Mixed work must remain visible even when an unread finish leads the row.
    {
        use rozi::session::protocol::AgentState;
        let state = backend.state_mut();
        let snapshot = state.local_agent_snapshot.as_mut().unwrap();
        snapshot.agents[0].state = AgentState::Working;
        let mut working = snapshot.agents[0].clone();
        working.reference.pane.pane_id = 5;
        let mut finished = snapshot.agents[0].clone();
        finished.reference.pane.pane_id = 6;
        finished.state = AgentState::Idle;
        finished.completions = 1;
        state
            .agent_attention
            .observe(&finished.reference, 0, rozi::state::FirstSighting::Baseline);
        snapshot.agents.extend([working, finished]);
        snapshot.projects[0].panes.extend([5, 6]);
    }
    for width in [24, 32, 44] {
        backend.state_mut().config.sidebar.layout.left.width = width;
        backend.render();
        write_png(&mut backend, &format!("sidebar-projects-mixed-{width}"));
    }
    backend.state_mut().config.sidebar.layout.left.width = 32;

    backend.state_mut().config.nerd_icons = false;
    backend.render();
    write_png(&mut backend, "sidebar-projects-fallback");
    let row = backend
        .capture_frame()
        .to_fixed_grid_lines()
        .iter()
        .position(|line| line.contains("tui-lipan"))
        .expect("project row") as u16;
    for kind in [
        MouseKind::Down(tui_lipan::core::event::MouseButton::Left),
        MouseKind::Up(tui_lipan::core::event::MouseButton::Left),
    ] {
        backend
            .send_mouse(MouseEvent {
                x: 1,
                y: row,
                kind,
                mods: KeyMods::NONE,
            })
            .unwrap();
    }
    for _ in 0..4 {
        backend.render();
        let _ = backend.pump();
    }
    backend.render();
    write_png(&mut backend, "sidebar-projects-collapsed");
    backend.state_mut().current_mut().workspaces[0]
        .panes
        .clear();
    backend.state_mut().local_agent_snapshot = None;
    backend.render();
    write_png(&mut backend, "sidebar-projects-empty");

    // One attached session in two repositories: only the focused pane's session row is active.
    // Keep the keyboard cursor on the other row to review the two independent cues together.
    {
        let state = backend.state_mut();
        let mut first = live_pane(1);
        first.terminal.project_root = Some("/src/rozi".into());
        first.terminal.git_branch = Some("feat/cursor-blink".into());
        let mut second = live_pane(3);
        second.terminal.project_root = Some("/src/tui-lipan".into());
        second.terminal.git_branch = Some("feat/tree-rich-rows".into());
        state.current_mut().workspaces[0].panes = vec![first, second];
        state.current_mut().focused_pane = Some(3);
        state.config.nerd_icons = true;
        state.sidebar.tree_rows_expanded.clear();
    }
    backend.render();
    write_png(&mut backend, "sidebar-projects-shared-session");
    backend
        .dispatch(Msg::RunAction(rozi::input::Action::FocusSidebar))
        .unwrap();
    backend.state_mut().sidebar.panels[0].cursor = 2;
    backend.render();
    write_png(&mut backend, "sidebar-projects-selected");
    backend.state_mut().config.nerd_icons = false;
    backend.render();
    write_png(&mut backend, "sidebar-projects-selected-unicode");
    backend
        .send_key(tui_lipan::KeyEvent::new(
            tui_lipan::KeyCode::Esc,
            KeyMods::NONE,
        ))
        .unwrap();
    backend.render();
    let y = backend
        .capture_frame()
        .to_fixed_grid_lines()
        .iter()
        .position(|line| line.contains("feat/tree-rich-rows"))
        .expect("checkout label is visible") as u16;
    for kind in [
        MouseKind::Moved,
        MouseKind::Down(tui_lipan::core::event::MouseButton::Left),
        MouseKind::Up(tui_lipan::core::event::MouseButton::Left),
    ] {
        backend
            .send_mouse(MouseEvent {
                x: 8,
                y,
                kind,
                mods: KeyMods::NONE,
            })
            .unwrap();
        backend.render();
        if kind == MouseKind::Moved {
            write_png(&mut backend, "sidebar-projects-hover");
        }
    }
    write_png(&mut backend, "sidebar-projects-clicked");
    sidebar_projects_folded_repository(&mut backend);
    sidebar_projects_failed_host(&mut backend);
}

fn sidebar_projects_folded_repository(backend: &mut TestBackend<AppRoot>) {
    backend.state_mut().sidebar.tree_rows_expanded.insert(
        rozi::state::TreeExpansionKey {
            tab: SidebarTabId::new("projects"),
            section: "local".into(),
            row: "repo:/src/tui-lipan".into(),
        },
        false,
    );
    backend.render();
    write_png(backend, "sidebar-projects-current-repository-folded");
}

fn sidebar_projects_failed_host(backend: &mut TestBackend<AppRoot>) {
    use rozi::session::remote::RemoteTarget;
    use rozi::state::HostProbe;

    let target = RemoteTarget::Alias("workbox".into());
    let state = backend.state_mut();
    state.config.nerd_icons = true;
    state.sidebar.tree_rows_expanded.clear();
    state.remote.hosts.seed(
        &state.config.remote,
        std::slice::from_ref(&target),
        &[],
        &[],
    );
    state.remote.hosts.get_mut(&target).unwrap().probe =
        HostProbe::Failed("SSH connection timed out".into());
    backend.render();
    write_png(backend, "sidebar-projects-unreachable-host");
    backend.state_mut().current_mut().workspaces[0]
        .panes
        .clear();
    backend.render();
    write_png(backend, "sidebar-projects-unreachable-host-only");
}

fn sidebar_files() {
    use rozi::config::{SidebarTab, SidebarTabId, SidebarTreeConfig, SidebarTreeView};

    let root = std::env::temp_dir().join(format!("rozi-filetree-sketch-{}", std::process::id()));
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    for file in [
        "Cargo.toml",
        "README.md",
        "docs/components.md",
        "src/main.rs",
        "main.rs",
        "app.ts",
        "style.css",
        "script.sh",
    ] {
        std::fs::write(root.join(file), "// sketch fixture\n").unwrap();
    }
    let mut backend = TestBackend::new(AppRoot::default());
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.show_session_picker = false;
        state.session_picker = None;
        state.sidebar.shown = [true, false];
        let mut config = SidebarTreeConfig::for_view(SidebarTreeView::Files);
        config.show_hidden = false;
        state.config.sidebar.tabs = vec![SidebarTab::Tree {
            view: SidebarTreeView::Files,
            config,
        }];
        state.sidebar.panels[0].tabs = vec![SidebarTabId::new("files")];
        state.sidebar.panels[0].active_tab = Some(SidebarTabId::new("files"));
        state.sidebar.tree_expanded.insert(
            SidebarTabId::new("files"),
            [root.join("docs").to_string_lossy().into_owned()]
                .into_iter()
                .collect(),
        );
        let mut pane = live_pane(1);
        pane.terminal.cwd = Some(root.to_string_lossy().into_owned());
        state.current_mut().workspaces[0].panes = vec![pane];
        state.current_mut().focused_pane = Some(1);
        state.current_mut().workspaces[0].focused_pane = Some(1);
    }
    backend.set_viewport(viewport(100, 30));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        backend.render();
        let _ = backend.pump();
        if backend
            .capture_frame()
            .to_fixed_grid_lines()
            .join("\n")
            .contains("components.md")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "file tree fixture did not load"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    for nerd in [true, false] {
        backend.state_mut().config.nerd_icons = nerd;
        for (width, height) in [(64, 20), (120, 34)] {
            backend.set_viewport(viewport(width, height));
            backend.render();
            write_png(
                &mut backend,
                &format!(
                    "sidebar-files-{}-{width}x{height}",
                    if nerd { "nerd" } else { "unicode" }
                ),
            );
        }
    }
    backend.state_mut().config.nerd_icons = true;
    backend.set_viewport(viewport(100, 30));
    for preset in [
        rozi::state::ThemePreset::parse("dracula").unwrap(),
        rozi::state::ThemePreset::parse("nord").unwrap(),
    ] {
        backend.state_mut().theme = preset.theme();
        backend.render();
        write_png(&mut backend, &format!("sidebar-files-{}", preset.id()));
    }
    std::fs::remove_dir_all(root).unwrap();
}

fn session_compatibility() {
    use std::io::pipe;
    use std::sync::mpsc;

    use rozi::input::Action;
    use rozi::platform::ipc::{IpcConnection, PipedConnection};
    use rozi::session::client::SessionClient;
    use rozi::session::protocol::{
        self, Capabilities, ClientMessage, PROTOCOL_VERSION, ServerMessage, SessionInstanceId,
    };
    use rozi::state::SessionPickerState;

    let (server_reader, client_writer) = pipe().expect("client->server pipe");
    let (client_reader, server_writer) = pipe().expect("server->client pipe");
    let server = std::thread::spawn(move || {
        let mut conn = PipedConnection::from_reader_writer(server_writer, server_reader);
        let _attach: ClientMessage = protocol::read_frame(&mut conn).expect("read client attach");
        protocol::write_frame(
            &mut conn,
            &ServerMessage::Attached {
                capabilities: Some(Capabilities::default()),
                session_instance: SessionInstanceId::generate(),
                protocol_version: PROTOCOL_VERSION,
                effective_protocol: PROTOCOL_VERSION,
                protocol_min: None,
                session: "legacy-work".into(),
                client_id: 1,
                panes: Vec::new(),
                layout_rev: 0,
                layout: None,
                controller: Some(1),
                clients: Vec::new(),
                input_locked: false,
                allow_takeover: true,
                origin: Default::default(),
                rozi_version: Some("0.0.41".into()),
                handoff_claimed: None,
            },
        )
        .expect("send Attached");
        while protocol::read_frame::<_, ClientMessage>(&mut conn).is_ok() {}
    });
    let client_conn = IpcConnection::from_piped(PipedConnection::from_reader_writer(
        client_writer,
        client_reader,
    ));
    let (tx, _rx) = mpsc::channel();
    let (client, _) = SessionClient::from_stream_attached(client_conn, "legacy-work", tx, false)
        .expect("attach client");

    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(viewport(104, 28));
    {
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.current_mut().session_name = Some("legacy-work".into());
        state.current_mut().session_attached = true;
        state.current_mut().session_client = Some(client);
        state.session_picker = Some(SessionPickerState::new(vec![
            DiscoveredSession {
                name: "legacy-work".into(),
                origin: Default::default(),
                status: DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes: 3,
                    clients: 1,
                    has_layout: true,
                    effective_protocol: Some(PROTOCOL_VERSION),
                    rozi_version: Some("0.0.41".into()),
                },
                ephemeral: false,
                host: None,
                remote_target: None,
            },
            DiscoveredSession {
                name: "current-dev".into(),
                origin: Default::default(),
                status: DiscoveredSessionStatus::Running {
                    terminal_engine: None,
                    panes: 2,
                    clients: 0,
                    has_layout: true,
                    effective_protocol: Some(PROTOCOL_VERSION),
                    rozi_version: Some(env!("CARGO_PKG_VERSION").into()),
                },
                ephemeral: false,
                host: None,
                remote_target: None,
            },
            DiscoveredSession {
                name: "ancient-server".into(),
                origin: Default::default(),
                status: DiscoveredSessionStatus::Unknown,
                ephemeral: false,
                host: None,
                remote_target: None,
            },
            DiscoveredSession {
                name: "saved-feature".into(),
                origin: Default::default(),
                status: DiscoveredSessionStatus::Restorable,
                ephemeral: false,
                host: None,
                remote_target: None,
            },
        ]));
        state.show_session_picker = true;
    }
    backend.render();
    write_png(&mut backend, "session-picker-version-badge");

    backend.state_mut().show_session_picker = false;
    backend
        .dispatch(Msg::RunAction(Action::TogglePalette))
        .unwrap();
    for ch in "session".chars() {
        backend
            .send_key(tui_lipan::KeyEvent::new(
                tui_lipan::KeyCode::Char(ch),
                KeyMods::NONE,
            ))
            .unwrap();
    }
    backend.render();
    write_png(&mut backend, "command-palette-upgrade-session");
    backend.dispatch(Msg::ClosePalette).unwrap();

    backend.state_mut().current_mut().session_client = None;
    server.join().expect("server thread");
}
