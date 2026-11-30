//! Rows extensions publish into their own right-click submenus over `rozi menu publish`.
//!
//! Rows are owned as sidebar stream rows are: each producer sends complete snapshots, identified by
//! where it runs, and its stream closing withdraws only its own. Unlike a sidebar tab, a menu shows
//! one place at a time, so a placed producer's rows appear only while the session on screen lies
//! within its placement.

use std::collections::{BTreeMap, HashMap};

use super::SidebarProducerKey;
use crate::control::{ExtensionProvenance, WorkerId};
use crate::platform::ipc::IpcConnection;

/// One published row.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct MenuRowSpec {
    /// What the menu's command receives in `ROZI_MENU_ENTRY`. Unique in the snapshot.
    pub id: String,
    pub label: String,
    /// Shown muted at the right edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Shown dimmed and cannot be chosen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

/// What a menu producer writes, one JSON object per line: the complete current set of its rows.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct MenuSnapshot {
    #[serde(default)]
    pub rows: Vec<MenuRowSpec>,
}

/// Ends a producer's connection when its state is dropped, so a publisher that may no longer
/// publish is told so instead of writing to nobody.
pub struct MenuStreamConnection(std::sync::Mutex<IpcConnection>);

impl MenuStreamConnection {
    pub fn new(connection: IpcConnection) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self(connection.into()))
    }
}

impl Drop for MenuStreamConnection {
    fn drop(&mut self) {
        if let Ok(connection) = self.0.get_mut() {
            let _ = connection.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl std::fmt::Debug for MenuStreamConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MenuStreamConnection")
    }
}

pub struct MenuProducer {
    pub key: SidebarProducerKey,
    /// Who was admitted, checked again whenever the producer's rows are taken or shown.
    pub extension: ExtensionProvenance,
    pub worker: Option<WorkerId>,
    pub connection: std::sync::Arc<MenuStreamConnection>,
    /// The stream currently speaking for this producer; a replaced stream's late lines are ignored.
    pub stream_id: u64,
    pub rows: Vec<MenuRowSpec>,
}

/// Producers by menu id, then by [`SidebarProducerKey::id`], which keeps them in a stable order.
#[derive(Default)]
pub struct MenuStreams {
    pub menus: HashMap<String, BTreeMap<String, MenuProducer>>,
}
