//! Settings keeps persisted appearance and alert preferences in one searchable grouped list.

use rozi::AppRoot;
use rozi::config::{CopyFeedback, CopyOnSelect, MiddleClickPaste, RightClickClipboardAction};
use rozi::pane::chrome::PaneBorderMode;
use rozi::state::{AlertMode, PaneAlertPaint, SettingsAction, SettingsTab};
use tui_lipan::TestBackend;
use tui_lipan::{CapStyle, KeyCode, KeyEvent, KeyMods, Rect};

/// Isolated per `AGENTS.md`: building a `AppRoot` otherwise resolves the developer's own config
/// and state directories.
fn settings_backend(w: u16, h: u16) -> TestBackend<AppRoot> {
    rozi::test_support::isolate_user_dirs();
    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(Rect { x: 0, y: 0, w, h });
    backend.state_mut().config.animations.picker = rozi::layout::anim::PickerAnimationStyle::Off;
    backend.state_mut().show_settings = true;
    backend.state_mut().settings_navigation.tab = SettingsTab::All;
    backend
}

/// Tall enough that the whole row list clears the fold, so a status string can be asserted against
/// the drawn grid rather than against whatever happens to be scrolled into view.
fn rendered_rows(backend: &mut TestBackend<AppRoot>) -> String {
    backend.render();
    backend.advance(std::time::Duration::from_millis(500));
    backend.capture_frame().to_fixed_grid_lines().join("\n")
}

fn type_query(backend: &mut TestBackend<AppRoot>, query: &str) {
    backend.render();
    for character in query.chars() {
        backend
            .send_key(KeyEvent::new(KeyCode::Char(character), KeyMods::NONE))
            .expect("type settings query");
    }
}

fn group_rows<'a>(frame: &'a str, group: &str, next_group: &str) -> &'a str {
    let start = frame.find(group).expect("rendered group");
    let end = if next_group.is_empty() {
        frame.len()
    } else {
        frame[start..]
            .find(next_group)
            .map(|offset| start + offset)
            .unwrap_or(frame.len())
    };
    &frame[start..end]
}

fn setting_label_matches(line: &str, label: &str) -> bool {
    let Some(pos) = line.find(label) else {
        return false;
    };
    let after = &line[pos + label.len()..];
    after.is_empty() || after.starts_with("  ") || after.starts_with('…')
}

fn setting_row<'a>(frame: &'a str, label: &str) -> &'a str {
    frame
        .lines()
        .find(|line| setting_label_matches(line, label))
        .unwrap_or_else(|| panic!("rendered Settings row `{label}`:\n{frame}"))
}

fn list_body(frame: &str) -> String {
    let lines: Vec<_> = frame.lines().collect();
    let tabs = lines
        .iter()
        .position(|line| {
            line.contains("Appearance")
                && line.contains("Bars")
                && line.contains("Motion")
                && line.contains("Input")
        })
        .unwrap_or_else(|| panic!("settings tab strip:\n{frame}"));
    lines[tabs + 1..].join("\n")
}

fn body_has_group_header(body: &str, name: &str) -> bool {
    body.lines().any(|line| setting_label_matches(line, name))
}

fn list_gap_after_tabs(frame: &str) -> usize {
    list_body(frame)
        .lines()
        .take_while(|line| {
            line.chars()
                .all(|ch| ch.is_whitespace() || matches!(ch, '│' | '▐' | '▌'))
        })
        .count()
}

/// Rendering the full app tree needs more stack than a default test thread has, same as
/// `sidebar_toggle_smoke`.

#[test]
fn settings_marks_multi_value_rows_with_an_ellipsis() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 196);
        let frame = rendered_rows(&mut backend);
        assert!(
            setting_row(&frame, "Which-key").contains("Which-key…"),
            "multi-value rows should mark the compact picker on the label:\n{frame}"
        );
        assert!(
            setting_row(&frame, "Which-key").contains("Short")
                && !setting_row(&frame, "Which-key").contains("Short…"),
            "the current value stays unmarked:\n{frame}"
        );
        assert!(
            setting_row(&frame, "Pane open").contains("Pane open…"),
            "{frame}"
        );
        let animations = setting_row(&frame, "Play animations");
        assert!(
            animations.contains("Enabled") && !animations.contains('…'),
            "two-option rows stay unmarked:\n{animations}"
        );
        let highlight = setting_row(&frame, "Workspace tab paint");
        assert!(
            !highlight.contains('…'),
            "a two-option cycle stays unmarked:\n{highlight}"
        );
        // Without borders only a border-only paint loses its surface; content tints need none.
        backend.state_mut().config.pane.border_mode = PaneBorderMode::None;
        backend.state_mut().config.pane.alert_paint = PaneAlertPaint::Border;
        let disabled = rendered_rows(&mut backend);
        let effect = setting_row(&disabled, "Pane effect");
        assert!(
            effect.contains("Needs pane borders") && !effect.contains('…'),
            "disabled reasons stay unmarked:\n{effect}"
        );
    });
}

#[test]
fn settings_rows_report_their_disabled_reasons() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 196);
        {
            let state = backend.state_mut();
            state.config.pane.border_mode = PaneBorderMode::None;
            state.config.pane.alert_border = AlertMode::Pulse;
            state.config.pane.alert_paint = PaneAlertPaint::Border;
        }
        backend.render();
        let capture = backend.capture_frame();
        let lines = capture.to_fixed_grid_lines();
        let frame = lines.join("\n");
        assert!(
            setting_row(&frame, "Pane effect").contains("Needs pane borders"),
            "{frame}"
        );
        let search = lines
            .iter()
            .position(|line| line.contains("Search settings"))
            .expect("settings search");
        let divider = &lines[search + 1];
        let rule = divider.find('─').expect("search divider");
        let divider_fg = capture.cell(rule as u16, (search + 1) as u16).fg;
        let row = lines
            .iter()
            .position(|line| setting_label_matches(line, "Pane effect"))
            .expect("disabled settings row");
        let label = lines[row].find("Pane effect").expect("disabled label");
        let reason = lines[row]
            .find("Needs pane borders")
            .expect("disabled reason");
        assert_eq!(capture.cell(label as u16, row as u16).fg, divider_fg);
        assert_eq!(capture.cell(reason as u16, row as u16).fg, divider_fg);
        type_query(&mut backend, "pane effect");
        backend
            .dispatch(rozi::Msg::SettingsSelect(SettingsAction::CycleAlertBorder))
            .unwrap();
        key(&mut backend, KeyCode::Enter);
        assert!(backend.state().settings_choice.is_none());
        assert_eq!(backend.state().config.pane.alert_border, AlertMode::Pulse);
    });
}

/// A narrow viewport scrolls both rows out of the unfiltered grid; search must still reach both
/// effect controls in their shared Highlights group.
#[test]
fn settings_keeps_both_effect_rows_on_a_narrow_viewport() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(70, 24);
        backend.state_mut().config.workbar.alert.mode = AlertMode::Off;
        type_query(&mut backend, "attention");
        let frame = rendered_rows(&mut backend);
        assert!(
            frame.contains("Alerts › Highlights"),
            "Highlights group missing:\n{frame}"
        );
        setting_row(&frame, "Pane effect");
        setting_row(&frame, "Workspace tab");
    });
}

