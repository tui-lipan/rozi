//! Admitting `rozi menu publish` producers and taking their snapshots. See
//! [`crate::state::MenuStreams`] for the ownership rules.

use std::collections::HashSet;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::config::{MenuContent, menus::MAX_ENTRIES};
use crate::control::{ControlErrorCode, ControlResponse, ExtensionProvenance, WorkerId};
use crate::state::{HostKey, MenuProducer, MenuRowSpec, MenuSnapshot, SidebarProducerKey, State};

/// A row id travels in an environment variable, so it stays short and printable.
const MAX_ROW_ID_BYTES: usize = 256;

#[derive(Clone, Debug)]
pub struct MenuStreamOpen {
    pub stream_id: u64,
    pub menu: String,
    pub name: Option<String>,
    pub extension: Option<ExtensionProvenance>,
    pub worker: Option<WorkerId>,
}

#[derive(Clone, Debug)]
pub enum MenuStreamMsg {
    /// A `menu-publish` stream asks to join a menu. `ack` answers with the menu and producer it was
    /// admitted as, or the refusal to send back.
    Open {
        open: Box<MenuStreamOpen>,
        ack: std::sync::mpsc::Sender<std::result::Result<(String, String), ControlResponse>>,
    },
    Snapshot {
        stream_id: u64,
        menu: String,
        producer: String,
        snapshot: MenuSnapshot,
    },
    Closed {
        stream_id: u64,
        menu: String,
        producer: String,
    },
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, msg: MenuStreamMsg) -> Update {
    match msg {
        MenuStreamMsg::Open { open, ack } => {
            let _ = ack.send(admit(&mut ctx.state, *open));
        }
        MenuStreamMsg::Snapshot {
            stream_id,
            menu,
            producer,
            snapshot,
        } => {
            if let Some(current) = producer_mut(&mut ctx.state, &menu, &producer, stream_id) {
                current.rows = valid_rows(snapshot.rows);
            }
        }
        MenuStreamMsg::Closed {
            stream_id,
            menu,
            producer,
        } => {
            if producer_mut(&mut ctx.state, &menu, &producer, stream_id).is_some()
                && let Some(producers) = ctx.state.menu_streams.menus.get_mut(&menu)
            {
                producers.remove(&producer);
                if producers.is_empty() {
                    ctx.state.menu_streams.menus.remove(&menu);
                }
            }
        }
    }
    // An open menu keeps the rows it opened with, so nothing on screen changes here.
    Update::none()
}

fn producer_mut<'a>(
    state: &'a mut State,
    menu: &str,
    producer: &str,
    stream_id: u64,
) -> Option<&'a mut MenuProducer> {
    state
        .menu_streams
        .menus
        .get_mut(menu)?
        .get_mut(producer)
        .filter(|current| current.stream_id == stream_id)
}

