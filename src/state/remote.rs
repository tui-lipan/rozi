use std::collections::HashMap;

use super::HostRegistry;

/// How far a connection the user asked for has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectStage {
    /// ssh is reaching the host and authenticating.
    Connecting,
    /// ssh works, and no known rozi answered: looking for one, or offering to install it.
    FindingRozi,
    /// Rozi is there, and is being asked for its sessions.
    ListingSessions,
}

/// A connection the user asked for, from the request until the host answers or it is called off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostConnection {
    pub target: crate::session::remote::RemoteTarget,
    /// Which attempt this is. An answer or a prompt from one that was called off matches none.
    pub epoch: u64,
    pub stage: ConnectStage,
    /// The session `startup = "last"` remembered on this host. Opened when the host still lists it
    /// and dropped otherwise: `last` reopens a session, it never revives one.
    pub resume: Option<String>,
    /// The user already saw why it fails, such as an install that did not work out.
    pub failure_told: bool,
}

/// Live remote-host monitor, cache, and discovery state.
///
/// These fields are one subsystem: host registry rows, SSH monitors, probe generations, and the
/// last-seen session cache. Overlay pickers and attachment lifecycle still live on [`super::State`].
#[derive(Default)]
pub struct RemoteRuntimeState {
    /// This client's launch snapshot, updated by its own explicit host actions only.
    pub reconnect_hosts: Vec<crate::session::remote::RemoteTarget>,
    /// Explicit connections waiting for their first successful probe or monitor snapshot.
    pub remember_on_reach: Vec<crate::session::remote::RemoteTarget>,
    /// A global-last launch waits for a live snapshot before resuming this session.
    pub(crate) startup_resume: Option<(crate::session::remote::RemoteTarget, String)>,
    /// Global remote-discovery generation. Unlike picker-local state, this survives closing and
    /// reopening the picker so a late result can never match a newer request by accident.
    pub probe_epoch: u64,
    /// Remote shutdowns awaiting their worker result, independent of picker lifetime.
    pub killing_sessions: Vec<(String, crate::session::remote::RemoteTarget)>,
    /// Known remote hosts for the unified Sessions view: configured aliases, recent ad-hoc targets,
    /// and hosts a live attachment targets. Seeded when the Sessions view opens; carries the
    /// per-host expand/collapse and error state that must survive the recurring session sweep.
    pub hosts: HostRegistry,
    pub(crate) monitors: Vec<crate::session::remote::monitor::Monitor>,
    pub(crate) monitor_generation: u64,
    /// Client-owned reverse peer bridges to connected hosts configured under `[remote.peers.*]`.
    /// Dropping an entry closes its SSH channel and unlinks its bridge endpoint on the far host.
    pub(crate) peer_bridges: Vec<crate::session::remote::peer_bridge::PeerBridge>,
    /// The last agent snapshot each connected host's monitor reported, keyed the way every other
    /// runtime map on a host is. Absent for a host that is disconnected, unreachable, or forgotten.
    pub(crate) agents:
        HashMap<crate::session::remote::RemoteTarget, Vec<crate::session::protocol::AgentSummary>>,
    /// The checkouts each connected host's sessions work in, from the same monitor snapshot as
    /// [`Self::agents`] and dropped with it.
    pub(crate) projects: HashMap<
        crate::session::remote::RemoteTarget,
        Vec<crate::session::protocol::ProjectSummary>,
    >,
    pub(crate) live_sessions: Vec<crate::session::discovery::DiscoveredSession>,
    /// Connections the user asked for that have not been answered yet, one per host. Their hosts
    /// read as [`super::HostProbe::InFlight`], and no monitor starts on them until they settle.
    connections: Vec<HostConnection>,
    /// Hosts typed or picked from `~/.ssh/config` that are saved once they are reached. Until then
    /// they are listed for this run only, so a mistyped name does not outlive it.
    pub save_on_reach: Vec<crate::session::remote::RemoteTarget>,
    /// The hosts `~/.ssh/config` names, as of the last time Sessions opened.
    pub ssh_config_hosts: Vec<crate::session::remote::RemoteTarget>,
    /// Hosts added, typed, or edited in Sessions during this run, merged into the saved roster
    /// whenever the registry is reseeded.
    ///
    /// The roster is normally read back from disk, which makes every row depend on a write having
    /// succeeded — and a write into a state directory that is not private to its owner does not.
    /// Holding them here too means a host the user just added is listed for the rest of the
    /// session whatever the filesystem did, so a failed connection leaves a row to retry rather
    /// than a toast about a host that is no longer anywhere.
    pub added_hosts: Vec<crate::session::remote::RemoteTarget>,
    /// Last-seen sessions per remote host, loaded from disk when the Sessions view is seeded and
    /// refreshed on each successful probe. Lets an offline or unreachable host still list the
    /// workplaces it had, rather than reading as empty. Convenience only — never authoritative, and
    /// it holds no credentials.
    pub session_cache: crate::session::HostSessionCache,
}