#[test]
fn settings_all_keeps_every_control_available() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 240);
        backend
            .state_mut()
            .config
            .sidebar
            .presets
            .push(rozi::config::SidebarLayoutPreset {
                name: "extension.review".into(),
                label: "Review".into(),
                layout: rozi::config::SidebarDockLayout::default(),
            });
        let frame = rendered_rows(&mut backend);
        let rows = SettingsAction::all()
            .filter(|action| action.spec().group.tab() != SettingsTab::Desktop)
            // Desktop-only controls also appear in the Appearance and Input tabs.
            .filter(|action| {
                !matches!(
                    action,
                    SettingsAction::ThemeDark
                        | SettingsAction::ThemeLight
                        | SettingsAction::ToggleCopyToast
                )
            })
            .count();
        assert!(frame.contains(&format!("{rows}/{rows}")), "{frame}");
        assert!(!frame.contains("Font family"), "{frame}");
        assert!(!frame.contains("Show copy toast"), "{frame}");
        assert!(!frame.contains("Detached bar"), "{frame}");
        assert!(!frame.contains("Extensions"), "{frame}");
        let body = list_body(&frame);
        for group in [
            "Appearance",
            "Background",
            "Borders",
            "Titlebar",
            "Pickers",
            "Workbar",
            "Sidebar",
            "Animations",
            "Cursor trail",
            "Input",
            "Clipboard",
            "Alerts",
            "Highlights",
            "Workspace markers",
            "Desktop notifications",
            "Sounds",
            "Sessions",
            "Workspaces",
            "Confirmations",
            "Updates",
        ] {
            assert!(
                body_has_group_header(&body, group),
                "All is missing the {group} header:\n{frame}"
            );
        }
    });
}

#[test]
fn settings_omits_the_inner_header_that_repeats_the_active_tab() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 196);
        for (tab, groups, first_row) in [
            (
                SettingsTab::Appearance,
                &["Background", "Borders", "Titlebar", "Pickers"][..],
                "Theme",
            ),
            (SettingsTab::Bars, &["Workbar", "Sidebar"][..], "Position"),
            (
                SettingsTab::Motion,
                &["Animations", "Cursor trail"][..],
                "Play animations",
            ),
            (SettingsTab::Input, &["Clipboard"][..], "Mouse pointer"),
            (
                SettingsTab::Alerts,
                &[
                    "Highlights",
                    "Workspace markers",
                    "Desktop notifications",
                    "Sounds",
                ][..],
                "Bell urgency",
            ),
            (
                SettingsTab::Sessions,
                &["Workspaces", "Confirmations", "Updates"][..],
                "Startup mode",
            ),
        ] {
            backend.state_mut().settings_navigation.tab = tab;
            let frame = rendered_rows(&mut backend);
            let body = list_body(&frame);
            assert!(
                !body_has_group_header(&body, tab.label()),
                "{tab:?} repeats its tab name:\n{frame}"
            );
            setting_row(&body, first_row);
            for group in groups {
                assert!(
                    body_has_group_header(&body, group),
                    "{tab:?} is missing {group}:\n{frame}"
                );
            }
        }

        type_query(&mut backend, "titlebar");
        let search = rendered_rows(&mut backend);
        assert!(
            search.contains("Appearance › Titlebar"),
            "search dropped the Titlebar breadcrumb:\n{search}"
        );
    });
}

#[test]
fn settings_matches_keybindings_chrome_without_hints() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(80, 30);
        backend.state_mut().settings_selected = Some(SettingsAction::ToggleAnimations);
        let frame = rendered_rows(&mut backend);
        let lines: Vec<_> = frame.lines().collect();
        let search = lines
            .iter()
            .position(|line| line.contains("Search settings"))
            .expect("settings search field");
        let tabs = lines
            .iter()
            .position(|line| {
                line.contains("Appearance")
                    && line.contains("Bars")
                    && line.contains("Motion")
                    && line.contains("Input")
            })
            .expect("settings tab strip");
        assert!(search < tabs, "{frame}");
        assert!(!frame.contains("change Enter"), "{frame}");
        assert!(!frame.contains("←→ change"), "{frame}");
        assert!(
            !frame.contains("previous Left") && !frame.contains("next Right"),
            "{frame}"
        );
    });
}

/// The behavioral group sits last and reads `[session]`, which no other row does.
/// Sidebar chrome lives in its own group, so a shared label with Workbar cannot hide a miswire.
#[test]
fn settings_reports_sidebar_values() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 202);
        {
            let state = backend.state_mut();
            state.sidebar.shown = [true, false];
            state.sidebar.hide_all();
            state.config.sidebar.startup = true;
            state.config.sidebar.background_follows_canvas = true;
            state.config.sidebar.gap = false;
            state.config.sidebar.background = false;
            state.config.sidebar.tab_style = tui_lipan::CapStyle::Round;
            // Distinct modes per surface: one shared status string would pass even if both
            // alert rows read the same config key.
            state.config.pane.alert_border = AlertMode::Static;
            state.config.workbar.alert.mode = AlertMode::Pulse;
            // `[session]` is read by no other row.
            state.config.session.startup = rozi::config::SessionStartup::Last;
            state.config.session.autosave = true;
        }
        let frame = rendered_rows(&mut backend);
        assert!(
            setting_row(&frame, "Pane effect").contains("Static"),
            "pane alert row is misbound:\n{frame}"
        );
        assert!(
            setting_row(&frame, "Workspace tab").contains("Pulse"),
            "workspace alert row is misbound:\n{frame}"
        );
        assert!(
            setting_row(&frame, "Startup mode").contains("Last"),
            "startup row is misbound:\n{frame}"
        );
        assert!(
            setting_row(&frame, "Layout autosave").contains("Enabled"),
            "autosave row is misbound:\n{frame}"
        );
        assert!(
            setting_row(&frame, "Resurrect named sessions").contains("Enabled"),
            "resurrect row is misbound:\n{frame}"
        );
        let workbar = group_rows(&frame, "Workbar", "Sidebar");
        assert!(
            setting_row(workbar, "Position").contains("Top"),
            "workbar position row was overwritten by sidebar:\n{frame}"
        );
        let sidebar = group_rows(&frame, "Sidebar", "Animations");
        assert!(
            setting_row(sidebar, "Open at startup").contains("Enabled"),
            "sidebar startup row is misbound:\n{frame}"
        );
        assert!(
            setting_row(sidebar, "Follows canvas").contains("Enabled"),
            "sidebar backdrop row is misbound:\n{frame}"
        );
        assert!(
            setting_row(sidebar, "Gap").contains("Disabled"),
            "sidebar gap row is misbound:\n{frame}"
        );
        assert!(
            setting_row(sidebar, "Tab bar fill").contains("Disabled"),
            "sidebar tab bar fill row is misbound:\n{frame}"
        );
        assert!(
            setting_row(sidebar, "Tab shape").contains("Round"),
            "sidebar tab shape row is misbound:\n{frame}"
        );
    });
}

