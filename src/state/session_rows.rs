use crate::session::remote::{RemoteTarget, TypedTargetError, parse_typed_target};

use super::{HostEntry, SessionPickerState, SessionPickerTab, State};

/// One row of the Sessions picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionPickerRow {
    /// A session, by its index into [`SessionPickerState::entries`].
    Session(usize),
    /// A known host.
    Host(RemoteTarget),
    /// A host rozi has not used, named in `~/.ssh/config`.
    SshConfig(RemoteTarget),
    /// The host the query itself spells out.
    Typed(RemoteTarget),
}

impl SessionPickerRow {
    /// The host this row opens. `None` for a session, which has its own actions.
    pub fn host(&self) -> Option<&RemoteTarget> {
        match self {
            Self::Session(_) => None,
            Self::Host(target) | Self::SshConfig(target) | Self::Typed(target) => Some(target),
        }
    }
}

impl State {
    /// The rows of the Sessions picker's tab under its query, in the order they are offered.
    ///
    /// A tab lists its own sessions, and **Hosts** lists the known hosts. A search finds hosts on
    /// every tab, after the sessions: a session is somewhere to be, a host only somewhere to look.
    /// Names from `~/.ssh/config` and the address being typed appear only while searching, so the
    /// list at rest is the user's own hosts. A host spelled out in full comes before the ones that
    /// only contain what was typed, or `Enter` on `box` would open `mybox`.
    pub fn session_picker_rows(&self, picker: &SessionPickerState) -> Vec<SessionPickerRow> {
        let query = picker.input.text().trim().to_ascii_lowercase();
        let mut rows: Vec<_> = picker
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| picker.in_tab(entry) && self.matches_session_query(entry, &query))
            .map(|(index, _)| SessionPickerRow::Session(index))
            .collect();
        if query.is_empty() && picker.tab != SessionPickerTab::Hosts {
            return rows;
        }
        let typed = parse_typed_target(picker.input.text()).ok();
        let sessions = rows.len();
        // A host's own tab is already open on it.
        let here = picker.tab.remote_target();
        rows.extend(
            self.remote
                .hosts
                .iter()
                .filter(|host| Some(&host.target) != here)
                .filter(|host| {
                    typed.as_ref() == Some(&host.target) || matches_host_query(host, &query)
                })
                .map(|host| SessionPickerRow::Host(host.target.clone())),
        );
        if query.is_empty() {
            return rows;
        }
        rows.extend(
            self.remote
                .ssh_config_hosts
                .iter()
                .filter(|target| self.remote.hosts.get(target).is_none() && Some(*target) != here)
                .filter(|target| {
                    typed.as_ref() == Some(*target)
                        || target.host().to_ascii_lowercase().contains(&query)
                })
                .map(|target| SessionPickerRow::SshConfig(target.clone())),
        );
        if let Some(typed) = typed
            && Some(&typed) != here
            && !rows.iter().any(|row| row.host() == Some(&typed))
        {
            rows.push(SessionPickerRow::Typed(typed));
        }
        rows[sessions..].sort_by_key(|row| !self.is_spelled_out(picker, row));
        rows
    }

    /// Whether `row` is a listed host the query names in full.
    pub fn is_spelled_out(&self, picker: &SessionPickerState, row: &SessionPickerRow) -> bool {
        !matches!(row, SessionPickerRow::Typed(_))
            && row.host().is_some()
            && parse_typed_target(picker.input.text()).ok().as_ref() == row.host()
    }

    /// Why the Sessions query cannot be connected to, when it asks for something rozi refuses.
    pub fn session_picker_refusal(&self, picker: &SessionPickerState) -> Option<String> {
        match parse_typed_target(picker.input.text()) {
            Err(TypedTargetError::Refused(reason)) => Some(reason),
            _ => None,
        }
    }

    /// The host the Sessions picker's host actions apply to: the highlighted host, or the one whose
    /// tab is showing while no session on it is highlighted.
    pub fn session_picker_host(&self) -> Option<&RemoteTarget> {
        let picker = self.session_picker.as_ref()?;
        let rows = self.session_picker_rows(picker);
        if let Some(host) = picker.host.as_ref() {
            return rows
                .iter()
                .any(|row| row.host() == Some(host))
                .then_some(host);
        }
        let listed = rows
            .iter()
            .any(|row| matches!(row, SessionPickerRow::Session(_)));
        picker.tab.remote_target().filter(|_| !listed)
    }
}

