//! Admitting `rozi menu publish` producers and taking their snapshots. See
//! [`crate::state::MenuStreams`] for the ownership rules.

use std::collections::HashSet;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::config::{MenuContent, menus::MAX_ENTRIES};
use crate::control::{ControlErrorCode, ControlResponse, ExtensionProvenance, WorkerId};
use crate::state::{
    HostKey, MenuProducer, MenuRowSpec, MenuSnapshot, MenuStreamConnection, SidebarProducerKey,
    State, WorkerBinding,
};

/// A row id travels in an environment variable, so it stays short and printable.
const MAX_ROW_ID_BYTES: usize = 256;

#[derive(Clone, Debug)]
pub struct MenuStreamOpen {
    pub stream_id: u64,
    pub menu: String,
    pub name: Option<String>,
    pub extension: Option<ExtensionProvenance>,
    pub worker: Option<WorkerId>,
    pub connection: std::sync::Arc<MenuStreamConnection>,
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
            reap(&mut ctx.state);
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
    let command = command.clone();
    let binding = match open.worker {
        Some(worker) => Some(
            crate::ops::extension_workers::live_worker(state, worker)?
                .binding
                .clone(),
        ),
        None => None,
    };
    if !rows_may_reach(state, binding.as_ref(), &command) {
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
            extension,
            worker: open.worker,
            connection: open.connection,
            stream_id: open.stream_id,
            rows,
        },
    );
    Ok((id, producer))
}

/// Another host's rows are that host's words. They may choose what runs there, never what a process
/// on this machine is handed.
fn rows_may_reach(state: &State, binding: Option<&WorkerBinding>, command: &str) -> bool {
    binding.is_none_or(|binding| binding.host == HostKey::Local)
        || crate::ops::placement::placed_command(state, command).is_some()
}

/// Whether `producer` would still be admitted to `menu`: its generation is active, its worker's
/// credential was not revoked, and the menu still takes its rows.
fn authorized(state: &State, menu: &str, producer: &MenuProducer) -> bool {
    let Some(MenuContent::Stream { command }) = state
        .config
        .context_menus
        .iter()
        .find(|candidate| candidate.id == menu)
        .map(|menu| &menu.content)
    else {
        return false;
    };
    crate::config::provenance_is_active(&state.extension_generations, &producer.extension)
        && producer
            .worker
            .is_none_or(|worker| crate::ops::extension_workers::live_worker(state, worker).is_ok())
        && rows_may_reach(state, producer.key.binding.as_ref(), command)
}