/// Search matches each query term against the label or a heading, so a short label under a section
/// still answers to the phrase a user would type for it, with no alias spelling that phrase out.
#[test]
fn settings_search_combines_section_and_row_terms() {
    rozi::test_support::on_large_stack(|| {
        for (query, heading, label) in [
            ("floating border", "Appearance › Borders", "Floating"),
            (
                "focused titlebar",
                "Appearance › Titlebar",
                "Highlight focused",
            ),
            (
                "active pane border",
                "Appearance › Borders",
                "Highlight focused",
            ),
            ("workbar gap", "Bars › Workbar", "Gap"),
            ("idle mark", "Alerts › Workspace markers", "Idle"),
            ("pane animation", "Motion › Animations", "Pane open"),
        ] {
            let mut backend = settings_backend(100, 80);
            type_query(&mut backend, query);
            let frame = rendered_rows(&mut backend);
            let start = frame
                .find(heading)
                .unwrap_or_else(|| panic!("`{query}` lost {heading}:\n{frame}"))
                + heading.len();
            let section = group_rows(&frame[start..], "", "›");
            assert!(
                section
                    .lines()
                    .any(|line| setting_label_matches(line, label)),
                "`{query}` should reach {heading} › {label}:\n{frame}"
            );
        }
    });
}

#[test]
fn settings_filtered_duplicate_labels_keep_their_group_headers() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(80, 30);
        type_query(&mut backend, "blocked");
        let frame = rendered_rows(&mut backend);
        for group in [
            "Alerts › Workspace markers",
            "Desktop notifications",
            "Sounds",
        ] {
            assert!(
                frame.contains(group),
                "filtered Blocked row lost {group} header:\n{frame}"
            );
        }
        assert_eq!(
            frame
                .lines()
                .filter(|line| setting_label_matches(line, "Blocked"))
                .count(),
            3,
            "expected one Blocked row in each alert channel:\n{frame}"
        );
    });
}

#[test]
fn settings_search_does_not_leave_a_double_gap_under_the_tabs() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(80, 24);
        type_query(&mut backend, "bg");
        let later = rendered_rows(&mut backend);
        assert_eq!(
            list_gap_after_tabs(&later),
            1,
            "later-group search opened a double gap:\n{later}"
        );
        assert!(later.contains("Background"), "{later}");
        key(&mut backend, KeyCode::Esc);
        type_query(&mut backend, "theme");
        let first = rendered_rows(&mut backend);
        assert_eq!(
            list_gap_after_tabs(&first),
            1,
            "first-group search gap drifted:\n{first}"
        );
    });
}

#[test]
fn desktop_system_theme_shows_dark_and_light_rows() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 40);
        backend.state_mut().settings_navigation.tab = SettingsTab::Appearance;
        backend.state_mut().config.theme.name = "system".to_string();
        let terminal = rendered_rows(&mut backend);
        assert!(
            !terminal.contains("Dark theme") && !terminal.contains("Light theme"),
            "a terminal keeps pairing rows hidden:\n{terminal}"
        );

        backend.state_mut().config.input.frontend = rozi::config::InputFrontend::Desktop;
        let desktop = rendered_rows(&mut backend);
        assert!(
            setting_row(&desktop, "Dark theme").contains("Rozi"),
            "dark pair should show the configured theme:\n{desktop}"
        );
        assert!(
            setting_row(&desktop, "Light theme").contains("Rozi Light"),
            "light pair should show the configured theme:\n{desktop}"
        );

        backend
            .dispatch(rozi::Msg::SettingsActivate(SettingsAction::ThemeDark))
            .unwrap();
        let picker = rendered_rows(&mut backend);
        assert!(setting_row(&picker, "Rozi").contains("current"), "{picker}");
        assert!(!picker.contains("System"), "{picker}");
        backend.dispatch(rozi::Msg::CloseThemePicker).unwrap();

        backend.state_mut().config.theme.name = "rozi".to_string();
        let explicit = rendered_rows(&mut backend);
        assert!(
            !explicit.contains("Dark theme") && !explicit.contains("Light theme"),
            "an explicit theme ignores the OS pair:\n{explicit}"
        );
    });
}

#[test]
fn picker_tab_strip_and_selection_caps_follow_pane_config() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 40);
        backend.state_mut().settings_navigation.tab = SettingsTab::Appearance;
        let theme = backend.state().theme.clone();
        let host = theme.surface.element;
        let strip = host.elevate_by(0.05);
        backend.render();
        let capture = backend.capture_frame();
        let lines = capture.to_fixed_grid_lines();
        let tabs = lines
            .iter()
            .position(|line| line.contains("Appearance") && line.contains("Bars"))
            .expect("settings tab strip");
        let bars = lines[tabs].find("Bars").expect("inactive Bars tab");
        assert_eq!(
            capture.cell(bars as u16, tabs as u16).bg,
            strip,
            "picker tab strip should lift like the sidebar:\n{}",
            lines.join("\n")
        );

        backend.state_mut().config.pane.picker_tab_background = false;
        backend.render();
        let capture = backend.capture_frame();
        let lines = capture.to_fixed_grid_lines();
        let tabs = lines
            .iter()
            .position(|line| line.contains("Appearance") && line.contains("Bars"))
            .expect("settings tab strip");
        let bars = lines[tabs].find("Bars").expect("inactive Bars tab");
        assert_eq!(
            capture.cell(bars as u16, tabs as u16).bg,
            host,
            "picker tab strip off should match the picker body:\n{}",
            lines.join("\n")
        );

        backend.state_mut().config.pane.picker_selection_style = CapStyle::Round;
        backend.state_mut().settings_selected = Some(SettingsAction::Theme);
        let rendered = rendered_rows(&mut backend);
        assert!(
            rendered.contains('\u{e0b6}'),
            "round picker selection cap missing:\n{rendered}"
        );
        assert!(
            !rendered.contains("\u{e0b6} "),
            "capped selection kept leading item padding:\n{rendered}"
        );
        assert!(
            !rendered.contains(" \u{e0b4}"),
            "capped selection kept trailing item padding:\n{rendered}"
        );
        assert!(
            rendered.contains("│ Nerd icons"),
            "unselected rows should keep their inset:\n{rendered}"
        );
    });
}

#[test]
fn picker_border_style_changes_settings_frame_glyphs() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 40);
        let rounded = rendered_rows(&mut backend);
        assert!(
            rounded.lines().any(|line| line.contains("╭Settings")),
            "default picker frame is rounded:\n{rounded}"
        );

        backend.state_mut().config.pane.picker_border_style = rozi::state::PaneBorderStyle::Plain;
        let plain = rendered_rows(&mut backend);
        assert!(
            plain.lines().any(|line| line.contains("┌Settings")),
            "plain picker frame should use square corners:\n{plain}"
        );
        assert!(
            !plain.contains("╭Settings"),
            "rounded corners should be gone:\n{plain}"
        );
    });
}

/// Each motion row is reachable by the phrase a user would type and reads its current value. How a
/// choice is confirmed, cancelled, and saved is the same machinery for every row and is covered once
/// by `behavior_choices_wait_for_confirmation_and_cancel_preserves_current_config`; the master
/// switch's gating is unit-tested beside `SettingsAction::disabled_reason`.
#[test]
fn animation_rows_are_found_by_search_and_read_their_value() {
    rozi::test_support::on_large_stack(|| {
        use rozi::layout::anim::{
            CursorTrailMode, PaneAnimationStyle, PickerAnimationStyle, SessionAnimationStyle,
        };
        let cases = [
            ("workspace switching", "Workspace switching", "Enabled"),
            ("session switching", "Session switching", "Fade"),
            ("picker animation", "Picker transitions", "Scan"),
            ("cursor trail", "Mode", "All jumps"),
            ("pane open", "Pane open", "Slide"),
            ("pane close", "Pane close", "Particles"),
        ];
        for (query, label, value) in cases {
            let mut backend = settings_backend(90, 30);
            {
                let animations = &mut backend.state_mut().config.animations;
                animations.enabled = true;
                animations.workspace = true;
                animations.session = SessionAnimationStyle::Fade;
                animations.picker = PickerAnimationStyle::Scan;
                animations.cursor_trail.mode = CursorTrailMode::Jump;
                animations.pane_open_style = PaneAnimationStyle::Slide;
                animations.pane_close_style = PaneAnimationStyle::Particles;
            }
            type_query(&mut backend, query);
            let frame = rendered_rows(&mut backend);
            assert!(
                setting_row(&frame, label).contains(value),
                "{query:?} should find {label:?} reading {value:?}:\n{frame}"
            );
        }
    });
}