fn admit(
    state: &mut State,
    open: MenuStreamOpen,
) -> std::result::Result<(String, String), ControlResponse> {
    let refuse = |code, message: &str| ControlResponse::error_with(code, message);
    let Some(extension) = open.extension else {
        return Err(refuse(
            ControlErrorCode::NotPermitted,
            "only an extension's processes publish to its menus",
        ));
    };
    if !crate::config::provenance_is_active(&state.extension_generations, &extension) {
        return Err(refuse(
            ControlErrorCode::ExtensionInactive,
            "extension is not active",
        ));
    }
    let id = format!("{}.{}", extension.id, open.menu);
    let Some(menu) = state.config.context_menus.iter().find(|menu| menu.id == id) else {
        return Err(refuse(
            ControlErrorCode::InvalidArgument,
            &format!("no context menu `{id}`"),
        ));
    };
    let MenuContent::Stream { command } = &menu.content else {
        return Err(refuse(
            ControlErrorCode::InvalidRequest,
            &format!("context menu `{id}` is not a stream menu"),
        ));
    };
    let binding = match open.worker {
        Some(worker) => Some(
            crate::ops::extension_workers::live_worker(state, worker)?
                .binding
                .clone(),
        ),
        None => None,
    };
    // Another host's rows are that host's words. They may choose what runs there, never what a
    // process on this machine is handed.
    if binding
        .as_ref()
        .is_some_and(|binding| binding.host != HostKey::Local)
        && crate::ops::placement::placed_command(state, command).is_none()
    {
        return Err(refuse(
            ControlErrorCode::NotPermitted,
            &format!("`{command}` runs on the client, so another host may not publish its rows"),
        ));
    }
    if open
        .name
        .as_deref()
        .is_some_and(|name| !crate::ops::published_rows::publisher_name_is_valid(name))
    {
        return Err(refuse(
            ControlErrorCode::InvalidArgument,
            "a producer name is 1 to 64 lowercase letters, digits, `-`, or `_`",
        ));
    }
    let key = SidebarProducerKey {
        binding,
        name: open.name,
    };
    let producer = key.id();
    let producers = state.menu_streams.menus.entry(id.clone()).or_default();
    // A restarted producer keeps its rows until its first snapshot replaces them.
    let rows = producers
        .remove(&producer)
        .map(|previous| previous.rows)
        .unwrap_or_default();
    producers.insert(
        producer.clone(),
        MenuProducer {
            key,
            extension: extension.id,
            stream_id: open.stream_id,
            rows,
        },
    );
    Ok((id, producer))
}

fn valid_rows(rows: Vec<MenuRowSpec>) -> Vec<MenuRowSpec> {
    let mut seen = HashSet::new();
    rows.into_iter()
        .filter_map(|mut row| {
            row.label = crate::config::menus::clean_label(&row.label)?;
            row.detail = row
                .detail
                .as_deref()
                .and_then(crate::config::menus::clean_label);
            let valid = !row.id.is_empty()
                && row.id.len() <= MAX_ROW_ID_BYTES
                && !row.id.chars().any(char::is_control)
                && seen.insert(row.id.clone());
            valid.then_some(row)
        })
        .take(MAX_ENTRIES)
        .collect()
}

/// The rows of a stream menu that apply to the session on screen.
pub(crate) fn visible_rows<'a>(
    state: &'a State,
    menu: &str,
) -> impl Iterator<Item = (&'a str, &'a MenuRowSpec)> {
    state
        .menu_streams
        .menus
        .get(menu)
        .into_iter()
        .flatten()
        .filter(|(_, producer)| {
            producer
                .key
                .binding
                .as_ref()
                .is_none_or(|binding| crate::ops::extension_workers::in_scope(state, binding))
        })
        .flat_map(|(id, producer)| producer.rows.iter().map(move |row| (id.as_str(), row)))
        .take(MAX_ENTRIES)
}

