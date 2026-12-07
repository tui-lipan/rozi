//! A browser or image viewer in a pane stays cheap only while the host draws its pictures natively.

use rozi::AppRoot;
use rozi::layout::model::SplitAxis;
use rozi::layout::tiling::build_dwindle_tree;
use rozi::state::Pane;
use tui_lipan::TestBackend;
use tui_lipan::{FloatRect, Rect};

/// Nothing Rozi draws over or after its panes may cover their images. Anything that does, even
/// an invisible node, makes every frame of an image-heavy pane fall back to composed cells:
/// Rozi 0.3.1 ran a terminal browser at about 10 frames/s that way, with Ghostty saturating a core.
#[test]
fn nothing_in_the_default_chrome_covers_pane_images() {
    rozi::test_support::on_large_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 160,
            h: 40,
        });
        let state = backend.state_mut();
        state.config.animations.enabled = false;
        state.sidebar.shown = [true, true];
        let workspace = &mut state.current_mut().workspaces[0];
        workspace.start_axis = SplitAxis::Horizontal;
        workspace.panes.clear();
        let ids = [10, 11];
        for id in ids {
            let mut pane = Pane::new(
                id,
                100,
                FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 160.0,
                    h: 40.0,
                },
            );
            pane.opening = false;
            pane.terminal_active = true;
            workspace.panes.push(pane);
        }
        workspace.tile_tree = build_dwindle_tree(&ids, workspace.start_axis, &[]);
        workspace.focused_pane = Some(10);
        state.current_mut().focused_pane = Some(10);
        backend.render();

        let blockers = backend.terminal_graphics_blockers();
        assert!(
            blockers.is_empty(),
            "layers cover pane images: {blockers:#?}"
        );
    });
}