/// The cursor trail rows reach the runtime, not just the config: picking when it shows hands the
/// framework a trail, the style row sets its fill and sparks, the style row greys out while the
/// trail is off, and the animation master switch takes it away again.
#[test]
fn the_cursor_trail_rows_reach_the_runtime() {
    rozi::test_support::on_large_stack(|| {
        use rozi::layout::anim::{CursorTrailMode, CursorTrailStyle};
        use rozi::state::SettingsAction::{
            CycleCursorTrailAnimation, CycleCursorTrailStyle, ToggleAnimations,
        };
        use tui_lipan::{CursorTrail, CursorTrailFill, CursorTrailTrigger};
        // Settings saves into the file this binary's tests share.
        let _config = rozi::test_support::lock_config_file();
        let mut backend = settings_backend(90, 30);
        backend.state_mut().config.animations.enabled = true;
        backend.state_mut().config.animations.cursor_trail = Default::default();
        type_query(&mut backend, "cursor trail");
        assert_eq!(backend.cursor_trail(), None, "off by default");
        assert_eq!(
            CycleCursorTrailStyle.disabled_reason(&backend.state().config),
            Some("Needs cursor trail")
        );

        let pick = |backend: &mut TestBackend<AppRoot>, action: SettingsAction, index: usize| {
            let ring = action
                .choice_ring(&backend.state().config)
                .expect("the row is a choice");
            backend.state_mut().settings_choice = Some(
                rozi::state::SettingsChoiceEditor::from_ring(action, ring, &backend.state().config),
            );
            backend
                .dispatch(rozi::Msg::SettingsChoicePick(index))
                .unwrap();
        };
        let index = |all: &[CursorTrailStyle], wanted: CursorTrailStyle| {
            all.iter()
                .position(|style| *style == wanted)
                .expect("offered")
        };
        let expected = CursorTrail::new().trigger(CursorTrailTrigger::jump());
        for mode in [CursorTrailMode::Jump, CursorTrailMode::JumpsOnly] {
            let choice = CursorTrailMode::all()
                .iter()
                .position(|candidate| *candidate == mode)
                .expect("jump mode is offered");
            pick(&mut backend, CycleCursorTrailAnimation, choice);
            assert_eq!(backend.cursor_trail(), Some(expected), "{mode:?}");
            let saved = rozi::config::load_config().config.animations.cursor_trail;
            assert_eq!(saved.mode, mode);
        }
        assert_eq!(
            CycleCursorTrailStyle.disabled_reason(&backend.state().config),
            None
        );

        let styles = CursorTrailStyle::all();
        pick(
            &mut backend,
            CycleCursorTrailStyle,
            index(styles, CursorTrailStyle::Tint),
        );
        let trail = backend.cursor_trail().expect("trail");
        assert_eq!((trail.fill, trail.particles), (CursorTrailFill::Tint, None));
        pick(
            &mut backend,
            CycleCursorTrailStyle,
            index(styles, CursorTrailStyle::Sparks),
        );
        let trail = backend.cursor_trail().expect("trail");
        assert_eq!(trail.fill, CursorTrailFill::Solid);
        assert!(trail.particles.is_some(), "sparks on");
        let saved = rozi::config::load_config().config.animations.cursor_trail;
        assert_eq!(
            (saved.mode, saved.style),
            (CursorTrailMode::JumpsOnly, CursorTrailStyle::Sparks),
            "both rows persist"
        );

        backend
            .dispatch(rozi::Msg::SettingsActivate(ToggleAnimations))
            .unwrap();
        assert!(!backend.state().config.animations.enabled);
        assert_eq!(
            backend.cursor_trail(),
            None,
            "the master switch turns it off"
        );
    });
}

/// The one on/off motion row: it is not a choice ring, so the shared choice coverage does not reach
/// it.
#[test]
fn the_workspace_animation_toggle_saves_and_keeps_its_row_selected() {
    rozi::test_support::on_large_stack(|| {
        use rozi::state::SettingsAction::ToggleWorkspaceAnimation;
        // Reads the saved config back, so hold the file this binary's tests share.
        let _config = rozi::test_support::lock_config_file();
        let mut backend = settings_backend(90, 30);
        backend.state_mut().config.animations.enabled = true;
        backend.state_mut().config.animations.workspace = true;
        type_query(&mut backend, "workspace switching");
        backend
            .dispatch(rozi::Msg::SettingsActivate(ToggleWorkspaceAnimation))
            .unwrap();
        assert!(!backend.state().config.animations.workspace);
        assert!(!rozi::config::load_config().config.animations.workspace);
        assert!(backend.state().show_settings);
        assert_eq!(
            backend.state().settings_selected,
            Some(ToggleWorkspaceAnimation)
        );
    });
}

fn key(backend: &mut TestBackend<AppRoot>, code: KeyCode) {
    key_mods(backend, code, KeyMods::NONE);
}

fn key_mods(backend: &mut TestBackend<AppRoot>, code: KeyCode, mods: KeyMods) {
    backend.send_key(KeyEvent::new(code, mods)).unwrap();
    backend.render();
}

#[test]
fn settings_searches_globally_and_escape_restores_browse_selection() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 35);
        backend.state_mut().settings_navigation.tab = SettingsTab::Appearance;
        backend.state_mut().settings_selected = Some(SettingsAction::CycleBorderMode);
        backend.render();
        type_query(&mut backend, "startup mode");
        let frame = rendered_rows(&mut backend);
        assert!(
            frame.contains("Sessions") && frame.contains("Startup mode"),
            "{frame}"
        );
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::CycleStartupMode)
        );
        key(&mut backend, KeyCode::Esc);
        assert!(backend.state().show_settings);
        assert_eq!(
            backend.state().settings_navigation.tab,
            SettingsTab::Appearance
        );
        assert!(backend.state().settings_navigation.query.text().is_empty());
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::CycleBorderMode)
        );
        let frame = rendered_rows(&mut backend);
        assert!(!frame.contains("Startup mode"), "{frame}");

        // Deleting the query by hand restores the category and selection just as Escape does.
        type_query(&mut backend, "startup mode");
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::CycleStartupMode)
        );
        for _ in 0.."startup mode".len() {
            key(&mut backend, KeyCode::Backspace);
        }
        assert_eq!(
            backend.state().settings_navigation.tab,
            SettingsTab::Appearance
        );
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::CycleBorderMode)
        );
        key(&mut backend, KeyCode::Esc);
        assert!(!backend.state().show_settings);
    });
}