fn matches_host_query(host: &HostEntry, query: &str) -> bool {
    query.is_empty()
        || host.alias.to_ascii_lowercase().contains(query)
        || host.target.to_spec().to_ascii_lowercase().contains(query)
        || host
            .target
            .display_label()
            .to_ascii_lowercase()
            .contains(query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::discovery::{DiscoveredSession, DiscoveredSessionStatus};

    fn alias(name: &str) -> RemoteTarget {
        RemoteTarget::Alias(name.into())
    }

    fn picker_state() -> State {
        let mut state = State::new(
            crate::config::Config::default(),
            tui_lipan::Theme::default(),
        );
        state
            .remote
            .hosts
            .seed(&state.config.remote, &[alias("workbox")], &[], &[]);
        state.remote.ssh_config_hosts = vec![alias("workbox"), alias("worklab"), alias("dev")];
        let session = |name: &str, target: Option<RemoteTarget>| DiscoveredSession {
            name: name.into(),
            origin: Default::default(),
            ephemeral: false,
            host: target.as_ref().map(RemoteTarget::display_label),
            remote_target: target,
            status: DiscoveredSessionStatus::Restorable,
        };
        state.session_picker = Some(SessionPickerState::new(vec![
            session("dev", None),
            session("api", Some(alias("workbox"))),
        ]));
        state
    }

    fn rows(state: &mut State, tab: SessionPickerTab, query: &str) -> Vec<SessionPickerRow> {
        let picker = state.session_picker.as_mut().unwrap();
        picker.tab = tab;
        picker.input.set_text(query);
        state.session_picker_rows(state.session_picker.as_ref().unwrap())
    }

    #[test]
    fn hosts_join_the_list_only_on_their_tab_or_in_a_search() {
        use SessionPickerRow::{Host, Session, SshConfig, Typed};
        let mut state = picker_state();
        let local = SessionPickerTab::Host(None);
        assert_eq!(rows(&mut state, local.clone(), ""), [Session(0)]);
        assert_eq!(
            rows(&mut state, SessionPickerTab::Hosts, ""),
            [Host(alias("workbox"))]
        );
        assert_eq!(
            rows(&mut state, local.clone(), "work"),
            [
                Host(alias("workbox")),
                SshConfig(alias("worklab")),
                Typed(alias("work"))
            ]
        );
        // The local session wins the name it shares with an ssh alias, and a host that is already
        // listed is not offered again as an address to type.
        assert_eq!(
            rows(&mut state, local.clone(), "dev"),
            [Session(0), SshConfig(alias("dev"))]
        );
        assert_eq!(
            rows(&mut state, local, "ssh workbox"),
            [Host(alias("workbox"))]
        );
        // A name typed in full is meant, however many longer ones contain it.
        state.remote.ssh_config_hosts.push(alias("box"));
        assert_eq!(
            rows(&mut state, SessionPickerTab::Hosts, "box"),
            [SshConfig(alias("box")), Host(alias("workbox"))]
        );
        // Its own tab does not offer to open the host again.
        assert_eq!(
            rows(
                &mut state,
                SessionPickerTab::Host(Some(alias("workbox"))),
                "workbox"
            ),
            [Session(1)]
        );
    }

    #[test]
    fn host_actions_follow_the_highlight_and_then_the_tab() {
        let mut state = picker_state();
        rows(&mut state, SessionPickerTab::Hosts, "");
        assert_eq!(state.session_picker_host(), None);
        state.session_picker.as_mut().unwrap().host = Some(alias("workbox"));
        assert_eq!(state.session_picker_host(), Some(&alias("workbox")));
        rows(&mut state, SessionPickerTab::Hosts, "elsewhere");
        assert_eq!(state.session_picker_host(), None, "filtered out of sight");

        state.session_picker.as_mut().unwrap().host = None;
        let tab = SessionPickerTab::Host(Some(alias("workbox")));
        rows(&mut state, tab.clone(), "");
        assert_eq!(state.session_picker_host(), None, "its session is listed");
        state.session_picker.as_mut().unwrap().entries.clear();
        assert_eq!(state.session_picker_host(), Some(&alias("workbox")));
    }
}