impl RemoteRuntimeState {
    pub(crate) fn arm_reconnect(&mut self, target: &crate::session::remote::RemoteTarget) {
        if !self.remember_on_reach.contains(target) {
            self.remember_on_reach.push(target.clone());
        }
    }

    pub(crate) fn disarm_reconnect(&mut self, target: &crate::session::remote::RemoteTarget) {
        self.remember_on_reach.retain(|entry| entry != target);
    }

    pub(crate) fn session_is_killing(
        &self,
        entry: &crate::session::discovery::DiscoveredSession,
    ) -> bool {
        entry.remote_target.as_ref().is_some_and(|target| {
            self.killing_sessions
                .iter()
                .any(|(name, remote)| name == &entry.name && remote == target)
        })
    }

    /// Start a connection to `target`, returning the epoch its answer has to carry. `None` when
    /// one is already under way: a second ssh would only race the first to the same answer.
    pub(crate) fn begin_connection(
        &mut self,
        target: &crate::session::remote::RemoteTarget,
        resume: Option<String>,
    ) -> Option<u64> {
        if self.is_connecting(target) {
            return None;
        }
        // The foreground connection replaces the monitor, whose snapshots would race its answer.
        self.monitors.retain(|monitor| &monitor.target != target);
        if let Some(entry) = self.hosts.get_mut(target) {
            entry.probe = super::HostProbe::InFlight;
        }
        self.probe_epoch = self.probe_epoch.wrapping_add(1);
        self.connections.push(HostConnection {
            target: target.clone(),
            epoch: self.probe_epoch,
            stage: ConnectStage::Connecting,
            resume,
            failure_told: false,
        });
        Some(self.probe_epoch)
    }

    pub fn connection(
        &self,
        target: &crate::session::remote::RemoteTarget,
    ) -> Option<&HostConnection> {
        self.connections
            .iter()
            .find(|connection| &connection.target == target)
    }

    pub fn is_connecting(&self, target: &crate::session::remote::RemoteTarget) -> bool {
        self.connection(target).is_some()
    }

    /// The connection attempt `epoch` stands for, unless it was answered or called off.
    pub(crate) fn connection_at(&self, epoch: u64) -> Option<&HostConnection> {
        self.connections
            .iter()
            .find(|connection| connection.epoch == epoch)
    }

    /// Note that attempt `epoch` got to `stage`. Returns whether it is still wanted.
    pub(crate) fn advance_connection(&mut self, epoch: u64, stage: ConnectStage) -> bool {
        let connection = self
            .connections
            .iter_mut()
            .find(|connection| connection.epoch == epoch);
        if let Some(connection) = connection {
            connection.stage = stage;
            return true;
        }
        false
    }