#[test]
fn settings_tabs_remember_their_highlighted_row() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 50);
        backend.state_mut().settings_navigation.tab = SettingsTab::Input;
        backend
            .dispatch(rozi::Msg::SettingsSelect(SettingsAction::CycleWhichKey))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::Appearance))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsSelect(SettingsAction::CycleBorderMode))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::All))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsSelect(SettingsAction::ToggleNerdIcons))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::Input))
            .unwrap();
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::CycleWhichKey)
        );
        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::Appearance))
            .unwrap();
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::CycleBorderMode)
        );
        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::All))
            .unwrap();
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::ToggleNerdIcons)
        );

        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::Appearance))
            .unwrap();
        type_query(&mut backend, "startup mode");
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::CycleStartupMode)
        );
        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::Alerts))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::Appearance))
            .unwrap();
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::CycleBorderMode)
        );
    });
}

#[test]
fn settings_up_and_down_wrap_around_the_list() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 35);
        backend.state_mut().settings_selected = Some(SettingsAction::Theme);
        backend.render();
        key(&mut backend, KeyCode::Up);
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::ToggleReleaseNotes),
            "Up from the first row wraps to the last"
        );
        key(&mut backend, KeyCode::Down);
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::Theme),
            "Down from the last row wraps to the first"
        );
        key(&mut backend, KeyCode::Home);
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::Theme)
        );
        key(&mut backend, KeyCode::PageUp);
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::Theme),
            "PageUp stops at the first row"
        );
        key(&mut backend, KeyCode::End);
        assert_eq!(
            backend.state().settings_selected,
            Some(SettingsAction::ToggleReleaseNotes)
        );
    });
}

#[test]
fn settings_arrows_switch_tabs_and_enter_opens_a_choice_picker() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 35);
        backend.state_mut().settings_navigation.tab = SettingsTab::Appearance;
        backend.render();
        key(&mut backend, KeyCode::BackTab);
        assert_eq!(backend.state().settings_navigation.tab, SettingsTab::All);
        key(&mut backend, KeyCode::Tab);
        assert_eq!(
            backend.state().settings_navigation.tab,
            SettingsTab::Appearance
        );
        key(&mut backend, KeyCode::Right);
        assert_eq!(backend.state().settings_navigation.tab, SettingsTab::Bars);
        key(&mut backend, KeyCode::Left);
        assert_eq!(
            backend.state().settings_navigation.tab,
            SettingsTab::Appearance
        );
        type_query(&mut backend, "pane open");
        let original = backend.state().config.animations.pane_open_style;
        backend.state_mut().config.animations.enabled = true;
        key(&mut backend, KeyCode::Enter);
        assert!(backend.state().settings_choice.is_some());
        assert_eq!(backend.state().config.animations.pane_open_style, original);
        key(&mut backend, KeyCode::Esc);
        assert!(backend.state().settings_choice.is_none());
        key_mods(&mut backend, KeyCode::Enter, KeyMods::SHIFT);
        assert!(backend.state().settings_choice.is_none());
        assert_ne!(backend.state().config.animations.pane_open_style, original);
        let cycled = backend.state().config.animations.pane_open_style;
        key(&mut backend, KeyCode::Enter);
        backend
            .dispatch(rozi::Msg::SettingsChoiceSelect(0))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsChoiceSelect(1))
            .unwrap();
        key(&mut backend, KeyCode::Esc);
        assert!(backend.state().settings_choice.is_none());
        assert_eq!(backend.state().config.animations.pane_open_style, cycled);
        assert_eq!(
            backend.state().settings_navigation.tab,
            SettingsTab::Appearance
        );
    });
}

#[test]
fn settings_choice_lists_every_option() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(80, 30);
        backend
            .dispatch(rozi::Msg::SettingsActivate(SettingsAction::CycleWhichKey))
            .unwrap();
        let frame = rendered_rows(&mut backend);
        for label in ["Off", "Instant", "Short", "Long"] {
            assert!(frame.contains(label), "{label} missing:\n{frame}");
        }
        assert!(frame.contains("Search…"), "{frame}");
        assert!(frame.contains("current"), "{frame}");
        assert!(!frame.contains('‹') && !frame.contains('›'), "{frame}");
        assert!(!frame.contains("change Enter"), "{frame}");
        assert!(!frame.contains("choose"), "{frame}");
    });
}

#[test]
fn clipboard_settings_do_not_apply_unconfirmed_choices() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(90, 60);
        backend.state_mut().config.clipboard.copy_on_select = CopyOnSelect::Disabled;
        backend.state_mut().config.clipboard.middle_click_paste = MiddleClickPaste::Disabled;
        backend.state_mut().config.clipboard.right_click = RightClickClipboardAction::Disabled;
        backend.state_mut().config.clipboard.enable_osc52 = true;
        backend.state_mut().config.clipboard.copy_feedback = CopyFeedback::Scan;
        backend.state_mut().settings_navigation.tab = SettingsTab::Input;

        let frame = rendered_rows(&mut backend);
        let clipboard = group_rows(&frame, "Clipboard", "");
        assert!(setting_row(clipboard, "Copy on selection").contains("Off"));
        assert!(setting_row(clipboard, "Middle-click paste").contains("Off"));
        assert!(setting_row(clipboard, "Right-click action").contains("Off"));
        assert!(setting_row(clipboard, "Copy feedback").contains("Scan"));
        assert!(setting_row(clipboard, "Highlight copy on selection").contains("Disabled"));
        assert!(setting_row(clipboard, "Clear selection after copy").contains("Disabled"));
        assert!(setting_row(clipboard, "OSC 52").contains("Enabled"));

        backend
            .dispatch(rozi::Msg::SettingsActivate(
                SettingsAction::CycleCopyFeedback,
            ))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsChoiceSelect(4))
            .unwrap();
        backend.dispatch(rozi::Msg::SettingsChoiceCancel).unwrap();
        assert_eq!(
            backend.state().config.clipboard.copy_feedback,
            CopyFeedback::Scan
        );

        backend
            .dispatch(rozi::Msg::SettingsActivate(
                SettingsAction::CycleCopyOnSelect,
            ))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsChoiceSelect(3))
            .unwrap();
        assert_eq!(
            backend.state().config.clipboard.copy_on_select,
            CopyOnSelect::Disabled
        );
        backend.dispatch(rozi::Msg::SettingsChoiceCancel).unwrap();
        assert_eq!(
            backend.state().config.clipboard.copy_on_select,
            CopyOnSelect::Disabled
        );

        backend.state_mut().config.input.frontend = rozi::config::InputFrontend::Desktop;
        let desktop = rendered_rows(&mut backend);
        assert!(setting_row(&desktop, "Show copy toast").contains("Enabled"));
    });
}

#[test]
fn settings_empty_search_does_not_edit_a_stale_selection() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 35);
        type_query(&mut backend, "nothing_matches_this_setting_123");
        let frame = rendered_rows(&mut backend);
        assert!(frame.contains("No matches"), "{frame}");
        assert_eq!(backend.state().settings_selected, None);
        let animations = backend.state().config.animations.enabled;
        key(&mut backend, KeyCode::Enter);
        assert_eq!(backend.state().config.animations.enabled, animations);
        assert!(backend.state().show_settings);
        key(&mut backend, KeyCode::Esc);
        assert!(backend.state().show_settings);
        assert!(backend.state().settings_navigation.query.text().is_empty());
    });
}

