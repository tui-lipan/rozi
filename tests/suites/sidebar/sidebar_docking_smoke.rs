use rozi::config::{
    SidebarDockPanel,
    SidebarPosition::{Left, Right},
    SidebarTab, SidebarTabId,
};
use rozi::input::Action;
use rozi::state::SettingsAction;
use rozi::{AppRoot, Msg};
use tui_lipan::{TestBackend, prelude::*};

fn on_stack(test: impl FnOnce() + Send + 'static) {
    rozi::test_support::on_deeper_stack(test);
}

fn backend(
    width: u16,
    height: u16,
    counts: [usize; 2],
    visible: [bool; 2],
) -> TestBackend<AppRoot> {
    rozi::test_support::isolate_user_dirs();
    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(Rect {
        x: 0,
        y: 0,
        w: width,
        h: height,
    });
    let state = backend.state_mut();
    state.config.animations.enabled = false;
    state.config.pane.show_workbar = false;
    state.config.sidebar.tabs.clear();
    for (index, side) in [Left, Right].into_iter().enumerate() {
        let dock = state.config.sidebar.layout.dock_mut(side);
        dock.panels = (0..counts[index])
            .map(|panel| SidebarDockPanel {
                weight: 1.0,
                tabs: vec![format!("{}{}", side.id(), panel + 1)],
            })
            .collect();
        for panel in 0..counts[index] {
            state.config.sidebar.tabs.push(SidebarTab::Launcher {
                name: SidebarTabId::new(format!("{}{}", side.id(), panel + 1)),
                label: format!("{}{}", side.label(), panel + 1),
                entries: Vec::new(),
                env: Vec::new(),
            });
        }
    }
    state.sidebar.shown = visible;
    state.sidebar.apply_configured_panels(&state.config.sidebar);
    backend.render();
    backend
}

#[test]
fn dock_panel_combinations_share_geometry_and_render_expected_bars() {
    on_stack(|| {
        for visible in [[false, false], [true, false], [false, true], [true, true]] {
            for left in 1..=3 {
                for right in 1..=3 {
                    for width in [24, 40, 80, 120, 180] {
                        let mut b = backend(width, 30, [left, right], visible);
                        let tree = b.capture_ui_snapshot().to_markdown();
                        assert_eq!(
                            tree.matches("DraggableTabBar").count(),
                            usize::from(visible[0]) * left + usize::from(visible[1]) * right,
                            "{visible:?} {left}/{right} {width}\n{tree}"
                        );
                        assert!(b.state().content_viewport(b.viewport()).w >= 20);
                        let grid = b.capture_frame().to_fixed_grid_lines();
                        assert_eq!(grid.len(), 30);
                        if width >= 120 {
                            assert_eq!(grid.iter().any(|row| row.contains("Left1")), visible[0]);
                            assert_eq!(grid.iter().any(|row| row.contains("Right1")), visible[1]);
                        }
                        let saved = b.state().config.sidebar.layout.clone();
                        b.set_viewport(Rect {
                            x: 0,
                            y: 0,
                            w: 20,
                            h: 10,
                        });
                        b.render();
                        b.set_viewport(Rect {
                            x: 0,
                            y: 0,
                            w: width,
                            h: 30,
                        });
                        b.render();
                        assert_eq!(b.state().config.sidebar.layout, saved);
                    }
                }
            }
        }
    });
}

#[test]
fn tabs_picker_toggles_visibility_without_moving_tabs_or_closing() {
    on_stack(|| {
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(120, 30, [2, 2], [true, false]);
        let location = b.state().config.sidebar.layout.location("left1");
        b.state_mut()
            .config
            .sidebar
            .layout
            .place("missing.extension", Right, 1);
        b.state_mut()
            .config
            .sidebar
            .layout
            .hidden
            .push("missing.extension".into());
        b.dispatch(Msg::SettingsActivate(SettingsAction::SidebarTabs))
            .unwrap();
        b.render();
        for hidden in [true, false] {
            b.send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
                .unwrap();
            assert_eq!(
                b.state()
                    .config
                    .sidebar
                    .layout
                    .hidden
                    .contains(&"left1".into()),
                hidden
            );
            assert_eq!(b.state().config.sidebar.layout.location("left1"), location);
            assert!(b.state().sidebar_manager.is_some());
            assert!(!b.state().sidebar.focused);
            let snapshot = b.capture_ui_snapshot().to_markdown();
            assert!(!snapshot.contains("Locate tab"));
            assert!(!snapshot.contains("layout presets"));
            assert!(snapshot.contains(if hidden { "Disabled" } else { "Enabled" }));
            let grid = b.capture_frame().to_fixed_grid_lines().join("\n");
            let marker = if hidden { "○" } else { "●" };
            assert!(grid.contains(&format!("│ {marker} Left1")), "{grid}");
            assert!(grid.contains("│ – missing.extension"), "{grid}");
        }
        let saved = b.state().config.sidebar.layout.clone();
        b.dispatch(Msg::SidebarManagerActivate("missing.extension".into()))
            .unwrap();
        assert_eq!(b.state().config.sidebar.layout, saved);
        assert!(
            b.capture_ui_snapshot()
                .to_markdown()
                .contains("Unavailable")
        );
        b.dispatch(Msg::SidebarManagerActivate("right:1".into()))
            .unwrap();
        assert_eq!(b.state().config.sidebar.layout.location("left1"), location);
        b.dispatch(Msg::SidebarManagerBack).unwrap();
        assert!(b.state().sidebar_manager.is_none());
    });
}

