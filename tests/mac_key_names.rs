//! macOS key names are chosen for the whole process, so this case has its own binary. It runs on
//! every system: only the choice of names depends on the platform.

use rozi::AppRoot;
use rozi::input::Action;
use tui_lipan::{KeyCode, KeyEvent, KeyMods, ModifierNames, Rect, TestBackend, set_modifier_names};

#[test]
fn keybindings_show_mac_names_and_find_keys_by_either_name() {
    rozi::test_support::on_large_stack(|| {
        rozi::test_support::isolate_user_dirs();
        set_modifier_names(ModifierNames::Mac);
        for (query, tab_presses, expected) in [
            ("option", 0, "Option"),
            ("alt", 0, "Option"),
            ("option left", 1, "Option+Left"),
            ("alt left", 1, "Option+Left"),
        ] {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 110,
                h: 50,
            });
            backend
                .dispatch(rozi::Msg::RunAction(Action::ToggleHelp))
                .expect("open keybindings");
            backend.render();
            let mut press = |code| {
                backend
                    .send_key(KeyEvent::new(code, KeyMods::NONE))
                    .expect("send key");
                backend.render();
            };
            for _ in 0..tab_presses {
                press(KeyCode::Tab);
            }
            for ch in query.chars() {
                press(KeyCode::Char(ch));
            }
            backend.advance(std::time::Duration::from_millis(200));
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(frame.contains(expected), "{query}:\n{frame}");
            assert!(!frame.contains("No matches"), "{query}:\n{frame}");
            assert!(!frame.contains("Alt"), "{query}:\n{frame}");
        }
    });
}
