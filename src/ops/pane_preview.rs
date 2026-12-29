//! Inspect only the terminal this client already has. In particular, never attach or
//! ask a program to activate a hidden conversation in order to preview it.

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::state::{AgentLocation, PanePreview};

pub(crate) fn open(ctx: &mut Context<AppRoot>, location: AgentLocation) -> Update {
    if ctx.state.pane_preview.is_some() {
        return Update::none();
    }
    let preview = match PanePreview::new(&ctx.state, &location) {
        Ok(preview) => preview,
        Err(reason) => {
            crate::pane::pty_events::notify_info(ctx, reason);
            return Update::full();
        }
    };
    ctx.state.sidebar.pending_row_close = None;
    ctx.state.sidebar.focused = false;
    ctx.state.pane_preview = Some(preview);
    ctx.request_focus(crate::view::PANE_PREVIEW_KEYS);
    Update::full()
}

pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    let Some(preview) = ctx.state.pane_preview.take() else {
        return Update::none();
    };
    if ctx.state.agent_picker.is_some() {
        crate::ops::focus::request_agent_picker_focus(ctx);
    } else if preview.return_to_sidebar && ctx.state.sidebar.active_shown_panel().is_some() {
        ctx.state.sidebar.focused = true;
        crate::update::sidebar::refocus_body(ctx);
    } else {
        crate::ops::focus::request_current_pane_focus(ctx);
    }
    Update::full()
}