#[test]
fn desktop_remembers_the_detached_bar_across_layout_changes() {
    rozi::test_support::on_large_stack(|| {
        use rozi::pane::chrome::PaneTitlebarMode;

        let _guard = rozi::test_support::lock_config_file();
        let mut backend = settings_backend(100, 60);
        backend.state_mut().config.input.frontend = rozi::config::InputFrontend::Desktop;
        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::Appearance))
            .unwrap();
        assert!(!rendered_rows(&mut backend).contains("Detached bar"));
        backend
            .dispatch(rozi::Msg::SettingsTabSelected(SettingsTab::Desktop))
            .unwrap();
        let desktop = rendered_rows(&mut backend);
        assert!(
            desktop
                .lines()
                .zip(desktop.lines().skip(1))
                .any(|(above, below)| {
                    setting_label_matches(above, "Pane effects")
                        && setting_label_matches(below, "Detached bar")
                }),
            "{desktop}"
        );
        type_query(&mut backend, "detached bar");
        assert!(rendered_rows(&mut backend).contains("Desktop › Window"));
        let row = |backend: &mut TestBackend<AppRoot>| {
            setting_row(&rendered_rows(backend), "Detached bar").to_owned()
        };
        assert!(row(&mut backend).contains("Enabled"));
        key(&mut backend, KeyCode::Enter);
        assert!(row(&mut backend).contains("Disabled"));
        assert!(!rozi::config::load_config().config.pane.detached_titlebar);

        backend.state_mut().config.desktop_effects = rozi::config::DesktopEffects::Plain;
        assert!(row(&mut backend).contains("Needs full effects"));
        backend.state_mut().config.desktop_effects = rozi::config::DesktopEffects::Full;
        for mode in [
            PaneBorderMode::Merged,
            PaneBorderMode::Dividers,
            PaneBorderMode::None,
        ] {
            backend.state_mut().config.pane.border_mode = mode;
            assert!(row(&mut backend).contains("Needs separate borders"));
        }
        backend.state_mut().config.pane.border_mode = PaneBorderMode::Separate;
        for layout in [
            PaneTitlebarMode::Integrated,
            PaneTitlebarMode::Border,
            PaneTitlebarMode::Inset,
        ] {
            backend.state_mut().config.pane.titlebar = layout;
            assert!(row(&mut backend).contains("Needs Bar layout"));
        }
        backend.state_mut().config.pane.titlebar = PaneTitlebarMode::Bar;
        backend.state_mut().config.pane.show_titles = false;
        assert!(row(&mut backend).contains("Needs titlebar"));
        backend.state_mut().config.pane.show_titles = true;
        assert!(row(&mut backend).contains("Disabled"));
    });
}

#[test]
fn merged_visibility_rows_render_save_and_restore_on_cancel() {
    rozi::test_support::on_large_stack(|| {
        use rozi::pane::chrome::PaneTitlebarMode;
        use rozi::state::SettingsAction;
        // Reads the saved config back, so hold the file this binary's tests share.
        let _config = rozi::test_support::lock_config_file();
        let mut backend = settings_backend(100, 196);
        backend.state_mut().config.pane.show_titles = false;
        backend.state_mut().config.pane.titlebar = PaneTitlebarMode::Inset;
        backend.state_mut().config.pane.show_workbar = false;
        backend.state_mut().config.pane.workbar_at_bottom = true;

        let frame = rendered_rows(&mut backend);
        let titlebar = group_rows(&frame, "Titlebar", "Workbar");
        assert!(setting_row(titlebar, "Layout").contains("Hidden"));
        assert!(setting_row(titlebar, "Shape").contains("Needs titlebar"));
        let workbar = group_rows(&frame, "Workbar", "Sidebar");
        assert!(setting_row(workbar, "Position").contains("Hidden"));
        assert!(setting_row(workbar, "Gap").contains("Needs workbar"));
        assert!(setting_row(workbar, "Bar fill").contains("Needs workbar"));
        assert!(setting_row(workbar, "Bar shape").contains("Needs workbar"));
        assert!(setting_row(workbar, "Badge shape").contains("Needs workbar"));
        assert!(setting_row(workbar, "Tab shape").contains("Needs workbar"));
        assert!(setting_row(workbar, "Powerline").contains("Needs workbar"));

        backend
            .dispatch(rozi::Msg::SettingsActivate(SettingsAction::ChooseTitlebar))
            .unwrap();
        let choices = rendered_rows(&mut backend);
        for label in ["Hidden", "Bar", "Border", "Integrated", "Inset"] {
            assert!(choices.contains(label), "{label} missing:\n{choices}");
        }
        backend.dispatch(rozi::Msg::SettingsChoicePick(3)).unwrap();
        assert!(backend.state().config.pane.show_titles);
        assert_eq!(
            backend.state().config.pane.titlebar,
            PaneTitlebarMode::Integrated
        );
        let saved = rozi::config::load_config().config;
        assert!(saved.pane.show_titles);
        assert_eq!(saved.pane.titlebar, PaneTitlebarMode::Integrated);

        backend
            .dispatch(rozi::Msg::SettingsActivate(SettingsAction::ChooseTitlebar))
            .unwrap();
        backend.dispatch(rozi::Msg::SettingsChoicePick(0)).unwrap();
        assert!(!backend.state().config.pane.show_titles);
        assert_eq!(
            backend.state().config.pane.titlebar,
            PaneTitlebarMode::Integrated
        );
        let saved = rozi::config::load_config().config;
        assert!(!saved.pane.show_titles);
        assert_eq!(saved.pane.titlebar, PaneTitlebarMode::Integrated);

        backend
            .dispatch(rozi::Msg::SettingsActivate(SettingsAction::ChooseWorkbar))
            .unwrap();
        let choices = rendered_rows(&mut backend);
        for label in ["Hidden", "Top", "Bottom"] {
            assert!(choices.contains(label), "{label} missing:\n{choices}");
        }
        backend.dispatch(rozi::Msg::SettingsChoicePick(2)).unwrap();
        assert!(backend.state().config.pane.show_workbar);
        assert!(backend.state().config.pane.workbar_at_bottom);
        let saved = rozi::config::load_config().config;
        assert!(saved.pane.show_workbar);
        assert!(saved.pane.workbar_at_bottom);

        backend.state_mut().config.pane.show_titles = false;
        backend.state_mut().config.pane.titlebar = PaneTitlebarMode::Inset;
        backend
            .dispatch(rozi::Msg::SettingsActivate(SettingsAction::ChooseTitlebar))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsChoiceSelect(1))
            .unwrap();
        assert_eq!(backend.state().config.pane.titlebar, PaneTitlebarMode::Bar);
        key(&mut backend, KeyCode::Esc);
        assert!(!backend.state().config.pane.show_titles);
        assert_eq!(
            backend.state().config.pane.titlebar,
            PaneTitlebarMode::Inset
        );

        backend.state_mut().config.pane.show_workbar = false;
        backend.state_mut().config.pane.workbar_at_bottom = true;
        backend
            .dispatch(rozi::Msg::SettingsActivate(SettingsAction::ChooseWorkbar))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsChoiceSelect(1))
            .unwrap();
        assert!(!backend.state().config.pane.workbar_at_bottom);
        key(&mut backend, KeyCode::Esc);
        assert!(!backend.state().config.pane.show_workbar);
        assert!(backend.state().config.pane.workbar_at_bottom);

        backend
            .dispatch(rozi::Msg::SettingsActivate(
                SettingsAction::CyclePaneOpenAnimation,
            ))
            .unwrap();
        let choices = rendered_rows(&mut backend);
        for label in ["Off", "Scale", "Slide", "Portal", "Scan"] {
            assert!(choices.contains(label), "{label} missing:\n{choices}");
        }
    });
}

