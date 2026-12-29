pub(crate) mod alert_claim;
pub(crate) mod bootstrap;
pub mod client;
pub mod discovery;
pub mod headless;
pub mod naming;
pub mod origin;
pub(crate) mod presence;
pub mod protocol;
pub(crate) mod queue;
pub mod remote;
pub mod server;
pub mod worktrees;

/// The local workplace's per-host memory key.
const LOCAL_SCOPE_KEY: &str = "local";
// A control character cannot occur in a valid remote target spec.
const LAST_SCOPE_KEY: &str = "\0last-scope";

fn persist_io<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    {
        crate::test_support::with_persisted_state(f)
    }
    #[cfg(not(test))]
    {
        f()
    }
}

/// Per-host memories serve explicit `--remote`; the last scope selects a bare launch.
fn last_session_scope_key(scope: Option<&remote::RemoteTarget>) -> String {
    match scope {
        None => LOCAL_SCOPE_KEY.to_string(),
        Some(target) => target.to_spec(),
    }
}

fn last_sessions_path() -> Option<std::path::PathBuf> {
    crate::platform::paths::state_dir_if_available(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .map(|dir| dir.join("last-sessions.json"))
}

fn read_last_sessions() -> std::collections::HashMap<String, String> {
    let Some(path) = last_sessions_path() else {
        return std::collections::HashMap::new();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_last_sessions(entries: &std::collections::HashMap<String, String>) {
    let Some(path) = last_sessions_path() else {
        return;
    };
    if crate::platform::paths::private_state_dir(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .is_err()
    {
        return;
    }
    if let Ok(text) = serde_json::to_string_pretty(entries) {
        let _ = crate::platform::persist::replace_file(&path, text.as_bytes());
    }
}

pub(crate) fn record_last_session(scope: Option<&remote::RemoteTarget>, name: &str) {
    persist_io(|| {
        if !discovery::valid_session_name(name) {
            return;
        }
        let mut entries = read_last_sessions();
        entries.insert(last_session_scope_key(scope), name.to_string());
        // Empty means local; a remote host literally named `local` remains a remote host.
        entries.insert(
            LAST_SCOPE_KEY.into(),
            scope.map(remote::RemoteTarget::to_spec).unwrap_or_default(),
        );
        write_last_sessions(&entries);
    });
}

pub(crate) fn read_last_session(scope: Option<&remote::RemoteTarget>) -> Option<String> {
    persist_io(|| {
        let entries = read_last_sessions();
        let name = entries.get(&last_session_scope_key(scope))?;
        discovery::valid_session_name(name).then(|| name.clone())
    })
}

pub(crate) fn read_global_last_session() -> Option<(Option<remote::RemoteTarget>, String)> {
    persist_io(|| {
        let entries = read_last_sessions();
        let remote = match entries
            .get(LAST_SCOPE_KEY)
            .filter(|scope| !scope.is_empty())
        {
            Some(scope) => Some(remote::parse_remote_target(scope).ok()?),
            None => None,
        };
        let name = entries
            .get(&last_session_scope_key(remote.as_ref()))
            .filter(|name| discovery::valid_session_name(name))?
            .clone();
        Some((remote, name))
    })
}

/// Drop one host's last-session memory, for the same reason forgetting a host drops its session
/// cache: the user asked for that machine to stop being one of their workplaces.
pub(crate) fn forget_last_session(scope: Option<&remote::RemoteTarget>) {
    persist_io(|| {
        let mut entries = read_last_sessions();
        let global_scope = scope.map(remote::RemoteTarget::to_spec).unwrap_or_default();
        let scope = last_session_scope_key(scope);
        if entries.remove(&scope).is_some() {
            if entries.get(LAST_SCOPE_KEY) == Some(&global_scope) {
                entries.remove(LAST_SCOPE_KEY);
            }
            write_last_sessions(&entries);
        }
    });
}

/// The most recently used remote targets, most-recent first. Only canonical target specs are
/// stored — never a password or key, which SSH handles out of band.
const MAX_RECENT_REMOTES: usize = 10;

fn recent_remotes_path() -> Option<std::path::PathBuf> {
    crate::platform::paths::state_dir_if_available(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .map(|dir| dir.join("recent-remotes"))
}

fn write_recent_remotes(entries: &[remote::RemoteTarget]) {
    let Some(path) = recent_remotes_path() else {
        return;
    };
    if crate::platform::paths::private_state_dir(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .is_err()
    {
        return;
    }
    let text = entries
        .iter()
        .map(remote::RemoteTarget::to_spec)
        .collect::<Vec<_>>()
        .join("\n");
    let _ = crate::platform::persist::replace_file(&path, text.as_bytes());
}

fn update_recent_targets(entries: &mut Vec<remote::RemoteTarget>, target: &remote::RemoteTarget) {
    entries.retain(|entry| entry != target);
    entries.insert(0, target.clone());
    entries.truncate(MAX_RECENT_REMOTES);
}

/// Record a successfully-used remote target, moving it to the front and capping the list.
pub(crate) fn record_recent_remote(target: &remote::RemoteTarget) {
    persist_io(|| {
        let mut entries = read_recent_remotes();
        update_recent_targets(&mut entries, target);
        write_recent_remotes(&entries);
    });
}

/// Forget one exact remote identity without affecting a target with the same display label.
pub(crate) fn forget_recent_remote(target: &remote::RemoteTarget) {
    persist_io(|| {
        let mut entries = read_recent_remotes();
        entries.retain(|entry| entry != target);
        write_recent_remotes(&entries);
    });
}

/// Recently used ad-hoc remote targets, most-recent first.
pub(crate) fn read_recent_remotes() -> Vec<remote::RemoteTarget> {
    persist_io(|| {
        let Some(path) = recent_remotes_path() else {
            return Vec::new();
        };
        std::fs::read_to_string(path)
            .map(|text| {
                let mut entries = Vec::new();
                for target in text
                    .lines()
                    .filter_map(|line| remote::parse_remote_target(line.trim()).ok())
                {
                    if !entries.contains(&target) {
                        entries.push(target);
                    }
                    if entries.len() == MAX_RECENT_REMOTES {
                        break;
                    }
                }
                entries
            })
            .unwrap_or_default()
    })
}

/// Hosts the user added by hand or reached for the first time in Sessions, in the order they were added.
///
/// Deliberately separate from the recents list. A recent is a by-product of having reached a
/// machine; a saved host is a statement that this machine is one of the user's workplaces, and it
/// survives everything that makes a first connection fail — a sleeping laptop, a VPN that is down,
/// a login typed wrong. Only the canonical target spec is stored: never a password, which SSH
/// handles out of band and rozi never sees.
const SAVED_HOSTS_FILE: &str = "saved-hosts";

fn hosts_path(file: &str) -> Option<std::path::PathBuf> {
    crate::platform::paths::state_dir_if_available(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .map(|dir| dir.join(file))
}

/// Write the roster, saying why if it could not be written.
///
/// Unlike the recents list beside it, this one reports its failures. A recent is a by-product
/// nobody asked for, so losing it costs an inconvenience; a saved host is something the user typed
/// on purpose, and silently discarding it is how a host they just added comes back missing after a
/// restart with nothing to explain it. The usual cause is a state directory that is not private to
/// its owner — `ensure_private_dir` refuses to write secrets-adjacent state into a directory other
/// users can read, and says so.
fn write_hosts(file: &str, entries: &[remote::RemoteTarget]) -> Result<(), String> {
    let Some(path) = hosts_path(file) else {
        return Err("no state directory to save hosts in (set HOME or XDG_STATE_HOME)".to_string());
    };
    crate::platform::paths::private_state_dir(&crate::platform::paths::PlatformEnv::from_process())
        .map_err(|error| {
            format!(
                "{} is not usable for private state: {error}",
                crate::platform::paths::state_dir(
                    &crate::platform::paths::PlatformEnv::from_process()
                )
                .display()
            )
        })?;
    let text = entries
        .iter()
        .map(remote::RemoteTarget::to_spec)
        .collect::<Vec<_>>()
        .join("\n");
    crate::platform::persist::replace_file(&path, text.as_bytes())
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Hosts the user added by hand, oldest first.
fn read_hosts(file: &str) -> Vec<remote::RemoteTarget> {
    persist_io(|| {
        let Some(path) = hosts_path(file) else {
            return Vec::new();
        };
        std::fs::read_to_string(path)
            .map(|text| {
                let mut entries: Vec<remote::RemoteTarget> = Vec::new();
                for target in text
                    .lines()
                    .filter_map(|line| remote::parse_remote_target(line.trim()).ok())
                {
                    if !entries.contains(&target) {
                        entries.push(target);
                    }
                }
                entries
            })
            .unwrap_or_default()
    })
}

pub(crate) fn read_saved_hosts() -> Vec<remote::RemoteTarget> {
    read_hosts(SAVED_HOSTS_FILE)
}

const RECONNECT_HOSTS_FILE: &str = "reconnect-hosts";

/// Durable intent, recorded only by deliberate host actions that reach the host.
pub(crate) fn read_reconnect_hosts() -> Vec<remote::RemoteTarget> {
    read_hosts(RECONNECT_HOSTS_FILE)
}

pub(crate) fn add_reconnect_host(target: &remote::RemoteTarget) -> Result<(), String> {
    persist_io(|| {
        let mut entries = read_reconnect_hosts();
        if entries.contains(target) {
            return Ok(());
        }
        entries.push(target.clone());
        write_hosts(RECONNECT_HOSTS_FILE, &entries)
    })
}

pub(crate) fn forget_reconnect_host(target: &remote::RemoteTarget) -> Result<(), String> {
    persist_io(|| {
        let mut entries = read_reconnect_hosts();
        if !entries.contains(target) {
            return Ok(());
        }
        entries.retain(|entry| entry != target);
        write_hosts(RECONNECT_HOSTS_FILE, &entries)
    })
}

pub(crate) fn replace_reconnect_host(
    old: &remote::RemoteTarget,
    new: &remote::RemoteTarget,
) -> Result<(), String> {
    persist_io(|| {
        let entries = read_reconnect_hosts();
        if !entries.contains(old) {
            return Ok(());
        }
        let mut replaced = Vec::new();
        for entry in entries {
            let entry = if &entry == old { new.clone() } else { entry };
            if !replaced.contains(&entry) {
                replaced.push(entry);
            }
        }
        write_hosts(RECONNECT_HOSTS_FILE, &replaced)
    })
}

/// Hosts the user never wants to set up key login on.
const KEY_LOGIN_DECLINED_FILE: &str = "key-login-declined";
/// Held while that file is rewritten: offers are answered on threads of their own.
static KEY_LOGIN_DECLINED: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn key_login_declined(target: &remote::RemoteTarget) -> bool {
    read_hosts(KEY_LOGIN_DECLINED_FILE).contains(target)
}

pub(crate) fn decline_key_login(target: &remote::RemoteTarget) -> Result<(), String> {
    let _held = KEY_LOGIN_DECLINED
        .lock()
        .unwrap_or_else(|held| held.into_inner());
    persist_io(|| {
        let mut entries = read_hosts(KEY_LOGIN_DECLINED_FILE);
        if entries.contains(target) {
            return Ok(());
        }
        entries.push(target.clone());
        write_hosts(KEY_LOGIN_DECLINED_FILE, &entries)
    })
}

/// Ask again about a host that is forgotten, should it come back.
pub(crate) fn forget_key_login_choice(target: &remote::RemoteTarget) {
    let _held = KEY_LOGIN_DECLINED
        .lock()
        .unwrap_or_else(|held| held.into_inner());
    persist_io(|| {
        let mut entries = read_hosts(KEY_LOGIN_DECLINED_FILE);
        if entries.contains(target) {
            entries.retain(|entry| entry != target);
            let _ = write_hosts(KEY_LOGIN_DECLINED_FILE, &entries);
        }
    });
}

/// Add a host the user typed. Appends rather than promoting: this list is a roster, not a history,
/// so a host does not jump around under the cursor for having been touched.
pub(crate) fn save_host(target: &remote::RemoteTarget) -> Result<(), String> {
    persist_io(|| {
        let mut entries = read_saved_hosts();
        if entries.contains(target) {
            return Ok(());
        }
        entries.push(target.clone());
        write_hosts(SAVED_HOSTS_FILE, &entries)
    })
}

/// Drop one saved host, keeping the position of every other.
pub(crate) fn forget_saved_host(target: &remote::RemoteTarget) {
    persist_io(|| {
        let mut entries = read_saved_hosts();
        let before = entries.len();
        entries.retain(|entry| entry != target);
        if entries.len() != before {
            let _ = write_hosts(SAVED_HOSTS_FILE, &entries);
        }
    });
}

/// Rewrite one saved host in place, so an edited host keeps its position in the roster instead of
/// falling to the bottom as a fresh entry.
///
/// A host that is not in the roster is *added* to it. Editing a merely-recent host is the user
/// turning something rozi happened to remember into something they have deliberately configured,
/// and the entry should outlive the MRU it came from.
pub(crate) fn replace_saved_host(
    old: &remote::RemoteTarget,
    new: &remote::RemoteTarget,
) -> Result<(), String> {
    persist_io(|| {
        let mut entries = read_saved_hosts();
        let Some(index) = entries.iter().position(|entry| entry == old) else {
            return save_host(new);
        };
        entries.retain(|entry| entry == old || entry != new);
        entries[index] = new.clone();
        write_hosts(SAVED_HOSTS_FILE, &entries)
    })
}

/// A last-seen session on a remote host, cached so a host's known workplaces stay visible when it is
/// offline. Provenance is retained so an offline host's worktree associations remain visible.
/// Credentials and key material remain with SSH, out of band.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CachedHostSession {
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "crate::session::origin::SessionOrigin::is_empty"
    )]
    pub origin: crate::session::origin::SessionOrigin,
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default)]
    pub panes: usize,
}

/// Per-host cache of last-seen sessions, keyed by [`remote::RemoteTarget::to_spec`]. Persisted
/// under the state dir.
pub type HostSessionCache = std::collections::HashMap<String, Vec<CachedHostSession>>;

fn host_sessions_path() -> Option<std::path::PathBuf> {
    crate::platform::paths::state_dir_if_available(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .map(|dir| dir.join("host-sessions.json"))
}

/// Read the persisted per-host session cache. Empty on any error (missing file, parse failure): the
/// cache is a convenience, never a source of truth.
pub(crate) fn read_host_session_cache() -> HostSessionCache {
    persist_io(|| {
        let Some(path) = host_sessions_path() else {
            return HostSessionCache::new();
        };
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    })
}

/// Read one target's cache by its canonical spec.
pub(crate) fn host_sessions_for<'a>(
    cache: &'a HostSessionCache,
    target: &remote::RemoteTarget,
) -> Option<&'a [CachedHostSession]> {
    cache.get(&target.to_spec()).map(Vec::as_slice)
}

pub(crate) fn host_cache_contains_target(
    cache: &HostSessionCache,
    target: &remote::RemoteTarget,
) -> bool {
    host_sessions_for(cache, target).is_some()
}

/// Install this target's entry under its canonical spec. A different target that shares a display
/// label keeps its own key.
pub(crate) fn set_cached_host_sessions(
    cache: &mut HostSessionCache,
    target: &remote::RemoteTarget,
    sessions: Vec<CachedHostSession>,
) {
    let canonical = target.to_spec();
    cache.insert(canonical, sessions);
}

pub(crate) fn remove_cached_host_sessions(
    cache: &mut HostSessionCache,
    target: &remote::RemoteTarget,
) {
    cache.remove(&target.to_spec());
}

fn write_host_session_cache(cache: &HostSessionCache) {
    let Some(path) = host_sessions_path() else {
        return;
    };
    if crate::platform::paths::private_state_dir(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .is_err()
    {
        return;
    }
    if let Ok(text) = serde_json::to_string_pretty(cache) {
        let _ = crate::platform::persist::replace_file(&path, text.as_bytes());
    }
}

/// Replace the cached session list for one host after a successful probe. An empty list is retained
/// (the host answered with no sessions) so a stale non-empty entry does not linger. Writing the
/// whole map keeps the file self-consistent.
pub(crate) fn record_host_sessions(
    target: &remote::RemoteTarget,
    sessions: Vec<CachedHostSession>,
) {
    persist_io(|| {
        let mut cache = read_host_session_cache();
        set_cached_host_sessions(&mut cache, target, sessions);
        write_host_session_cache(&cache);
    });
}

/// Remove the cached sessions for one exact target.
pub(crate) fn forget_host_sessions(target: &remote::RemoteTarget) {
    persist_io(|| {
        let mut cache = read_host_session_cache();
        remove_cached_host_sessions(&mut cache, target);
        write_host_session_cache(&cache);
    });
}

#[cfg(test)]
pub(crate) fn reset_host_session_cache() {
    persist_io(|| write_host_session_cache(&HostSessionCache::new()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_last_distinguishes_the_local_workplace_from_a_host_named_local() {
        crate::test_support::isolate_user_dirs();
        let _persist = crate::test_support::lock_persisted_state();
        let _restore = crate::test_support::preserve_persisted_state();
        let target = remote::RemoteTarget::Alias("local".into());
        record_last_session(Some(&target), "remote-work");
        assert_eq!(
            read_global_last_session(),
            Some((Some(target), "remote-work".into()))
        );
        record_last_session(None, "local-work");
        assert_eq!(
            read_global_last_session(),
            Some((None, "local-work".into()))
        );
    }

    #[test]
    fn reconnect_roster_is_explicit_deduplicated_and_replaced_without_promoting_hosts() {
        crate::test_support::isolate_user_dirs();
        let _persist = crate::test_support::lock_persisted_state();
        let _restore = crate::test_support::preserve_persisted_state();
        write_hosts(RECONNECT_HOSTS_FILE, &[]).unwrap();
        let first = remote::RemoteTarget::Alias("roster-first".into());
        let second = remote::RemoteTarget::Alias("roster-second".into());
        let missing = remote::RemoteTarget::Alias("roster-missing".into());
        assert!(read_reconnect_hosts().is_empty());
        save_host(&first).unwrap();
        record_recent_remote(&first);
        assert!(read_reconnect_hosts().is_empty());
        add_reconnect_host(&first).unwrap();
        add_reconnect_host(&second).unwrap();
        add_reconnect_host(&first).unwrap();
        assert_eq!(read_reconnect_hosts(), vec![first.clone(), second.clone()]);
        replace_reconnect_host(&missing, &second).unwrap();
        assert_eq!(read_reconnect_hosts(), vec![first.clone(), second.clone()]);
        replace_reconnect_host(&first, &second).unwrap();
        assert_eq!(read_reconnect_hosts(), vec![second.clone()]);
        forget_reconnect_host(&second).unwrap();
        assert!(read_reconnect_hosts().is_empty());
    }

    /// Explicit host launches retain their own last session beside the global last workplace.
    #[test]
    fn last_session_is_remembered_per_workplace() {
        let _persist = crate::test_support::lock_persisted_state();
        crate::test_support::isolate_user_dirs();
        let workbox = remote::RemoteTarget::Alias("workbox".into());
        let other = remote::RemoteTarget::Url {
            user: Some("dev".into()),
            host: "workbox".into(),
            port: Some(22),
        };

        record_last_session(None, "local-dev");
        record_last_session(Some(&workbox), "backend");

        assert_eq!(read_last_session(None).as_deref(), Some("local-dev"));
        assert_eq!(
            read_last_session(Some(&workbox)).as_deref(),
            Some("backend")
        );
        // Same display label, different SSH endpoint: a different workplace, as everywhere else.
        assert_eq!(read_last_session(Some(&other)), None);

        // Writing one scope leaves the others alone.
        record_last_session(Some(&workbox), "api");
        assert_eq!(read_last_session(Some(&workbox)).as_deref(), Some("api"));
        assert_eq!(read_last_session(None).as_deref(), Some("local-dev"));

        forget_last_session(Some(&workbox));
        assert_eq!(read_last_session(Some(&workbox)), None);
        assert_eq!(read_last_session(None).as_deref(), Some("local-dev"));
    }

    /// An unusable name never reaches the file, so a later launch cannot be handed one to attach.
    #[test]
    fn an_invalid_session_name_is_not_remembered() {
        let _persist = crate::test_support::lock_persisted_state();
        crate::test_support::isolate_user_dirs();
        let target = remote::RemoteTarget::Alias("scratchbox".into());
        record_last_session(Some(&target), "not a session name");
        assert_eq!(read_last_session(Some(&target)), None);
    }

    /// The host session cache is a plain string-keyed map of session summaries; it must survive a
    /// serialize/parse round-trip so an offline host's workplaces reload intact, and it must hold no
    /// no credential fields.
    #[test]
    fn host_session_cache_round_trips() {
        let sessions = vec![
            CachedHostSession {
                name: "dev".into(),
                origin: crate::session::origin::SessionOrigin {
                    worktree: Some(crate::session::origin::WorktreeOrigin {
                        path: "C:\\code\\feature".into(),
                    }),
                    ..Default::default()
                },
                ephemeral: false,
                panes: 3,
            },
            CachedHostSession {
                name: "api".into(),
                origin: Default::default(),
                ephemeral: false,
                panes: 1,
            },
        ];
        let mut cache = HostSessionCache::new();
        cache.insert("workbox".into(), sessions.clone());
        let json = serde_json::to_string(&cache).unwrap();
        let back: HostSessionCache = serde_json::from_str(&json).unwrap();
        assert_eq!(back.get("workbox"), Some(&sessions));
        // Missing optional fields default rather than failing to parse.
        let sparse: HostSessionCache =
            serde_json::from_str(r#"{"box":[{"name":"only"}]}"#).unwrap();
        assert_eq!(sparse["box"][0].name, "only");
        assert_eq!(sparse["box"][0].panes, 0);
        assert!(sparse["box"][0].origin.is_empty());
    }

    #[test]
    fn host_cache_keeps_alias_and_endpoint_entries_distinct() {
        let alias = remote::RemoteTarget::Alias("box".into());
        let url = remote::RemoteTarget::Url {
            user: None,
            host: "box".into(),
            port: None,
        };
        let alias_sessions = vec![CachedHostSession {
            name: "alias".into(),
            origin: Default::default(),
            ephemeral: false,
            panes: 1,
        }];
        let endpoint_sessions = vec![CachedHostSession {
            name: "endpoint".into(),
            origin: Default::default(),
            ephemeral: false,
            panes: 2,
        }];
        let mut cache = HostSessionCache::new();
        cache.insert("box".into(), alias_sessions.clone());
        cache.insert("ssh://box".into(), endpoint_sessions.clone());

        assert_eq!(
            host_sessions_for(&cache, &alias),
            Some(alias_sessions.as_slice())
        );
        assert_eq!(
            host_sessions_for(&cache, &url),
            Some(endpoint_sessions.as_slice())
        );

        set_cached_host_sessions(&mut cache, &url, alias_sessions.clone());
        assert_eq!(cache.get("ssh://box"), Some(&alias_sessions));
        assert_eq!(cache.get("box"), Some(&alias_sessions));

        remove_cached_host_sessions(&mut cache, &url);
        assert!(!cache.contains_key("ssh://box"));
        assert_eq!(cache.get("box"), Some(&alias_sessions));
    }

    #[test]
    fn typed_recents_deduplicate_move_to_front_and_cap() {
        let mut entries = (0..MAX_RECENT_REMOTES)
            .map(|index| remote::RemoteTarget::Alias(format!("host-{index}")))
            .collect::<Vec<_>>();
        let reused = entries[5].clone();
        update_recent_targets(&mut entries, &reused);
        assert_eq!(entries.first(), Some(&reused));
        assert_eq!(entries.len(), MAX_RECENT_REMOTES);
        assert_eq!(entries.iter().filter(|entry| *entry == &reused).count(), 1);

        update_recent_targets(
            &mut entries,
            &remote::RemoteTarget::Url {
                user: Some("adam".into()),
                host: "new.example".into(),
                port: Some(2222),
            },
        );
        assert_eq!(entries.len(), MAX_RECENT_REMOTES);
        assert_eq!(
            entries.first().unwrap().to_spec(),
            "ssh://adam@new.example:2222"
        );
    }

    #[test]
    fn shared_targets_never_persist_to_last_session_and_attach_endpoint_keeps_bare_separate() {
        crate::test_support::isolate_user_dirs();
        let _persist = crate::test_support::lock_persisted_state();
        let _restore = crate::test_support::preserve_persisted_state();

        record_last_session(None, "own-dev");
        record_last_session(None, "alice/dev");
        assert_eq!(read_last_session(None).as_deref(), Some("own-dev"));

        let bare = super::server::attach_endpoint("own-dev").expect("bare endpoint");
        assert_eq!(bare, super::server::session_endpoint("own-dev").unwrap());
        assert!(super::server::attach_endpoint("alice/bad name").is_err());
        assert!(super::server::attach_endpoint("alice/dev").is_err());

        #[cfg(unix)]
        {
            let me = crate::platform::user::current_user_id();
            let own = format!("{}/dev", me.as_raw());
            let err = super::server::attach_endpoint(&own).unwrap_err();
            assert!(err.to_string().contains("attach to `dev`"), "{err}");
        }
    }
}