#[test]
fn global_toggle_restores_the_dock_combination_and_stale_events_are_ignored() {
    on_stack(|| {
        let mut b = backend(120, 30, [3, 3], [true, true]);
        let epoch = b.state().sidebar.layout_epoch;
        b.state_mut()
            .config
            .sidebar
            .layout
            .hidden
            .push("left2".into());
        let state = b.state_mut();
        state.sidebar.apply_configured_panels(&state.config.sidebar);
        b.dispatch(Msg::SidebarUiEvent {
            epoch,
            event: Box::new(Msg::SidebarTabSelected { panel: 0, index: 1 }),
        })
        .unwrap();
        assert_eq!(
            b.state().sidebar.active_tab(),
            Some(&SidebarTabId::new("left1"))
        );
        b.dispatch(Msg::RunAction(Action::ToggleSidebar)).unwrap();
        b.render();
        assert_eq!(b.state().content_viewport(b.viewport()).w, 120);
        assert_eq!(b.state().sidebar.shown, [false, false]);
        assert_eq!(b.state().sidebar.restore, [true, true]);
        b.dispatch(Msg::RunAction(Action::ToggleSidebar)).unwrap();
        b.render();
        assert_eq!(b.state().content_viewport(b.viewport()).w, 56);
    });
}

#[test]
fn dual_three_panel_terminal_snapshot() {
    on_stack(|| {
        let b = backend(100, 24, [3, 3], [true, true]);
        let grid = b.capture_frame().to_fixed_grid_lines().join("\n") + "\n";
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/sidebar/dual-three-panels.txt");
        if std::env::var_os("ROZI_UPDATE_DOCKING_SNAPSHOTS").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &grid).unwrap();
        }
        assert_eq!(grid, std::fs::read_to_string(path).unwrap());
    });
}

fn mouse(
    x: u16,
    y: u16,
    kind: tui_lipan::core::event::MouseKind,
) -> tui_lipan::core::event::MouseEvent {
    tui_lipan::core::event::MouseEvent {
        x,
        y,
        kind,
        mods: tui_lipan::core::event::KeyMods::NONE,
    }
}

#[test]
fn dragging_one_dock_preserves_the_other_docks_unconstrained_preference() {
    on_stack(|| {
        use tui_lipan::core::event::{MouseButton, MouseKind};
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(100, 24, [1, 1], [true, true]);
        b.state_mut().config.sidebar.layout.left.width = 32;
        b.state_mut().config.sidebar.layout.right.width = 60;
        b.render();
        for (kind, x) in [
            (MouseKind::Down(MouseButton::Left), 31),
            (MouseKind::Drag(MouseButton::Left), 25),
            (MouseKind::Up(MouseButton::Left), 25),
        ] {
            b.send_mouse(mouse(x, 10, kind)).unwrap();
            b.render();
        }
        assert_eq!(b.state().config.sidebar.layout.left.width, 26);
        assert_eq!(b.state().config.sidebar.layout.right.width, 60);
    });
}