/// Drop and disconnect producers that may no longer publish. A revoked worker is not trusted to
/// have stopped: another host may keep its process and its connection.
pub(crate) fn reap(state: &mut State) {
    if state.menu_streams.menus.is_empty() {
        return;
    }
    let mut menus = std::mem::take(&mut state.menu_streams.menus);
    menus.retain(|menu, producers| {
        producers.retain(|_, producer| authorized(state, menu, producer));
        !producers.is_empty()
    });
    state.menu_streams.menus = menus;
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
    menu: &'a str,
) -> impl Iterator<Item = (&'a str, &'a MenuRowSpec)> {
    state
        .menu_streams
        .menus
        .get(menu)
        .into_iter()
        .flatten()
        .filter(move |(_, producer)| authorized(state, menu, producer))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, LinkAction, MenuContribution, MenuTarget};

    /// A producer's connection, and the publisher's end of it.
    fn connection() -> (
        std::sync::Arc<MenuStreamConnection>,
        crate::platform::ipc::IpcConnection,
    ) {
        use crate::platform::ipc::IpcEndpoint;

        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("private");
        crate::platform::fs_security::ensure_private_dir(&directory).unwrap();
        // A Windows pipe is named after the file alone, and tests run in parallel.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let name = format!(
            "menu-{}-{}.sock",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let endpoint = IpcEndpoint::at_path(directory.join(name));
        let listener = endpoint.bind().unwrap().into_listener();
        listener.set_nonblocking(false).unwrap();
        let accepting = std::thread::spawn(move || listener.accept().unwrap());
        let publisher = endpoint.connect().unwrap();
        // Set while connected: macOS refuses it once the other end is gone.
        publisher
            .set_read_timeout(Some(std::time::Duration::from_millis(200)))
            .unwrap();
        let connection = MenuStreamConnection::new(accepting.join().unwrap());
        (connection, publisher)
    }

    /// Whether rozi has ended the publisher's connection.
    fn ended(publisher: &mut crate::platform::ipc::IpcConnection) -> bool {
        use std::io::Read;

        match publisher.read(&mut [0]) {
            Ok(read) => read == 0,
            Err(error) => !matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
        }
    }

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
            connection: connection().0,
        };
        assert!(admit(&mut state, open("live", None, "gen")).is_err());
        assert!(admit(&mut state, open("tools.live", None, "gen")).is_err());
        assert!(admit(&mut state, open("live", Some("other"), "gen")).is_err());
        assert!(admit(&mut state, open("live", Some("tools"), "old")).is_err());
        assert!(admit(&mut state, open("static", Some("tools"), "gen")).is_err());
        assert!(admit(&mut state, open("live", Some("tools"), "gen")).is_ok());
    }

    fn live_menu(command: &str) -> MenuContribution {
        MenuContribution {
            id: "tools.live".into(),
            label: "Menu".into(),
            on: vec![MenuTarget::Pane],
            content: MenuContent::Stream {
                command: command.into(),
            },
            hidden: false,
        }
    }

    fn state_with(menu: MenuContribution) -> State {
        let mut state = State::new(
            Config {
                context_menus: vec![menu],
                ..Config::default()
            },
            tui_lipan::Theme::default(),
        );
        state
            .extension_generations
            .insert("tools".to_string(), "gen".to_string());
        state
    }

    /// Admit a producer running as a worker on `host`, and give it a row.
    fn publish(
        state: &mut State,
        host: HostKey,
    ) -> (
        std::result::Result<String, ControlResponse>,
        WorkerId,
        crate::platform::ipc::IpcConnection,
    ) {
        use crate::state::{WorkerKind, WorkerRuntime};

        let extension = ExtensionProvenance {
            id: "tools".into(),
            generation: "gen".into(),
        };
        let worker = state
            .extension_workers
            .issue(
                extension.clone(),
                crate::config::Placement::EachHost,
                WorkerBinding {
                    host,
                    session: None,
                },
                WorkerRuntime(1),
                WorkerKind::Service {
                    name: "tools.watch".into(),
                },
            )
            .id;
        let (connection, publisher) = connection();
        let admitted = admit(
            state,
            MenuStreamOpen {
                stream_id: 1,
                menu: "live".into(),
                name: None,
                extension: Some(extension),
                worker: Some(worker),
                connection,
            },
        )
        .map(|(_, producer)| {
            producer_mut(state, "tools.live", &producer, 1)
                .expect("admitted")
                .rows = vec![row("claude", "Claude")];
            producer
        });
        (admitted, worker, publisher)
    }

    fn rows(state: &State) -> usize {
        visible_rows(state, "tools.live").count()
    }

    /// A producer is dropped and disconnected as soon as it would no longer be admitted, however it
    /// lost that. Nothing is shown or taken in between, even before the drop.
    #[test]
    fn a_producer_outlives_neither_its_credential_nor_its_generation_nor_its_menu() {
        type Loss = fn(&mut State, WorkerId);
        let losses: [(&str, Loss); 4] = [
            ("credential", |state, worker| {
                state.extension_workers.revoke(worker);
            }),
            ("generation", |state, _| {
                state
                    .extension_generations
                    .insert("tools".to_string(), "next".to_string());
            }),
            ("extension", |state, _| {
                state.extension_generations.clear();
            }),
            ("menu", |state, _| state.config.context_menus.clear()),
        ];
        for (case, lose) in losses {
            let mut state = state_with(live_menu("tools.open"));
            state.current_mut().session_attached = true;
            let (admitted, worker, mut publisher) = publish(&mut state, HostKey::Local);
            let producer = admitted.expect("admitted");
            reap(&mut state);
            assert_eq!(rows(&state), 1, "{case}");
            assert!(!ended(&mut publisher), "{case}: still connected");

            lose(&mut state, worker);
            assert_eq!(rows(&state), 0, "{case}: shown before the drop");
            reap(&mut state);
            assert!(
                producer_mut(&mut state, "tools.live", &producer, 1).is_none(),
                "{case}: a later snapshot has nowhere to land"
            );
            assert!(ended(&mut publisher), "{case}: left connected");
        }
    }

    /// Another host's rows never reach a command that runs on this client, whether the menu ran it
    /// when the stream opened or runs it now, and show only while a session on that host is on
    /// screen.
    #[test]
    fn a_remote_hosts_rows_stay_with_that_host() {
        use crate::session::remote::RemoteTarget;

        let target = RemoteTarget::Alias("pc".into());
        let host = HostKey::Remote(target.clone());
        let mut state = state_with(live_menu("tools.open"));
        let (refused, ..) = publish(&mut state, host.clone());
        assert_eq!(
            refused.unwrap_err().code,
            Some(ControlErrorCode::NotPermitted)
        );

        let mut state = state_with(live_menu("tools.placed"));
        state.config.extension_placements = placements_with("tools.placed");
        let (admitted, _, mut publisher) = publish(&mut state, host);
        admitted.expect("the command runs on the host");
        state.current_mut().session_attached = true;
        assert_eq!(rows(&state), 0);
        state.current_mut().remote_target = Some(target);
        assert_eq!(rows(&state), 1);

        state.config.context_menus = vec![live_menu("tools.open")];
        assert_eq!(rows(&state), 0);
        reap(&mut state);
        assert!(ended(&mut publisher));
    }

    fn placements_with(
        command: &str,
    ) -> std::collections::BTreeMap<String, crate::config::SharedPlacements> {
        let placements = crate::config::ExtensionPlacements {
            id: "tools".into(),
            platforms: Vec::new(),
            local_dir: String::new(),
            bundle: std::sync::Arc::new(
                crate::extension_runtime::bundle::Bundle::from_files(Vec::new()).unwrap(),
            ),
            commands: [(
                command.to_string(),
                crate::config::PlacedCommand {
                    placement: crate::config::Placement::ActiveSession,
                    launch: crate::config::LaunchTemplate::Direct(vec!["true".into()]),
                },
            )]
            .into(),
            tabs: Default::default(),
            services: Vec::new(),
            client_unsupported: None,
        };
        [("tools".to_string(), std::sync::Arc::new(placements))].into()
    }
}