#[test]
fn settings_categories_cover_all_controls_and_keep_motion_together() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 50);
        for (tab, count, expected) in [
            (SettingsTab::Appearance, 20, "Scratchpad"),
            (SettingsTab::Bars, 13, "Position"),
            (SettingsTab::Motion, 11, "Pane close"),
            (SettingsTab::Input, 15, "Predictive echo"),
            (SettingsTab::Alerts, 22, "Bell urgency"),
            (SettingsTab::Sessions, 19, "On shared attach"),
        ] {
            backend
                .dispatch(rozi::Msg::SettingsTabSelected(tab))
                .unwrap();
            let frame = rendered_rows(&mut backend);
            assert!(
                frame.contains(&format!("{count}/{count}")),
                "{tab:?}: {frame}"
            );
            assert!(frame.contains(expected), "{tab:?}: {frame}");
        }
    });
}

#[test]
fn remote_sleep_policy_row_shows_host_configuration_instead_of_local_value() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 40);
        backend.state_mut().settings_navigation.tab = SettingsTab::Sessions;
        backend.state_mut().current_mut().remote_target =
            Some(rozi::session::remote::RemoteTarget::Alias("workbox".into()));
        for local_enabled in [false, true] {
            backend
                .state_mut()
                .config
                .session
                .keep_awake_while_agents_work = local_enabled;
            let frame = rendered_rows(&mut backend);
            let row = setting_row(&frame, "Keep awake while agents work");
            assert!(row.contains("Configure on remote host"), "{row}");
            assert!(
                !row.contains("Enabled") && !row.contains("Disabled"),
                "{row}"
            );
        }
        backend.state_mut().current_mut().remote_target = None;
        let frame = rendered_rows(&mut backend);
        assert!(setting_row(&frame, "Keep awake while agents work").contains("Enabled"));
        backend
            .state_mut()
            .config
            .session
            .keep_awake_while_agents_work = false;
        let frame = rendered_rows(&mut backend);
        assert!(setting_row(&frame, "Keep awake while agents work").contains("Disabled"));
    });
}

#[test]
fn pane_open_and_close_save_independently_and_drop_the_legacy_key() {
    rozi::test_support::on_large_stack(|| {
        use rozi::layout::anim::PaneAnimationStyle;
        let _config = rozi::test_support::lock_config_file();
        let mut backend = settings_backend(100, 35);
        backend.state_mut().config.animations.enabled = true;
        let path = rozi::config::config_path();
        std::fs::write(
            &path,
            "[animations]\npane_style = \"portal\"\ngeometry_ms = 220\n",
        )
        .unwrap();
        let loaded = rozi::config::load_config();
        assert!(
            loaded
                .warnings
                .iter()
                .all(|warning| !warning.contains("animations.")),
            "{:?}",
            loaded.warnings
        );
        backend.state_mut().config.animations = loaded.config.animations;
        backend.state_mut().config.animations.pane_open_style = PaneAnimationStyle::Slide;
        backend.state_mut().config.animations.pane_close_style = PaneAnimationStyle::Scale;
        type_query(&mut backend, "pane close");
        assert!(setting_row(&rendered_rows(&mut backend), "Pane close").contains("Scale"));
        backend
            .dispatch(rozi::Msg::SettingsActivate(
                SettingsAction::CyclePaneCloseAnimation,
            ))
            .unwrap();
        let particles = PaneAnimationStyle::all()
            .iter()
            .position(|s| *s == PaneAnimationStyle::Particles)
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsChoicePick(particles))
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsActivate(
                SettingsAction::CyclePaneOpenAnimation,
            ))
            .unwrap();
        let slide = PaneAnimationStyle::all()
            .iter()
            .position(|s| *s == PaneAnimationStyle::Slide)
            .unwrap();
        backend
            .dispatch(rozi::Msg::SettingsChoicePick(slide))
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let table: toml::Value = toml::from_str(&text).unwrap();
        assert!(table["animations"].get("pane_style").is_none());
        let reloaded = rozi::config::load_config();
        assert!(
            reloaded
                .warnings
                .iter()
                .all(|warning| !warning.contains("animations.")),
            "{:?}",
            reloaded.warnings
        );
        let saved = reloaded.config.animations;
        assert_eq!(saved.pane_open_style, PaneAnimationStyle::Slide);
        assert_eq!(saved.pane_close_style, PaneAnimationStyle::Particles);
    });
}

#[test]
fn behavior_choices_wait_for_confirmation_and_cancel_preserves_current_config() {
    rozi::test_support::on_large_stack(|| {
        let _guard = rozi::test_support::lock_config_file();
        let mut backend = settings_backend(100, 40);
        let mut checked = 0;
        for action in SettingsAction::all() {
            if action.previews_choice() {
                continue;
            }
            let Some(ring) = action.choice_ring(&backend.state().config) else {
                continue;
            };
            let original = ring.index;
            let selected = (original + 1) % ring.options.len();
            backend.state_mut().settings_choice = Some(
                rozi::state::SettingsChoiceEditor::from_ring(action, ring, &backend.state().config),
            );
            backend
                .dispatch(rozi::Msg::SettingsChoiceSelect(selected))
                .unwrap();
            assert_eq!(
                action.choice_ring(&backend.state().config).unwrap().index,
                original,
                "{action:?} must not preview"
            );
            assert_eq!(
                backend.state().settings_choice.as_ref().unwrap().index,
                selected
            );
            // An external config change while browsing must survive cancellation.
            assert!(action.apply_choice(&mut backend.state_mut().config, selected));
            backend.dispatch(rozi::Msg::SettingsChoiceCancel).unwrap();
            assert_eq!(
                action.choice_ring(&backend.state().config).unwrap().index,
                selected,
                "{action:?} cancellation must not restore an unapplied preview"
            );

            let ring = action.choice_ring(&backend.state().config).unwrap();
            backend.state_mut().settings_choice = Some(
                rozi::state::SettingsChoiceEditor::from_ring(action, ring, &backend.state().config),
            );
            let warnings_before = rozi::config::load_config().warnings;
            backend
                .dispatch(rozi::Msg::SettingsChoicePick(original))
                .unwrap();
            assert_eq!(
                rozi::config::load_config().warnings,
                warnings_before,
                "{action:?} confirmation must save a value the loader accepts"
            );
            assert_eq!(
                action.choice_ring(&backend.state().config).unwrap().index,
                original,
                "{action:?} confirmation must apply"
            );
            assert_eq!(
                action
                    .choice_ring(&rozi::config::load_config().config)
                    .unwrap()
                    .index,
                original,
                "{action:?} confirmation must persist"
            );
            checked += 1;
        }
        assert!(
            checked >= 10,
            "cover animations, alerts, input, clipboard, and sessions"
        );
    });
}