#[test]
fn native_drag_transfers_a_tab_into_an_empty_panel_in_the_other_dock() {
    on_stack(|| {
        use tui_lipan::core::event::{MouseButton, MouseKind};
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(120, 24, [2, 1], [true, true]);
        b.render();
        // Start dragging Left1 from the left dock so the right dock reveals its "New panel" zone.
        b.send_mouse(mouse(3, 0, MouseKind::Down(MouseButton::Left)))
            .unwrap();
        b.send_mouse(mouse(3, 2, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        b.render();
        let grid = b.capture_frame().to_fixed_grid_lines();
        let target_y = grid
            .iter()
            .position(|row| row.contains("New panel"))
            .expect("new panel target") as u16;
        for (kind, x, y) in [
            (MouseKind::Drag(MouseButton::Left), 95, target_y),
            (MouseKind::Up(MouseButton::Left), 95, target_y),
        ] {
            b.send_mouse(mouse(x, y, kind)).unwrap();
            b.render();
        }
        assert_eq!(
            b.state().config.sidebar.layout.location("left1"),
            Some((Right, 1))
        );
        assert!(!b.state().sidebar.focused);
    });
}

#[test]
fn one_held_drag_keeps_the_same_tab_through_repeated_panel_transfers() {
    on_stack(|| {
        use tui_lipan::core::event::{MouseButton, MouseKind};
        let _config = rozi::test_support::lock_config_file();
        for over_body in [false, true] {
            let mut b = backend(120, 24, [2, 2], [true, true]);
            assert!(b.state_mut().sidebar.transfer_tab(2, 1, 0, 1));
            assert!(b.state_mut().sidebar.transfer_tab(3, 1, 0, 2));
            b.render();
            let grid = b.capture_frame().to_fixed_grid_lines();
            let (source_y, source_row) = grid
                .iter()
                .enumerate()
                .find(|(_, row)| row.contains("Right1"))
                .unwrap();
            let source_x = source_row.find("Right1").unwrap() as u16;
            b.send_mouse(mouse(
                source_x,
                source_y as u16,
                MouseKind::Down(MouseButton::Left),
            ))
            .unwrap();
            for destination in [0, 1, 3, 1, 0, 1] {
                let x = if destination == 3 { 92 } else { 3 };
                let y = if destination == 0 { 0 } else { source_y as u16 }
                    + if over_body { 4 } else { 0 };
                b.send_mouse(mouse(x, y, MouseKind::Drag(MouseButton::Left)))
                    .unwrap();
                b.render();
                assert!(
                    b.state().sidebar.panels[destination]
                        .tabs
                        .contains(&SidebarTabId::new("right1")),
                    "held tab must follow pointer to panel {destination}, body={over_body}"
                );
                assert!(
                    b.state().sidebar.panels[1]
                        .tabs
                        .contains(&SidebarTabId::new("right2")),
                    "another tab must never be transferred instead"
                );
                assert_eq!(
                    b.state()
                        .sidebar
                        .panels
                        .iter()
                        .map(|panel| panel.tabs.len())
                        .sum::<usize>(),
                    4
                );
            }
            b.send_mouse(mouse(3, source_y as u16, MouseKind::Up(MouseButton::Left)))
                .unwrap();
            assert!(!b.state().sidebar.focused);
        }
    });
}

#[test]
fn follower_docks_keep_the_controller_canvas_and_layout_revision() {
    on_stack(|| {
        let mut b = backend(120, 30, [3, 3], [false, false]);
        let mut shared = rozi::state::SharedSessionState::new(1);
        shared.controller = Some(2);
        shared.canonical_canvas = Some((120, 30));
        b.state_mut().current_mut().shared = Some(shared);
        for action in [
            Action::ToggleLeftSidebar,
            Action::ToggleRightSidebar,
            Action::ToggleSidebar,
            Action::ToggleSidebar,
        ] {
            b.dispatch(Msg::RunAction(action)).unwrap();
            b.render();
            let shared = b.state().current().shared.as_ref().unwrap();
            assert_eq!(shared.canonical_canvas, Some((120, 30)));
            assert_eq!(shared.layout_rev, 0);
            assert!(!shared.layout_commit_scheduled);
            assert!(!shared.is_controller());
        }
    });
}

#[test]
fn reordering_within_a_panel_preserves_unavailable_tab_slots() {
    on_stack(|| {
        use tui_lipan::core::event::{KeyCode, KeyEvent, KeyMods};
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(120, 30, [3, 1], [true, false]);
        let state = b.state_mut();
        state.config.sidebar.layout.left.panels[1].tabs =
            vec!["left2".into(), "unavailable.tab".into(), "left3".into()];
        state.config.sidebar.layout.left.panels.truncate(2);
        state.sidebar.apply_configured_panels(&state.config.sidebar);
        state.sidebar.select_panel(1);
        state.sidebar.panels[1].active_tab = Some(SidebarTabId::new("left3"));
        b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
        b.render();
        b.send_key(KeyEvent::new(
            KeyCode::Left,
            KeyMods {
                alt: true,
                ..KeyMods::NONE
            },
        ))
        .unwrap();
        b.render();
        assert_eq!(
            b.state().config.sidebar.layout.left.panels[0].tabs,
            ["left1"]
        );
        assert_eq!(
            b.state().config.sidebar.layout.left.panels[1].tabs,
            ["left3", "unavailable.tab", "left2"]
        );
        assert_eq!(b.state().sidebar.active_panel_index(), 1);
        assert_eq!(
            b.state().sidebar.active_tab(),
            Some(&SidebarTabId::new("left3"))
        );
    });
}

#[test]
fn startup_preferences_apply_on_restart_without_changing_client_visibility() {
    on_stack(|| {
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(120, 30, [2, 2], [true, false]);
        let path = rozi::config::config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[theme]\nname = \"nord\"\n").unwrap();
        for expected in [true, false] {
            b.dispatch(Msg::SettingsActivate(SettingsAction::ToggleSidebarStartup))
                .unwrap();
            assert!(b.state().settings_choice.is_none());
            assert_eq!(b.state().sidebar.shown, [true, false]);
            assert_eq!(b.state().config.sidebar.startup, expected);
            let loaded = rozi::config::load_config();
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
            assert_eq!(loaded.config.sidebar.startup, expected);
            let mut restarted = rozi::state::State::new(loaded.config, Theme::default());
            restarted
                .sidebar
                .initialize_visibility(expected, Some([false, true]));
            assert_eq!(
                restarted.sidebar.shown,
                if expected {
                    [false, true]
                } else {
                    [false, false]
                }
            );
            assert_eq!(restarted.sidebar.restore, [false, true]);
        }
        let saved = std::fs::read_to_string(&path).unwrap();
        for action in [
            Action::ToggleLeftSidebar,
            Action::ToggleRightSidebar,
            Action::ToggleSidebar,
        ] {
            b.dispatch(Msg::RunAction(action)).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
        }
        let before = (b.state().sidebar.shown, b.state().sidebar.restore);
        b.dispatch(Msg::ConfigFileChanged).unwrap();
        assert_eq!((b.state().sidebar.shown, b.state().sidebar.restore), before);
        assert!(saved.contains("name = \"nord\""));
    });
}

#[test]
fn a_layout_save_keeps_tab_definitions_and_unrelated_settings() {
    on_stack(|| {
        let _config = rozi::test_support::lock_config_file();
        rozi::test_support::isolate_user_dirs();
        let path = rozi::config::config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = r#"[theme]
name = "nord"
[sidebar]
tabs = [{ name = "jobs", label = "Jobs", entries = [] }]
startup = true
layout = { right = { width = 41, panels = [{ weight = 0.7, tabs = ["jobs", "missing.extension"] }] }, hidden = ["missing.extension"] }
"#;
        std::fs::write(&path, text).unwrap();
        let original: toml::Value = toml::from_str(text).unwrap();
        let loaded = rozi::config::load_config();
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let mut b = backend(120, 30, [2, 2], [false, false]);
        *b.state_mut() = rozi::state::State::new(loaded.config, Theme::default());
        b.dispatch(Msg::SidebarManagerActivate("jobs".into()))
            .unwrap();
        b.dispatch(Msg::SidebarManagerActivate("jobs".into()))
            .unwrap();
        let saved: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(saved["sidebar"]["startup"].as_bool(), Some(true));
        assert_eq!(saved["sidebar"]["tabs"], original["sidebar"]["tabs"]);
        assert_eq!(saved["theme"], original["theme"]);
        let reloaded = rozi::config::load_config();
        assert!(reloaded.warnings.is_empty(), "{:?}", reloaded.warnings);
        assert_eq!(reloaded.config.sidebar.layout.right.width, 41);
        assert_eq!(
            reloaded.config.sidebar.layout.location("missing.extension"),
            Some((Right, 0))
        );
    });
}

#[test]
fn right_only_startup_focuses_a_mounted_panel_without_revealing_a_hidden_dock() {
    on_stack(|| {
        let mut b = backend(120, 30, [2, 2], [false, true]);
        let mut config = b.state().config.clone();
        config.sidebar.startup = true;
        *b.state_mut() = rozi::state::State::new(config, Theme::default());
        b.state_mut()
            .sidebar
            .initialize_visibility(true, Some([false, true]));
        assert_eq!(b.state().sidebar.active_panel().unwrap().dock, Right);
        b.render();
        b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
        b.render();
        assert!(b.state().sidebar.focused);
        assert!(
            b.focused_key().unwrap().as_ref().contains("right-0"),
            "{:?}",
            b.focused_key()
        );
        b.dispatch(Msg::SidebarBlur).unwrap();
        b.state_mut().sidebar.select_panel(0);
        b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
        b.render();
        assert_eq!(b.state().sidebar.active_panel().unwrap().dock, Right);
        assert!(
            b.focused_key().unwrap().as_ref().contains("right-0"),
            "{:?}",
            b.focused_key()
        );
        assert_eq!(b.state().sidebar.shown, [false, true]);
    });
}

#[test]
fn independent_dock_commands_open_only_the_requested_dock_from_hidden_startup() {
    on_stack(|| {
        for (action, expected) in [
            (Action::ToggleLeftSidebar, [true, false]),
            (Action::ToggleRightSidebar, [false, true]),
        ] {
            let mut b = backend(120, 30, [2, 2], [false, false]);
            let mut config = b.state().config.clone();
            config.sidebar.startup = false;
            *b.state_mut() = rozi::state::State::new(config, Theme::default());
            assert!(!b.state().sidebar_shown());
            b.dispatch(Msg::RunAction(action)).unwrap();
            assert!(b.state().sidebar_shown());
            assert_eq!(b.state().sidebar.shown, expected);
            let frame = b.capture_frame().to_fixed_grid_lines();
            assert_eq!(frame.iter().any(|row| row.contains("Left1")), expected[0]);
            assert_eq!(frame.iter().any(|row| row.contains("Right1")), expected[1]);
        }
    });
}

#[test]
fn hiding_the_last_dock_updates_the_global_restore_combination() {
    on_stack(|| {
        for action in [Action::ToggleLeftSidebar, Action::ToggleRightSidebar] {
            let mut b = backend(120, 30, [2, 2], [true, true]);
            b.dispatch(Msg::RunAction(Action::ToggleSidebar)).unwrap();
            b.dispatch(Msg::RunAction(action)).unwrap();
            assert!(b.state().sidebar_shown());
            assert_eq!(b.state().sidebar.shown.iter().filter(|v| **v).count(), 1);
            b.dispatch(Msg::RunAction(action)).unwrap();
            assert!(!b.state().sidebar_shown());
            b.dispatch(Msg::RunAction(Action::ToggleSidebar)).unwrap();
            assert_eq!(
                b.state().sidebar.shown,
                [
                    action == Action::ToggleLeftSidebar,
                    action == Action::ToggleRightSidebar
                ]
            );
        }
    });
}

#[test]
fn visibility_actions_round_trip_every_shown_and_restore_combination() {
    on_stack(|| {
        for shown in [[false, false], [true, false], [false, true], [true, true]] {
            for restore in [[false, false], [true, false], [false, true], [true, true]] {
                for action in [
                    Action::ToggleSidebar,
                    Action::ToggleLeftSidebar,
                    Action::ToggleRightSidebar,
                ] {
                    let mut b = backend(120, 30, [2, 2], shown);
                    b.state_mut().sidebar.restore = restore;
                    b.dispatch(Msg::RunAction(action)).unwrap();
                    b.dispatch(Msg::RunAction(action)).unwrap();
                    assert_eq!(
                        b.state().sidebar.shown,
                        shown,
                        "{shown:?} {restore:?} {action:?}"
                    );
                }
            }
        }
        let mut b = backend(120, 30, [2, 2], [true, true]);
        b.dispatch(Msg::RunAction(Action::ToggleRightSidebar))
            .unwrap();
        b.dispatch(Msg::RunAction(Action::ToggleLeftSidebar))
            .unwrap();
        assert_eq!(b.state().sidebar.shown, [false, false]);
        assert_eq!(b.state().sidebar.restore, [true, false]);
        b.dispatch(Msg::RunAction(Action::ToggleSidebar)).unwrap();
        assert_eq!(b.state().sidebar.shown, [true, false]);
    });
}

#[test]
fn focus_uses_the_last_panel_on_a_shown_dock_without_reopening_a_hidden_dock() {
    on_stack(|| {
        for (hidden, toggle, shown, target, hidden_panel, key) in [
            (
                Right,
                Action::ToggleRightSidebar,
                [true, false],
                1,
                3,
                "left-1",
            ),
            (
                Left,
                Action::ToggleLeftSidebar,
                [false, true],
                3,
                1,
                "right-1",
            ),
        ] {
            let mut b = backend(120, 30, [2, 2], [true, true]);
            // Real tab-selection callbacks remember the second panel in each dock.
            for panel in [target, hidden_panel] {
                b.dispatch(Msg::SidebarTabSelected { panel, index: 0 })
                    .unwrap();
            }
            b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
            b.dispatch(Msg::SidebarBlur).unwrap();
            b.dispatch(Msg::RunAction(toggle)).unwrap();
            assert_eq!(b.state().sidebar.shown, shown);
            assert_eq!(b.state().sidebar.active_panel().unwrap().dock, hidden);
            b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
            b.render();
            assert_eq!(b.state().sidebar.shown, shown);
            assert_eq!(b.state().sidebar.active_panel_index(), target);
            assert!(b.focused_key().unwrap().as_ref().contains(key));
            assert!(b.state().sidebar.focused);
            let last_toggle = if hidden == Left {
                Action::ToggleRightSidebar
            } else {
                Action::ToggleLeftSidebar
            };
            b.dispatch(Msg::RunAction(last_toggle)).unwrap();
            assert!(!b.state().sidebar.focused);
            b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
            b.render();
            assert_eq!(b.state().sidebar.shown, shown);
            assert_eq!(b.state().sidebar.active_panel_index(), target);
            assert!(b.focused_key().unwrap().as_ref().contains(key));
        }
    });
}

#[test]
fn focus_restores_exactly_the_docks_the_global_toggle_would_show() {
    on_stack(|| {
        for shown in [[false, false], [true, false], [false, true], [true, true]] {
            for restore in [[false, false], [true, false], [false, true], [true, true]] {
                for panel in 0..4 {
                    let mut b = backend(120, 30, [2, 2], shown);
                    b.state_mut().sidebar.restore = restore;
                    b.state_mut().sidebar.select_panel(panel);
                    let expected = if shown == [false, false] {
                        if restore == [false, false] {
                            [true, true]
                        } else {
                            restore
                        }
                    } else {
                        shown
                    };
                    b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
                    b.render();
                    assert_eq!(
                        b.state().sidebar.shown,
                        expected,
                        "{shown:?} {restore:?} {panel}"
                    );
                    let active = b.state().sidebar.active_panel().unwrap();
                    assert!(expected[usize::from(active.dock == Right)]);
                    assert!(b.state().sidebar.focused);
                    assert!(b.focused_key().is_some());
                }
            }
        }
    });
}

#[test]
fn first_show_uses_available_tabs_and_explicit_actions_can_reveal_empty_docks() {
    on_stack(|| {
        for populated in [[true, false], [false, true], [true, true], [false, false]] {
            let mut b = backend(120, 30, [2, 2], [false, false]);
            for panel in &mut b.state_mut().sidebar.panels {
                if !populated[usize::from(panel.dock == Right)] {
                    panel.tabs.clear();
                    panel.active_tab = None;
                }
            }
            b.dispatch(Msg::RunAction(Action::ToggleSidebar)).unwrap();
            assert_eq!(
                b.state().sidebar.shown,
                if populated == [false, false] {
                    [true, false]
                } else {
                    populated
                }
            );
        }
        let mut b = backend(120, 30, [1, 1], [true, false]);
        b.state_mut().config.sidebar.tabs.clear();
        let state = b.state_mut();
        state.sidebar.apply_configured_panels(&state.config.sidebar);
        b.dispatch(Msg::RunAction(Action::ToggleRightSidebar))
            .unwrap();
        assert_eq!(b.state().sidebar.shown, [true, true]);
        assert!(
            b.capture_frame()
                .to_fixed_grid_lines()
                .join("\n")
                .contains("Drag tabs here")
        );
        b.dispatch(Msg::RunAction(Action::ToggleSidebar)).unwrap();
        b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
        assert!(b.state().sidebar.focused);
        assert!(b.focused_key().unwrap().as_ref().contains("left-empty"));
    });
}

#[test]
fn empty_right_dock_takes_focus_and_opens_its_context_menu() {
    on_stack(|| {
        use tui_lipan::core::event::{KeyCode, KeyEvent, MouseButton, MouseKind};

        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(120, 24, [2, 0], [false, true]);
        {
            let state = b.state_mut();
            state.config.sidebar.layout.hidden.push("left2".into());
            state.sidebar.apply_configured_panels(&state.config.sidebar);
        }
        b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
        assert!(b.state().sidebar.focused);
        assert!(b.focused_key().unwrap().as_ref().contains("right-empty"));

        b.dispatch(Msg::RunAction(Action::ToggleLeftSidebar))
            .unwrap();
        b.send_key(KeyEvent::new(KeyCode::Left, KeyMods::CTRL))
            .unwrap();
        b.render();
        assert!(
            b.focused_key()
                .is_some_and(|key| key.as_ref().contains("left-0")),
            "focus={:?}, sidebar mode={}, active panel={:?}",
            b.focused_key(),
            b.state().sidebar.focused,
            b.state()
                .sidebar
                .active_panel()
                .map(|panel| (panel.dock, panel.home))
        );
        b.send_key(KeyEvent::new(KeyCode::Right, KeyMods::CTRL))
            .unwrap();
        b.send_key(KeyEvent::new(KeyCode::Tab, KeyMods::NONE))
            .unwrap();
        assert!(b.focused_key().unwrap().as_ref().contains("right-empty"));
        assert_eq!(b.state().sidebar.shown, [true, true]);
        b.dispatch(Msg::RunAction(Action::ToggleRightSidebar))
            .unwrap();
        assert!(b.focused_key().unwrap().as_ref().contains("left-0"));
        b.dispatch(Msg::RunAction(Action::ToggleRightSidebar))
            .unwrap();
        b.send_key(KeyEvent::new(KeyCode::Right, KeyMods::CTRL))
            .unwrap();
        b.dispatch(Msg::RunAction(Action::ToggleLeftSidebar))
            .unwrap();

        for kind in [
            MouseKind::Down(MouseButton::Right),
            MouseKind::Up(MouseButton::Right),
        ] {
            b.send_mouse(mouse(105, 12, kind)).unwrap();
        }
        let menu = b.capture_frame().to_fixed_grid_lines().join("\n");
        for label in [
            "Show tab",
            "Visible sidebars",
            "Sidebar settings",
            "Hide sidebar",
        ] {
            assert!(menu.contains(label), "missing {label} in:\n{menu}");
        }
        for code in [KeyCode::Right, KeyCode::Enter] {
            b.send_key(KeyEvent::new(code, KeyMods::NONE)).unwrap();
        }
        assert_eq!(
            b.state().config.sidebar.layout.location("left2"),
            Some((Right, 0))
        );
        assert_eq!(b.state().sidebar.shown, [false, true]);
    });
}

#[test]
fn sidebar_mode_uses_directional_focus_and_alt_movement_across_visible_docks() {
    on_stack(|| {
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(140, 36, [3, 3], [true, true]);
        b.state_mut().sidebar.select_panel(1);
        b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
        let key = |code, mods| KeyEvent::new(code, mods);
        b.send_key(key(KeyCode::Left, KeyMods::CTRL)).unwrap();
        assert_eq!(
            b.state().sidebar.active_panel_index(),
            1,
            "left from left does not wrap"
        );
        b.send_key(key(KeyCode::Right, KeyMods::CTRL)).unwrap();
        assert_eq!(b.state().sidebar.active_panel().unwrap().dock, Right);
        assert_eq!(b.state().sidebar.active_panel().unwrap().home, 1);
        let right = b.state().sidebar.active_panel_index();
        b.send_key(key(KeyCode::Right, KeyMods::CTRL)).unwrap();
        assert_eq!(b.state().sidebar.active_panel_index(), right);
        b.send_key(key(KeyCode::Left, KeyMods::ALT)).unwrap();
        assert_eq!(
            b.state().config.sidebar.layout.location("right2"),
            Some((Left, 1))
        );
        assert_eq!(
            b.state().sidebar.active_tab(),
            Some(&SidebarTabId::new("right2"))
        );
        b.send_key(key(KeyCode::Down, KeyMods::ALT)).unwrap();
        assert_eq!(
            b.state().config.sidebar.layout.location("right2"),
            Some((Left, 2))
        );
        // Moving right2 out of Right panel 1 collapsed the emptied panel, leaving Right with 2 panels.
        b.send_key(key(KeyCode::Right, KeyMods::ALT)).unwrap();
        assert_eq!(
            b.state().config.sidebar.layout.location("right2"),
            Some((Right, 1))
        );
        assert!(b.state().sidebar.focused);
        b.send_key(key(KeyCode::Left, KeyMods::CTRL)).unwrap();
        b.dispatch(Msg::RunAction(Action::ToggleRightSidebar))
            .unwrap();
        b.send_key(key(KeyCode::Right, KeyMods::CTRL)).unwrap();
        assert_eq!(b.state().sidebar.active_panel().unwrap().dock, Left);
        b.send_key(key(KeyCode::Right, KeyMods::ALT)).unwrap();
        assert!(
            !b.state().sidebar.shown[1],
            "arrangement does not enable a dock"
        );
        b.send_key(key(KeyCode::Char('?'), KeyMods::SHIFT)).unwrap();
        let help = b.state().keybindings.as_ref().expect("sidebar help");
        assert_eq!(help.tab, rozi::state::HelpTab::Modes);
        assert_eq!(help.query.text(), "sidebar");
    });
}

#[test]
fn moving_a_tab_out_of_overflow_remaps_the_remaining_panel() {
    on_stack(|| {
        use tui_lipan::core::event::{MouseButton, MouseKind};

        let _config = rozi::test_support::lock_config_file();
        for drag in [false, true] {
            let mut b = backend(120, 30, [4, 0], [true, false]);
            let layout = &mut b.state_mut().config.sidebar.layout;
            layout.place("hidden.tab", Left, 2);
            layout.hidden.push("hidden.tab".into());
            if drag {
                let grid = b.capture_frame().to_fixed_grid_lines();
                let y = |tab| grid.iter().position(|row| row.contains(tab)).unwrap() as u16;
                let source = y("Left3");
                let dest = y("Left2");
                for (row, kind) in [
                    (source, MouseKind::Down(MouseButton::Left)),
                    (source + 2, MouseKind::Drag(MouseButton::Left)),
                    (dest, MouseKind::Drag(MouseButton::Left)),
                ] {
                    b.send_mouse(mouse(2, row, kind)).unwrap();
                }
                assert_eq!(b.state().sidebar.panels[2].home, 2);
                b.send_mouse(mouse(2, dest, MouseKind::Up(MouseButton::Left)))
                    .unwrap();
            } else {
                b.state_mut().sidebar.select_panel(2);
                b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
                b.send_key(KeyEvent::new(KeyCode::Up, KeyMods::ALT))
                    .unwrap();
            }
            let state = b.state();
            assert_eq!(state.sidebar.panels[2].home, 3, "drag={drag}");
            assert_eq!(state.sidebar.panels[2].last_home, None);
            assert_eq!(state.sidebar.panels[2].tabs, [SidebarTabId::new("left4")]);
            assert_eq!(
                state.config.sidebar.layout.location("hidden.tab"),
                Some((Left, 2))
            );
        }
    });
}

#[test]
fn moving_into_left_overflow_appends_after_all_its_tabs() {
    on_stack(|| {
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(120, 30, [4, 3], [true, true]);
        b.state_mut().sidebar.select_panel(5);
        b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
        b.send_key(KeyEvent::new(KeyCode::Left, KeyMods::ALT))
            .unwrap();
        assert_eq!(
            b.state().sidebar.panels[2].tabs,
            ["left3", "left4", "right3"].map(SidebarTabId::new)
        );
        assert_eq!(
            b.state().config.sidebar.layout.location("right3"),
            Some((Left, 3))
        );
    });
}

#[test]
fn sidebar_presets_apply_only_on_confirmation_and_settings_regains_focus() {
    on_stack(|| {
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(120, 30, [2, 2], [true, false]);
        let saved = b.state().config.sidebar.layout.clone();
        let mut preset = saved.clone();
        preset.place("left1", Right, 1);
        preset.prune_empty_panels();
        b.state_mut()
            .config
            .sidebar
            .presets
            .push(rozi::config::SidebarLayoutPreset {
                name: "extension.review".into(),
                label: "Review".into(),
                layout: preset.clone(),
            });
        b.state_mut().show_settings = true;
        b.dispatch(Msg::SettingsActivate(SettingsAction::SidebarLayoutPreset))
            .unwrap();
        b.dispatch(Msg::SettingsChoiceSelect(1)).unwrap();
        assert_eq!(b.state().config.sidebar.layout, saved);
        b.dispatch(Msg::SettingsChoiceCancel).unwrap();
        assert_eq!(b.state().config.sidebar.layout, saved);
        b.dispatch(Msg::SettingsActivate(SettingsAction::SidebarLayoutPreset))
            .unwrap();
        b.dispatch(Msg::SettingsChoicePick(1)).unwrap();
        assert_eq!(b.state().config.sidebar.layout, preset);
        assert_eq!(b.state().sidebar.shown, [true, false]);
        assert!(b.state().show_settings);
        assert!(b.state().settings_choice.is_none());
        b.dispatch(Msg::SettingsActivate(SettingsAction::SidebarTabs))
            .unwrap();
        b.dispatch(Msg::SidebarManagerBack).unwrap();
        assert!(b.state().show_settings);
        b.dispatch(Msg::SettingsActivate(SettingsAction::SidebarLayoutPreset))
            .unwrap();
        let path = rozi::config::config_path();
        std::fs::write(path, "[sidebar]\ntabs = [\"panes\"]\n").unwrap();
        b.dispatch(Msg::ConfigFileChanged).unwrap();
        assert!(
            b.state().settings_choice.is_none(),
            "reload cancels stale preset indices"
        );
        let reloaded = b.state().config.sidebar.layout.clone();
        b.dispatch(Msg::SettingsChoicePick(1)).unwrap();
        assert_eq!(b.state().config.sidebar.layout, reloaded);
    });
}

#[test]
fn dragging_a_tab_onto_the_bottom_drop_zone_creates_a_new_panel_up_to_three() {
    on_stack(|| {
        use tui_lipan::core::event::{MouseButton, MouseKind};
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(100, 24, [1, 0], [true, false]);
        {
            let state = b.state_mut();
            for name in ["left2", "left3", "left4", "left5"] {
                state.config.sidebar.tabs.push(SidebarTab::Launcher {
                    name: SidebarTabId::new(name),
                    label: name.to_uppercase(),
                    entries: Vec::new(),
                    env: Vec::new(),
                });
                state.config.sidebar.layout.place(name, Left, 0);
            }
            state.config.sidebar.layout.place("left5", Left, 1);
            state.config.sidebar.layout.hidden.push("left5".into());
            state.config.sidebar.layout.place("missing.tab", Left, 2);
            state.sidebar.apply_configured_panels(&state.config.sidebar);
        }
        b.render();
        assert_eq!(b.state().sidebar.panels.len(), 1);
        assert!(
            !b.capture_frame()
                .to_fixed_grid_lines()
                .iter()
                .any(|row| row.contains("New panel")),
            "drop zone is hidden at rest"
        );

        // Drag the first tab down onto the revealed "New panel" drop zone to create Panel 2.
        b.send_mouse(mouse(2, 0, MouseKind::Down(MouseButton::Left)))
            .unwrap();
        b.send_mouse(mouse(2, 2, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        b.render();
        let during_drag = b.capture_frame().to_fixed_grid_lines();
        assert!(
            during_drag.iter().any(|row| row.contains("New panel")),
            "bottom drop zone appears while dragging:\n{}",
            during_drag.join("\n")
        );
        // Hover and drop on the bottom 3-row drop zone (y = 22).
        b.send_mouse(mouse(10, 22, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        assert_eq!(
            b.state()
                .sidebar
                .tab_drag
                .as_ref()
                .and_then(|d| d.hovered_drop_dock),
            Some(Left)
        );
        b.send_mouse(mouse(10, 22, MouseKind::Up(MouseButton::Left)))
            .unwrap();
        b.render();
        assert!(b.state().sidebar.tab_drag.is_none());
        assert_eq!(b.state().sidebar.panels.len(), 2);
        assert_eq!(
            b.state().sidebar.panels[1].tabs,
            [SidebarTabId::new("left1")]
        );

        // Dragging the sole tab of the bottom panel hides the no-op bottom drop zone.
        let panel2_row = b
            .capture_frame()
            .to_fixed_grid_lines()
            .iter()
            .position(|row| row.contains("Left1"))
            .expect("second panel header row") as u16;
        b.send_mouse(mouse(2, panel2_row, MouseKind::Down(MouseButton::Left)))
            .unwrap();
        b.send_mouse(mouse(2, panel2_row + 2, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        b.render();
        assert!(
            !b.capture_frame()
                .to_fixed_grid_lines()
                .iter()
                .any(|row| row.contains("New panel")),
            "dragging the sole tab of the bottom panel does not show a no-op drop zone"
        );
        // Live transfer leaves the bottom tab bar mounted as the return target.
        b.send_mouse(mouse(2, 0, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        b.render();
        assert!(b.state().sidebar.panels[1].tabs.is_empty());
        let grid = b.capture_frame().to_fixed_grid_lines().join("\n");
        assert!(grid.contains("Drag tabs here"), "{grid}");
        assert!(!grid.contains("New panel"), "{grid}");
        b.send_mouse(mouse(2, panel2_row, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        b.send_mouse(mouse(2, panel2_row, MouseKind::Up(MouseButton::Left)))
            .unwrap();
        b.render();
        assert_eq!(
            b.state().sidebar.panels[1].tabs,
            [SidebarTabId::new("left1")]
        );

        // Create Panel 3 by dragging a tab from Panel 1 onto the bottom drop zone.
        // Revealing the overlay drop zone must not shift Panel 2's tab bar row.
        b.send_mouse(mouse(2, 0, MouseKind::Down(MouseButton::Left)))
            .unwrap();
        b.send_mouse(mouse(2, 2, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        b.render();
        let grid_with_overlay = b.capture_frame().to_fixed_grid_lines();
        assert!(
            grid_with_overlay
                .iter()
                .any(|row| row.contains("New panel")),
            "bottom overlay appears while dragging on a 2-panel dock"
        );
        assert_eq!(
            grid_with_overlay
                .iter()
                .position(|row| row.contains("Left1"))
                .expect("panel 2 tab bar row") as u16,
            panel2_row,
            "overlay drop zone must not shift the second panel's tab bar:\n{}",
            grid_with_overlay.join("\n")
        );
        b.send_mouse(mouse(10, 22, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        b.send_mouse(mouse(10, 22, MouseKind::Up(MouseButton::Left)))
            .unwrap();
        b.render();
        assert_eq!(b.state().sidebar.panels.len(), 3);

        // At the 3-panel cap, dragging from Panel 1 no longer reveals a bottom drop zone.
        b.send_mouse(mouse(2, 0, MouseKind::Down(MouseButton::Left)))
            .unwrap();
        b.send_mouse(mouse(2, 2, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        b.render();
        assert!(
            !b.capture_frame()
                .to_fixed_grid_lines()
                .iter()
                .any(|row| row.contains("New panel")),
            "3-panel cap suppresses the bottom drop zone"
        );
        b.send_mouse(mouse(2, 2, MouseKind::Up(MouseButton::Left)))
            .unwrap();

        let state = b.state_mut();
        let layout = &mut state.config.sidebar.layout;
        assert_eq!(layout.location("left5"), Some((Left, 1)));
        assert_eq!(layout.location("missing.tab"), Some((Left, 2)));
        layout.hidden.clear();
        state.sidebar.apply_configured_panels(&state.config.sidebar);
        assert_eq!(state.sidebar.panels.len(), 3);
        assert_eq!(
            state.sidebar.panels[2].tabs,
            [SidebarTabId::new("left1"), SidebarTabId::new("left2")]
        );
    });
}

#[test]
fn empty_dock_stays_visible_and_accepts_full_height_tab_drops() {
    on_stack(|| {
        use tui_lipan::core::event::{MouseButton, MouseKind};
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(120, 24, [1, 0], [true, true]);
        {
            let state = b.state_mut();
            state.config.sidebar.tabs.push(SidebarTab::Launcher {
                name: SidebarTabId::new("left2"),
                label: "Left2".into(),
                entries: Vec::new(),
                env: Vec::new(),
            });
            state.config.sidebar.layout.place("left2", Left, 0);
            state.sidebar.apply_configured_panels(&state.config.sidebar);
        }
        b.render();
        let resting = b.capture_frame().to_fixed_grid_lines().join("\n");
        assert!(
            resting.contains("Drag tabs here"),
            "empty right dock displays resting placeholder:\n{resting}"
        );

        // Start dragging Left1 from the left dock; the empty right dock switches to Drop tab here.
        b.send_mouse(mouse(2, 0, MouseKind::Down(MouseButton::Left)))
            .unwrap();
        b.send_mouse(mouse(2, 2, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        b.render();
        let dragging = b.capture_frame().to_fixed_grid_lines().join("\n");
        assert!(
            dragging.contains("Drop tab here"),
            "empty right dock switches to full-height drop target while dragging:\n{dragging}"
        );

        // Drag into the right dock (x=105, y=12) and drop.
        b.send_mouse(mouse(105, 12, MouseKind::Drag(MouseButton::Left)))
            .unwrap();
        assert_eq!(
            b.state()
                .sidebar
                .tab_drag
                .as_ref()
                .and_then(|d| d.hovered_drop_dock),
            Some(Right)
        );
        b.send_mouse(mouse(105, 12, MouseKind::Up(MouseButton::Left)))
            .unwrap();
        b.render();
        assert_eq!(
            b.state().config.sidebar.layout.location("left1"),
            Some((Right, 0))
        );
        assert_eq!(b.state().sidebar.panels.len(), 2);
        assert_eq!(b.state().sidebar.panels[1].dock, Right);
        assert_eq!(
            b.state().sidebar.panels[1].tabs,
            [SidebarTabId::new("left1")]
        );
    });
}

#[test]
fn alt_down_creates_panels_below_up_to_three_and_emptying_collapses_them() {
    on_stack(|| {
        use tui_lipan::core::event::{KeyCode, KeyEvent, KeyMods};
        let _config = rozi::test_support::lock_config_file();
        let mut b = backend(100, 24, [1, 0], [true, false]);
        {
            let state = b.state_mut();
            for name in ["left2", "left3", "left4"] {
                state.config.sidebar.tabs.push(SidebarTab::Launcher {
                    name: SidebarTabId::new(name),
                    label: name.to_uppercase(),
                    entries: Vec::new(),
                    env: Vec::new(),
                });
                state.config.sidebar.layout.place(name, Left, 0);
            }
            state.sidebar.apply_configured_panels(&state.config.sidebar);
        }
        b.dispatch(Msg::RunAction(Action::FocusSidebar)).unwrap();
        b.render();
        let alt = KeyMods {
            alt: true,
            ..KeyMods::NONE
        };

        // Alt+Up at the top panel does not create a panel above.
        b.send_key(KeyEvent::new(KeyCode::Up, alt)).unwrap();
        assert_eq!(b.state().sidebar.panels.len(), 1);

        // Alt+Down splits Left1 into Panel 2.
        b.send_key(KeyEvent::new(KeyCode::Down, alt)).unwrap();
        assert_eq!(b.state().sidebar.panels.len(), 2);
        assert_eq!(
            b.state().sidebar.panels[1].tabs,
            [SidebarTabId::new("left1")]
        );

        // Alt+Down on a sole-tab bottom panel is a no-op.
        b.send_key(KeyEvent::new(KeyCode::Down, alt)).unwrap();
        assert_eq!(b.state().sidebar.panels.len(), 2);

        // A hidden tab keeps Panel 2's saved placement when its last visible tab moves up.
        {
            let layout = &mut b.state_mut().config.sidebar.layout;
            layout.place("hidden.tab", Left, 1);
            layout.hidden.push("hidden.tab".into());
        }
        b.send_key(KeyEvent::new(KeyCode::Up, alt)).unwrap();
        assert_eq!(b.state().sidebar.panels.len(), 1);
        assert_eq!(
            b.state().config.sidebar.layout.location("hidden.tab"),
            Some((Left, 1))
        );

        // Split down twice to reach the 3-panel cap; a fourth panel is rejected.
        b.send_key(KeyEvent::new(KeyCode::Down, alt)).unwrap();
        b.send_key(KeyEvent::new(KeyCode::Up, KeyMods::CTRL))
            .unwrap();
        b.send_key(KeyEvent::new(KeyCode::Down, alt)).unwrap();
        // Now Panel 2 has two tabs; split the active tab down into Panel 3.
        b.send_key(KeyEvent::new(KeyCode::Down, alt)).unwrap();
        assert_eq!(b.state().sidebar.panels.len(), 3);

        // Move one more tab from Panel 1 down into Panel 3 so Panel 3 has 2 tabs,
        // then verify Alt+Down stops at the 3-panel cap.
        b.send_key(KeyEvent::new(KeyCode::Up, KeyMods::CTRL))
            .unwrap();
        b.send_key(KeyEvent::new(KeyCode::Up, KeyMods::CTRL))
            .unwrap();
        b.send_key(KeyEvent::new(KeyCode::Down, alt)).unwrap();
        b.send_key(KeyEvent::new(KeyCode::Down, alt)).unwrap();
        assert_eq!(b.state().sidebar.panels.len(), 3);
        assert_eq!(b.state().sidebar.panels[2].tabs.len(), 2);
        b.send_key(KeyEvent::new(KeyCode::Down, alt)).unwrap();
        assert_eq!(b.state().sidebar.panels.len(), 3);
    });
}