    /// Note that the user is being told why attempt `epoch` fails, so its answer need not repeat it.
    /// Returns whether it is still wanted.
    pub(crate) fn tell_failure(&mut self, epoch: u64) -> bool {
        let connection = self
            .connections
            .iter_mut()
            .find(|connection| connection.epoch == epoch);
        if let Some(connection) = connection {
            connection.failure_told = true;
            return true;
        }
        false
    }

    /// Take the attempt an answer belongs to. The caller settles the host's probe.
    pub(crate) fn finish_connection(&mut self, epoch: u64) -> Option<HostConnection> {
        let index = self
            .connections
            .iter()
            .position(|connection| connection.epoch == epoch)?;
        Some(self.connections.remove(index))
    }

    /// Give up on the connection under way to `target`, returning its epoch.
    ///
    /// The ssh keeps running to its own conclusion. Its answer matches no attempt by then, so it
    /// cannot revive a host the user has moved on from.
    pub(crate) fn cancel_connection(
        &mut self,
        target: &crate::session::remote::RemoteTarget,
    ) -> Option<u64> {
        let epoch = self.connection(target)?.epoch;
        self.finish_connection(epoch);
        self.disarm_reconnect(target);
        if let Some(entry) = self.hosts.get_mut(target)
            && entry.probe == super::HostProbe::InFlight
        {
            entry.probe = super::HostProbe::Idle;
        }
        Some(epoch)
    }
}

impl super::State {
    /// Compact host labels remain readable; colliding exact targets expose their reversible specs.
    pub fn remote_target_label(&self, target: &crate::session::remote::RemoteTarget) -> String {
        let label = target.display_label();
        let picker_targets = self.session_picker.iter().flat_map(|picker| {
            picker
                .entries
                .iter()
                .filter_map(|entry| entry.remote_target.as_ref())
                .chain(picker.tab.remote_target())
        });
        let agent_tab_target = self
            .agent_picker
            .as_ref()
            .and_then(|picker| match &picker.tab {
                super::AgentPickerTab::Session { target, .. } => target.as_ref(),
                super::AgentPickerTab::All => None,
            });
        let collision = self
            .remote
            .hosts
            .iter()
            .map(|entry| &entry.target)
            .chain(self.remote.agents.keys())
            .chain(
                self.remote
                    .live_sessions
                    .iter()
                    .filter_map(|entry| entry.remote_target.as_ref()),
            )
            .chain(picker_targets)
            .chain(self.current().remote_target.as_ref())
            .chain(self.active_launcher_scope())
            .chain(
                self.background
                    .values()
                    .filter_map(|attachment| attachment.remote_target.as_ref()),
            )
            .chain(self.ports.iter().map(|(key, _)| &key.target))
            .chain(agent_tab_target)
            .any(|other| other != target && other.display_label() == label);
        if collision {
            format!("{label} ({})", target.to_spec())
        } else {
            label
        }
    }

    /// Filtering and row actions use the same visible labels and exact target specs.
    pub(crate) fn matches_session_query(
        &self,
        entry: &crate::session::discovery::DiscoveredSession,
        query_lower: &str,
    ) -> bool {
        query_lower.is_empty()
            || entry.name.to_ascii_lowercase().contains(query_lower)
            || entry.remote_target.as_ref().is_some_and(|target| {
                self.remote_target_label(target)
                    .to_ascii_lowercase()
                    .contains(query_lower)
                    || target.to_spec().to_ascii_lowercase().contains(query_lower)
                    || format!("{}@{}", entry.name, self.remote_target_label(target))
                        .to_ascii_lowercase()
                        .contains(query_lower)
                    || format!("{}@{}", entry.name, target.to_spec())
                        .to_ascii_lowercase()
                        .contains(query_lower)
            })
            || entry
                .remote_target
                .as_ref()
                .map(|target| target.display_label())
                .or_else(|| entry.host.clone())
                .is_some_and(|host| {
                    format!("{}@{host}", entry.name)
                        .to_ascii_lowercase()
                        .contains(query_lower)
                })
    }
}
