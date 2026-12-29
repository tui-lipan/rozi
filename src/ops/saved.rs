//! Search and manage named views and paired devices. Selection and confirmation
//! use stable identities even when filtering or refreshing the list.
use super::focus;
use crate::{
    AppRoot,
    layout::{TileSource, geometry::workspace_tile_bounds},
    state::{SavedPicker, SavedRow, SavedSource, SpatialBookmark},
};
use std::sync::atomic::{AtomicU64, Ordering};
use tui_lipan::prelude::*;

pub(crate) const KEY: &str = "rozi-saved-picker";

#[derive(Clone)]
pub enum Msg {
    Query(String),
    Select(String),
    Jump(String),
    Save,
    Remove(String),
    Loaded(u64, std::result::Result<Vec<SavedRow>, String>),
    Close,
}

pub(crate) fn open(ctx: &mut Context<AppRoot>, devices: bool) -> Update {
    let source = if devices {
        SavedSource::Devices(ctx.state.current().remote_target.clone())
    } else {
        let ws = ctx.state.active_workspace_ref();
        if !ws.spatial_canvas_visible() {
            return Update::none();
        }
        SavedSource::Bookmarks(ws.id)
    };
    ctx.state.saved_picker = Some(SavedPicker {
        source,
        rows: Vec::new(),
        selected: None,
        armed: None,
        loading: None,
        query: String::new(),
    });
    ctx.state.mode = crate::state::Mode::Normal;
    focus::focus_key(ctx, KEY);
    if devices {
        return load_devices(ctx, None);
    }
    refresh_bookmarks(ctx)
}

fn refresh_bookmarks(ctx: &mut Context<AppRoot>) -> Update {
    let ws = ctx.state.active_workspace_ref();
    let rows = ws
        .bookmarks
        .iter()
        .map(|(name, mark)| {
            let (x, y) = mark.view.origin.unwrap_or_default();
            SavedRow {
                id: name.clone(),
                label: name.clone(),
                detail: if mark.view.overview {
                    "Overview".to_owned()
                } else {
                    format!("{x}, {y} · {:.0}%", mark.view.scale * 100.)
                },
            }
        })
        .collect();
    if let Some(picker) = &mut ctx.state.saved_picker {
        picker.rows = rows;
    }
    Update::full()
}

fn load_devices(ctx: &mut Context<AppRoot>, revoke: Option<String>) -> Update {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let Some(picker) = &mut ctx.state.saved_picker else {
        return Update::none();
    };
    let SavedSource::Devices(target) = &picker.source else {
        return Update::none();
    };
    let target = target.clone();
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    picker.loading = Some(token);
    picker.rows.clear();
    picker.selected = None;
    // As with Pair a phone, a unit-test client must never reach the real account.
    if cfg!(test) {
        return Update::full();
    }
    let config = ctx.state.config.remote.unattended();
    Update::full_with_command(ctx.link().command(move |link: CommandLink<crate::Msg>| {
        let result = crate::pairing::devices(target.as_ref(), &config, None, revoke.as_deref())
            .map(|list| {
                list.devices
                    .into_iter()
                    .map(|device| SavedRow {
                        detail: device.id.clone(),
                        id: device.id,
                        label: device.name,
                    })
                    .collect()
            });
        link.send(crate::Msg::Saved(Msg::Loaded(token, result)));
    }))
}