#[test]
fn settings_caret_obeys_global_blink_policy_through_timer_ticks() {
    rozi::test_support::on_large_stack(|| {
        let _config_lock = rozi::test_support::lock_config_file();
        let mut backend = settings_backend(100, 35);
        let action = rozi::state::SettingsAction::CycleCursorBlink;
        for (policy, blinking) in [
            (rozi::config::CursorBlink::Static, false),
            (rozi::config::CursorBlink::Blinking, true),
        ] {
            let index = rozi::config::CursorBlink::all()
                .iter()
                .position(|&choice| choice == policy)
                .expect("cursor blink option");
            let ring = action.choice_ring(&backend.state().config).unwrap();
            backend.state_mut().settings_choice = Some(
                rozi::state::SettingsChoiceEditor::from_ring(action, ring, &backend.state().config),
            );
            backend
                .dispatch(rozi::Msg::SettingsChoicePick(index))
                .expect("pick cursor blink policy");
            backend.render();
            for _ in 0..4 {
                backend.advance(std::time::Duration::from_millis(500));
                let caret = backend
                    .capture_frame()
                    .cursor
                    .expect("Settings search caret");
                assert_eq!(caret.blinking, blinking);
            }
        }
    });
}

#[test]
fn settings_search_results_have_pointer_feedback_and_follow_the_global_mode() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = settings_backend(100, 40);
        // A row the current config makes unavailable keeps the normal pointer.
        backend.state_mut().config.animations.enabled = false;
        type_query(&mut backend, "Workspace switching");
        rendered_rows(&mut backend);
        let rows = backend.capture_frame().to_fixed_grid_lines();
        let (y, row) = rows
            .iter()
            .enumerate()
            .rfind(|(_, row)| row.contains("Workspace switching"))
            .unwrap();
        let x = row.chars().position(|c| c == 'W').unwrap() as u16;
        assert_eq!(
            backend.pointer_shape_at(x, y as u16),
            Some(tui_lipan::PointerShape::Default)
        );
        for _ in 0.."Workspace switching".len() {
            key(&mut backend, KeyCode::Backspace);
        }

        type_query(&mut backend, "Mouse pointer");
        let frame = rendered_rows(&mut backend);
        assert!(frame.contains("Rozi and pane apps"), "{frame}");
        let rows = backend.capture_frame().to_fixed_grid_lines();
        let (y, row) = rows
            .iter()
            .enumerate()
            .rfind(|(_, row)| row.contains("Mouse pointer"))
            .unwrap();
        let x = row.chars().position(|c| c == 'M').unwrap() as u16;
        assert_eq!(
            backend.pointer_shape_at(x, y as u16),
            Some(tui_lipan::PointerShape::Pointer)
        );
        backend.state_mut().config.cursor.pointer = rozi::config::MousePointer::Panes;
        // The app applies pointer feedback after an update, as a settings change arrives.
        backend.dispatch(rozi::Msg::RefreshPaintLayers).unwrap();
        assert_eq!(backend.pointer_shape_at(x, y as u16), None);
    });
}

/// Search lists the strongest match first even when the catalog files it under a later group, and
/// the selection follows the query to that row rather than staying on an earlier keystroke's pick.
#[test]
fn settings_search_leads_with_the_best_match_across_groups() {
    rozi::test_support::on_large_stack(|| {
        for (query, best, later, action) in [
            (
                "startup",
                "Sessions",
                "Bars › Sidebar",
                SettingsAction::CycleStartupMode,
            ),
            (
                "tabs",
                "Bars › Sidebar",
                "Appearance › Pickers",
                SettingsAction::SidebarTabs,
            ),
        ] {
            let mut backend = settings_backend(80, 60);
            type_query(&mut backend, query);
            let frame = rendered_rows(&mut backend);
            let body = list_body(&frame);
            let first_header = body
                .lines()
                .find(|line| line.contains('›') || line.contains("Sessions"))
                .unwrap_or_else(|| panic!("`{query}` listed no group:\n{frame}"));
            assert!(
                first_header.contains(best),
                "`{query}` should lead with {best}:\n{frame}"
            );
            assert!(
                body.contains(later),
                "`{query}` dropped the weaker {later} match:\n{frame}"
            );
            assert_eq!(
                backend.state().settings_selected,
                Some(action),
                "`{query}` should select its best match:\n{frame}"
            );
        }
    });
}

/// The text inside the Settings frame, with wrapped lines joined, and the row its list starts on.
fn settings_panel_text(frame: &str) -> (String, usize) {
    let lines: Vec<Vec<char>> = frame.lines().map(|line| line.chars().collect()).collect();
    let title: Vec<char> = "╭Settings".chars().collect();
    let (top, left) = lines
        .iter()
        .enumerate()
        .find_map(|(row, line)| {
            let column = line.windows(title.len()).position(|run| run == title)?;
            Some((row, column))
        })
        .unwrap_or_else(|| panic!("the Settings frame:\n{frame}"));
    let right = (left..lines[top].len())
        .find(|column| lines[top][*column] == '╮')
        .expect("the frame's right corner");
    let rows: Vec<String> = lines[top + 1..]
        .iter()
        .take_while(|line| line[left] != '╰')
        .map(|line| line[left + 1..right].iter().collect::<String>())
        .collect();
    let text = rows.join(" ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (text, rows.len())
}

/// Every setting explains itself in full under the list, and moving between settings keeps the
/// panel where it is. A description too long for its two lines loses its end here.
#[test]
fn the_highlighted_setting_is_described_under_the_list() {
    rozi::test_support::on_large_stack(|| {
        for (frontend, desktop_rows) in [
            (rozi::config::InputFrontend::Terminal, false),
            (rozi::config::InputFrontend::MacosDesktop, true),
        ] {
            let mut backend = settings_backend(76, 40);
            backend.state_mut().config.input.frontend = frontend;
            backend.render();
            let mut panel_rows = None;
            for action in SettingsAction::all() {
                let spec = action.spec();
                if (spec.group.tab() == SettingsTab::Desktop) != desktop_rows
                    || !spec.visible_in(frontend)
                    || matches!(
                        action,
                        SettingsAction::ThemeDark
                            | SettingsAction::ThemeLight
                            | SettingsAction::SidebarLayoutPreset
                    )
                {
                    continue;
                }
                assert!(
                    !spec.description.is_empty(),
                    "{action:?} has no description"
                );
                backend
                    .dispatch(rozi::Msg::SettingsSelect(action))
                    .expect("select the setting");
                backend.render();
                let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
                let (text, rows) = settings_panel_text(&frame);
                assert!(text.ends_with(spec.description), "{action:?}:\n{frame}");
                assert_eq!(
                    *panel_rows.get_or_insert(rows),
                    rows,
                    "{action:?}:\n{frame}"
                );
            }
            assert!(panel_rows.is_some());
        }
    });
}

/// In a small window the list keeps its rows, and the description gives way.
#[test]
fn a_small_window_leaves_out_the_setting_description() {
    rozi::test_support::on_large_stack(|| {
        for (w, h) in [(80, 24), (60, 40)] {
            let mut backend = settings_backend(w, h);
            backend.state_mut().settings_selected = Some(SettingsAction::ToggleNerdIcons);
            let frame = rendered_rows(&mut backend);
            assert!(frame.contains("Nerd icons"), "{frame}");
            assert!(!frame.contains("empty boxes"), "{w}x{h}:\n{frame}");
        }
    });
}