/// Drop the producers of extensions whose generation retired.
pub(crate) fn unload_extensions(state: &mut State, stale: &HashSet<String>) {
    state.menu_streams.menus.retain(|_, producers| {
        producers.retain(|_, producer| !stale.contains(&producer.extension));
        !producers.is_empty()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, LinkAction, MenuContribution, MenuTarget};

    fn row(id: &str, label: &str) -> MenuRowSpec {
        MenuRowSpec {
            id: id.into(),
            label: label.into(),
            detail: None,
            disabled: false,
        }
    }

    /// A row id ends up in a process environment and a label in the terminal.
    #[test]
    fn rows_that_cannot_be_passed_on_or_drawn_are_dropped() {
        let long = "x".repeat(MAX_ROW_ID_BYTES + 1);
        let kept = valid_rows(vec![
            row("claude", "Claude \u{1b}[31mCode"),
            row("claude", "Again"),
            row("a\0b", "Nul"),
            row("a\nb", "Newline"),
            row("", "Empty"),
            row(&long, "Long"),
            row("blank", " \n "),
        ]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "claude");
        assert!(!kept[0].label.contains('\u{1b}'));
    }

    #[test]
    fn only_the_owning_extension_publishes_and_only_to_a_stream_menu() {
        let menu = |id: &str, content| MenuContribution {
            id: id.into(),
            label: "Menu".into(),
            on: vec![MenuTarget::Pane],
            content,
            hidden: false,
        };
        let config = Config {
            context_menus: vec![
                menu(
                    "tools.live",
                    MenuContent::Stream {
                        command: "tools.open".into(),
                    },
                ),
                menu(
                    "tools.static",
                    MenuContent::Action(LinkAction::Command("tools.open".into())),
                ),
            ],
            ..Config::default()
        };
        let mut state = State::new(config, tui_lipan::Theme::default());
        for id in ["tools", "other"] {
            state
                .extension_generations
                .insert(id.to_string(), "gen".to_string());
        }
        let open = |menu: &str, extension: Option<&str>, generation: &str| MenuStreamOpen {
            stream_id: 1,
            menu: menu.into(),
            name: None,
            extension: extension.map(|id| ExtensionProvenance {
                id: id.into(),
                generation: generation.into(),
            }),
            worker: None,
        };
        assert!(admit(&mut state, open("live", None, "gen")).is_err());
        assert!(admit(&mut state, open("tools.live", None, "gen")).is_err());
        assert!(admit(&mut state, open("live", Some("other"), "gen")).is_err());
        assert!(admit(&mut state, open("live", Some("tools"), "old")).is_err());
        assert!(admit(&mut state, open("static", Some("tools"), "gen")).is_err());
        assert!(admit(&mut state, open("live", Some("tools"), "gen")).is_ok());
    }

    /// Another host's rows never reach a command that runs on this client, and show only while a
    /// session on that host is on screen.
    #[test]
    fn a_remote_hosts_rows_stay_with_that_host() {
        use crate::session::remote::RemoteTarget;
        use crate::state::{WorkerBinding, WorkerKind, WorkerRuntime};

        let target = RemoteTarget::Alias("pc".into());
        let binding = WorkerBinding {
            host: HostKey::Remote(target.clone()),
            session: None,
        };
        let config = Config {
            context_menus: vec![MenuContribution {
                id: "tools.live".into(),
                label: "Menu".into(),
                on: vec![MenuTarget::Pane],
                content: MenuContent::Stream {
                    command: "tools.open".into(),
                },
                hidden: false,
            }],
            ..Config::default()
        };
        let mut state = State::new(config, tui_lipan::Theme::default());
        state
            .extension_generations
            .insert("tools".to_string(), "gen".to_string());
        let extension = ExtensionProvenance {
            id: "tools".into(),
            generation: "gen".into(),
        };
        let worker = state
            .extension_workers
            .issue(
                extension.clone(),
                crate::config::Placement::EachHost,
                binding.clone(),
                WorkerRuntime(1),
                WorkerKind::Service {
                    name: "tools.watch".into(),
                },
            )
            .id;
        let refused = admit(
            &mut state,
            MenuStreamOpen {
                stream_id: 1,
                menu: "live".into(),
                name: None,
                extension: Some(extension),
                worker: Some(worker),
            },
        )
        .unwrap_err();
        assert_eq!(refused.code, Some(ControlErrorCode::NotPermitted));

        let key = SidebarProducerKey {
            binding: Some(binding),
            name: None,
        };
        state.menu_streams.menus.insert(
            "tools.live".into(),
            [(
                key.id(),
                MenuProducer {
                    key,
                    extension: "tools".into(),
                    stream_id: 1,
                    rows: vec![row("claude", "Claude")],
                },
            )]
            .into(),
        );
        state.current_mut().session_attached = true;
        assert_eq!(visible_rows(&state, "tools.live").count(), 0);
        state.current_mut().remote_target = Some(target);
        assert_eq!(visible_rows(&state, "tools.live").count(), 1);
    }
}