fn close(ctx: &mut Context<AppRoot>) -> Update {
    ctx.state.saved_picker = None;
    focus::request_current_pane_focus(ctx);
    Update::full()
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, msg: Msg) -> Update {
    let Some(picker) = &ctx.state.saved_picker else {
        return Update::none();
    };
    if let SavedSource::Bookmarks(id) = picker.source
        && (ctx.state.current().workspaces.is_empty()
            || ctx.state.active_workspace_ref().id != id
            || !ctx.state.active_workspace_ref().spatial_canvas_visible())
    {
        return close(ctx);
    }
    let picker = ctx.state.saved_picker.as_mut().unwrap();
    match msg {
        Msg::Close => return close(ctx),
        Msg::Query(query) => {
            picker.query = query;
            picker.armed = None;
            picker.selected = None;
        }
        Msg::Select(id) => {
            if picker.selected.as_ref() != Some(&id) {
                picker.armed = None;
            }
            picker.selected = Some(id);
        }
        Msg::Loaded(token, result) if picker.loading == Some(token) => {
            picker.loading = None;
            match result {
                Ok(rows) => picker.rows = rows,
                Err(error) => {
                    crate::pane::pty_events::notify_error(ctx, "Paired devices", error);
                    return close(ctx);
                }
            }
        }
        Msg::Remove(id) if picker.rows.iter().any(|row| row.id == id) => {
            if picker.armed.as_ref() != Some(&id) {
                picker.selected = Some(id.clone());
                picker.armed = Some(id);
                return super::confirm::arm(ctx);
            }
            picker.armed = None;
            if matches!(picker.source, SavedSource::Devices(_)) {
                return load_devices(ctx, Some(id));
            }
            ctx.state.active_workspace_mut().bookmarks.remove(&id);
            return refresh_bookmarks(ctx);
        }
        Msg::Save if matches!(picker.source, SavedSource::Bookmarks(_)) => {
            let name = picker.query.trim().to_owned();
            if name.is_empty() || name.contains(char::is_control) || name.chars().count() > 64 {
                crate::pane::pty_events::notify_info(
                    ctx,
                    "Type a bookmark name of up to 64 characters",
                );
                return Update::full();
            }
            let bounds = workspace_tile_bounds(
                ctx.state.layout_bounds(ctx.viewport()),
                ctx.state.layout_top_gap(),
            );
            let ws = ctx.state.active_workspace_mut();
            let focus = ws
                .panes
                .iter()
                .find(|p| Some(p.id) == ws.focused_pane && ws.place(p.id).is_some())
                .map(|p| (p.id, p.pty_generation));
            let mut view = ws.spatial_view(bounds);
            view.pan_rest = (0., 0.);
            ws.bookmarks.insert(name, SpatialBookmark { view, focus });
            return close(ctx);
        }
        Msg::Jump(name) if matches!(picker.source, SavedSource::Bookmarks(_)) => {
            let ws = ctx.state.active_workspace_ref();
            let Some(mark) = ws.bookmarks.get(&name).copied() else {
                return Update::none();
            };
            if let Some((id, generation)) = mark.focus
                && ws.place(id).is_some()
                && ws
                    .panes
                    .iter()
                    .any(|p| p.id == id && p.pty_generation == generation)
            {
                focus::focus_pane(&mut ctx.state, id);
            }
            ctx.state.active_workspace_mut().spatial = mark.view;
            return close(ctx);
        }
        _ => return Update::none(),
    }
    Update::full()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Msg as RootMsg, input::Action};
    use tui_lipan::TestBackend;

    #[test]
    fn device_removal_follows_the_visible_row_and_requires_confirmation() {
        crate::test_support::on_large_stack(|| {
            let mut ui = TestBackend::new(AppRoot::default());
            ui.dispatch(RootMsg::RunAction(Action::PairedDevices))
                .unwrap();
            let token = ui.state().saved_picker.as_ref().unwrap().loading.unwrap();
            let rows = ["Phone", "Tablet"].map(|name| SavedRow {
                id: name.into(),
                label: name.into(),
                detail: String::new(),
            });
            ui.dispatch(RootMsg::Saved(Msg::Loaded(token, Ok(rows.into()))))
                .unwrap();
            ui.render();
            let remove = KeyEvent::new(KeyCode::Char('k'), KeyMods::CTRL);
            ui.send_key(remove).unwrap();
            ui.render();
            assert_eq!(
                ui.state().saved_picker.as_ref().unwrap().armed.as_deref(),
                Some("Phone")
            );
            ui.send_key(KeyEvent::new(KeyCode::Char('t'), KeyMods::NONE))
                .unwrap();
            ui.render();
            assert!(ui.state().saved_picker.as_ref().unwrap().armed.is_none());
            ui.send_key(remove).unwrap();
            ui.render();
            assert_eq!(
                ui.state().saved_picker.as_ref().unwrap().armed.as_deref(),
                Some("Tablet")
            );
            ui.send_key(remove).unwrap();
            ui.render();
            let picker = ui.state().saved_picker.as_ref().unwrap();
            assert!(picker.armed.is_none() && picker.loading.is_some());
            ui.dispatch(RootMsg::Saved(Msg::Loaded(token, Ok(Vec::new()))))
                .unwrap();
            assert!(ui.state().saved_picker.as_ref().unwrap().loading.is_some());
        });
    }
}
