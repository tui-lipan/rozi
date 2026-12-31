//! Host metadata protocol. It never attaches to a session or requests terminal output.
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::RemoteTarget;
use crate::git::pull_requests::WorktreeStatuses;
use crate::platform::ipc::IpcConnection;
use crate::session::discovery::DiscoveredSession;

const VERSION: u32 = 1;
const MAX_MESSAGE: usize = 1024 * 1024;
const INTERVAL: Duration = Duration::from_secs(2);
const DEADLINE: Duration = Duration::from_secs(10);
/// How long the host serves a watch channel whose client has stopped polling.
pub(crate) const IDLE_LIMIT: Duration = Duration::from_secs(60);
/// What both ends must have for a host to be supervised at all. A peer missing one of these is
/// refused with a reason rather than half-supervised: a monitor that cannot list sessions or prove
/// the channel is alive has nothing left to do.
const REQUIRED_CAPABILITIES: &[&str] = &["session-list", "health-check"];
/// Everything this build advertises: the required set, plus the optional work it will do when the
/// peer asks for it. An optional name the peer has never heard of simply goes unexercised, which
/// is the point of negotiating a set rather than pinning both ends to one version.
const CAPABILITIES: &[&str] = &[
    "session-list",
    "health-check",
    crate::session::protocol::Capability::AgentSummaries.as_str(),
    crate::session::protocol::Capability::AgentSeen.as_str(),
    crate::session::protocol::Capability::ProjectSummaries.as_str(),
    PULL_REQUESTS,
    HOLD,
    THEME,
    QUIET,
];
/// The host answers `p` with the pull requests of the repositories the client names. See
/// [`crate::git::pull_requests::Lookup`].
const PULL_REQUESTS: &str = "pull-requests";
/// The host answers `w` with a snapshot, like `?`, but holds the answer until an agent comes, goes
/// or changes state, or until the time in [`HoldQuery`] is up. A phone's timers stop while it
/// sleeps, so it cannot poll, but an answer that arrives wakes it.
const HOLD: &str = "held-snapshot";
/// The host adds its configured theme to the first snapshot, and to the next one after it changed.
/// For a client that is no rozi and has no theme of its own.
const THEME: &str = "theme";
/// Snapshots name the agents to keep quiet about for now, because the person is at a rozi here and
/// may see to them. See [`crate::session::presence`]. An answer can be held for them too, by
/// [`HoldQuery::quiet`].
const QUIET: &str = "quiet-agents";
/// The longest an answer is held. It bounds how long a channel whose client died is served.
const HOLD_LIMIT: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Serialize, Deserialize)]
struct Hello {
    protocol_min: u32,
    protocol_max: u32,
    #[serde(default)]
    capabilities: Vec<String>,
}

impl Hello {
    fn current() -> Self {
        Self {
            protocol_min: VERSION,
            protocol_max: VERSION,
            capabilities: CAPABILITIES.iter().copied().map(str::to_owned).collect(),
        }
    }

    fn validate(&self) -> io::Result<()> {
        crate::session::protocol::negotiate_protocol(
            VERSION,
            VERSION,
            self.protocol_max,
            self.protocol_min,
        )
        .map_err(|err| io::Error::new(io::ErrorKind::Unsupported, err.message()))?;
        for capability in REQUIRED_CAPABILITIES {
            if !self.capabilities.iter().any(|item| item == capability) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("Host monitoring requires {capability}; update remote Rozi"),
                ));
            }
        }
        Ok(())
    }

    fn supports(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|item| item == capability)
    }
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    sessions: serde_json::Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    agents: Vec<crate::session::protocol::AgentSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    projects: Vec<crate::session::protocol::ProjectSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    theme: Option<crate::config::ThemeReport>,
    /// The agents to keep quiet about, for a client that asked for [`QUIET`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    quiet: Vec<crate::session::protocol::AgentRef>,
    /// What [`Self::quiet`] follows from. It stays on this host.
    #[serde(skip)]
    person_idle: Option<Duration>,
    #[serde(skip)]
    looked_at: Vec<crate::session::protocol::AgentRef>,
    /// The sessions that did not answer in time, whose agents are therefore missing above. Their
    /// rows tell the client.
    #[serde(skip)]
    busy: Vec<String>,
}

/// Which repositories' pull requests the client wants, by any checkout's path on the host.
#[derive(Serialize, Deserialize)]
struct PullRequestQuery {
    repositories: Vec<String>,
}

/// How long the client lets the host hold its answer.
#[derive(Serialize, Deserialize)]
struct HoldQuery {
    seconds: u32,
    /// Also hold back what agents do for as long as the snapshot would name them quiet, so that a
    /// phone sleeps through it.
    #[serde(default)]
    quiet: bool,
}

/// What the host has found so far for the repositories last asked about, keyed as they were named.
/// A repository not looked up yet is absent.
#[derive(Serialize, Deserialize)]
struct PullRequestReply {
    repositories: BTreeMap<String, WorktreeStatuses>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostSnapshot {
    pub rows: Vec<DiscoveredSession>,
    pub agents: Vec<crate::session::protocol::AgentSummary>,
    pub projects: Vec<crate::session::protocol::ProjectSummary>,
    /// The pull requests of the repositories [`Monitor::want_pull_requests`] names, as far as the
    /// host has looked them up. Empty while nothing is wanted or the host cannot say.
    pub pull_requests: BTreeMap<String, WorktreeStatuses>,
}

fn write_message(writer: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() > MAX_MESSAGE {
        return Err(io::Error::other("host metadata exceeds size limit"));
    }
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn read_message<T: serde::de::DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    let mut length = [0; 4];
    reader.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_MESSAGE {
        return Err(io::Error::other("host metadata exceeds size limit"));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

enum Request {
    Snapshot,
    PullRequests(PullRequestQuery),
    Hold { hold: Duration, quiet: bool },
}

/// Reads one request, or `None` once the client has closed the channel. `expect` learns, as soon
/// as it is known, how long the client may stay silent from now on without being given up.
fn read_request(
    reader: &mut impl Read,
    idle_limit: Duration,
    expect: impl Fn(Duration),
) -> io::Result<Option<Request>> {
    let mut kind = [0];
    if reader.read(&mut kind)? == 0 {
        return Ok(None);
    }
    expect(idle_limit);
    match kind[0] {
        b'?' => Ok(Some(Request::Snapshot)),
        b'p' => Ok(Some(Request::PullRequests(read_message(reader)?))),
        b'w' => {
            let query: HoldQuery = read_message(reader)?;
            let hold = Duration::from_secs(query.seconds.into()).min(HOLD_LIMIT);
            expect(idle_limit + hold);
            Ok(Some(Request::Hold {
                hold,
                quiet: query.quiet,
            }))
        }
        _ => Err(io::Error::other("unknown host metadata request")),
    }
}

/// What a held answer waits to see change: which agents each session has and how each is doing.
/// What they work on, the sessions' clients and the checkouts change too often to wake a phone for.
type Standing = BTreeMap<
    String,
    Vec<(
        crate::session::protocol::AgentRef,
        crate::session::protocol::AgentState,
        Option<String>,
        u64,
        Option<u64>,
        bool,
    )>,
>;

impl Snapshot {
    /// What the host shows a client with these capabilities.
    ///
    /// Agents and projects are optional, so an older client that cannot deserialize them is served
    /// without them rather than refused. Finding them means one query per running session, which is
    /// work worth skipping for a peer that would only discard it.
    fn take(client: &Hello) -> io::Result<Self> {
        let wants =
            |capability: crate::session::protocol::Capability| client.supports(capability.as_str());
        let include_agents = wants(crate::session::protocol::Capability::AgentSummaries);
        let include_projects = wants(crate::session::protocol::Capability::ProjectSummaries);
        let metadata = if include_agents || include_projects {
            crate::session::discovery::discover_host_metadata()?
        } else {
            crate::session::discovery::HostMetadata {
                sessions: crate::session::discovery::discover_sessions_with_snapshots()?,
                ..Default::default()
            }
        };
        let json = crate::session::discovery::sessions_to_json(&metadata.sessions)
            .map_err(io::Error::other)?;
        let busy = metadata
            .sessions
            .iter()
            .filter(|row| {
                matches!(
                    row.status,
                    crate::session::discovery::DiscoveredSessionStatus::Busy
                )
            })
            .map(|row| row.name.clone())
            .collect();
        Ok(Self {
            busy,
            theme: None,
            quiet: Vec::new(),
            person_idle: metadata.person_idle,
            looked_at: metadata.looked_at,
            sessions: serde_json::from_str(&json).map_err(io::Error::other)?,
            agents: if include_agents {
                metadata.agents
            } else {
                Vec::new()
            },
            projects: if include_projects {
                metadata.projects
            } else {
                Vec::new()
            },
        })
    }

    /// How the agents stand. A busy session said nothing about its own, so they stand as `told`:
    /// a loaded host misses an answer now and then, which is no news to wake a phone for. So does a
    /// quiet agent with `hold_quiet`, until it is quiet no more.
    fn standing(&self, told: Option<&Standing>, hold_quiet: bool) -> Standing {
        let mut standing = Standing::new();
        for agent in &self.agents {
            let quiet = self.quiet.contains(&agent.reference);
            let before = told.filter(|_| quiet && hold_quiet).and_then(|told| {
                told.get(&agent.session)?
                    .iter()
                    .find(|told| told.0 == agent.reference)
            });
            let stands = before.cloned().unwrap_or_else(|| {
                (
                    agent.reference.clone(),
                    agent.state,
                    agent.reason.clone(),
                    agent.changed_at,
                    agent.seen,
                    quiet,
                )
            });
            standing
                .entry(agent.session.clone())
                .or_default()
                .push(stands);
        }
        for session in &self.busy {
            if let Some(agents) = told.and_then(|told| told.get(session)) {
                standing.insert(session.clone(), agents.clone());
            }
        }
        standing
    }
}

/// Serve one SSH stdio channel until the client closes it. Each request is also a health check.
///
/// The client polls every [`INTERVAL`], but one whose connection died without closing, as when
/// this host slept, never sends again, and a read waiting for it would block forever. So
/// `on_idle` runs, on another thread, once no request has arrived for `idle_limit`, not counting
/// the time a client allowed for a held answer, and it has to end the wait itself. Answering a
/// request does not pause that clock: the client stops waiting for an answer after [`DEADLINE`],
/// so a request still unanswered at `idle_limit` has no reader.
pub(crate) fn serve(
    reader: impl Read + Send + 'static,
    writer: &mut impl Write,
    idle_limit: Duration,
    on_idle: impl FnOnce() + Send + 'static,
) -> io::Result<()> {
    serve_with(
        reader,
        writer,
        idle_limit,
        on_idle,
        INTERVAL,
        Snapshot::take,
    )
}

/// [`serve`] with its own way to look at the host, and how long a held answer waits between looks.
fn serve_with(
    mut reader: impl Read + Send + 'static,
    writer: &mut impl Write,
    idle_limit: Duration,
    on_idle: impl FnOnce() + Send + 'static,
    interval: Duration,
    mut look: impl FnMut(&Hello) -> io::Result<Snapshot>,
) -> io::Result<()> {
    // How much longer the client may stay silent, once per request. Dropping the sender when
    // the channel closes stops the watchdog.
    let (expect, expected) = mpsc::channel::<Duration>();
    std::thread::spawn(move || {
        let mut patience = idle_limit;
        loop {
            match expected.recv_timeout(patience) {
                Ok(next) => patience = next,
                Err(mpsc::RecvTimeoutError::Timeout) => return on_idle(),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    let client: Hello = read_message(&mut reader)?;
    client.validate()?;
    write_message(writer, &Hello::current())?;
    // Read on another thread, so that a request or the end of the channel ends a held answer.
    let (arrive, requests) = mpsc::channel();
    std::thread::spawn(move || {
        loop {
            let request = read_request(&mut reader, idle_limit, |patience| {
                let _ = expect.send(patience);
            });
            let last = !matches!(request, Ok(Some(_)));
            if arrive.send(request).is_err() || last {
                return;
            }
        }
    });
    // Started by the first question about pull requests and stopped with the channel, so a client
    // that never asks costs nothing.
    let mut pull_requests: Option<crate::git::pull_requests::Lookup> = None;
    // How the agents stood in the last answer, so that a change between answers is not missed.
    let mut told: Option<Standing> = None;
    let mut told_theme = None;
    let mut early = None;
    let quiets = client.supports(QUIET);
    // When the person last did something, as the sessions last said.
    let mut acted: Option<std::time::Instant> = None;
    let mut look = |client: &Hello| {
        let mut snapshot = look(client)?;
        if quiets {
            let now = std::time::Instant::now();
            // A session too busy to answer may be the one they are in.
            if snapshot.person_idle.is_some() || snapshot.busy.is_empty() {
                acted = snapshot.person_idle.and_then(|idle| now.checked_sub(idle));
            }
            let idle = acted.map(|at| now.saturating_duration_since(at));
            let now_ms = crate::runtime_metrics::unix_time_millis();
            snapshot.quiet = snapshot
                .agents
                .iter()
                .filter(|agent| {
                    snapshot.looked_at.contains(&agent.reference)
                        || crate::session::presence::keeps_quiet(agent, idle, now_ms)
                })
                .map(|agent| agent.reference.clone())
                .collect();
        }
        io::Result::Ok(snapshot)
    };
    loop {
        let mut hold_quiet = false;
        let request = match early.take() {
            Some(request) => request,
            None => requests
                .recv()
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?,
        };
        let mut snapshot = match request? {
            None => return Ok(()),
            Some(Request::PullRequests(query)) => {
                let lookup = pull_requests
                    .get_or_insert_with(|| crate::git::pull_requests::Lookup::start(|_| {}));
                lookup.want(query.repositories);
                write_message(
                    writer,
                    &PullRequestReply {
                        repositories: lookup.results(),
                    },
                )?;
                continue;
            }
            Some(Request::Snapshot) => look(&client)?,
            Some(Request::Hold { hold, quiet }) => {
                hold_quiet = quiet;
                let until = std::time::Instant::now() + hold;
                loop {
                    let snapshot = look(&client)?;
                    let left = until.saturating_duration_since(std::time::Instant::now());
                    if told.as_ref() != Some(&snapshot.standing(told.as_ref(), hold_quiet))
                        || left.is_zero()
                    {
                        break snapshot;
                    }
                    // The client asks again to have its answer now, as when the phone is picked up.
                    match requests.recv_timeout(interval.min(left)) {
                        Ok(Ok(None)) => return Ok(()),
                        Ok(request) => {
                            early = Some(request);
                            break snapshot;
                        }
                        Err(_) => {}
                    }
                }
            }
        };
        told = Some(snapshot.standing(told.as_ref(), hold_quiet));
        if client.supports(THEME) {
            let theme = crate::config::ThemeReport::read();
            if theme.is_some() && theme != told_theme {
                told_theme.clone_from(&theme);
                snapshot.theme = theme;
            }
        }
        write_message(writer, &snapshot)?;
    }
}

/// Client-owned cancellation. Dropping it interrupts reads and retry waits, without touching the
/// shared SSH master or any session server.
pub(crate) struct Monitor {
    pub target: RemoteTarget,
    pub generation: u64,
    stop: mpsc::Sender<()>,
    connection: Arc<Mutex<Option<IpcConnection>>>,
    pull_requests: Arc<Mutex<Vec<String>>>,
}

impl Monitor {
    /// Ask the host, from the next poll on, for the pull requests of these repositories, named by
    /// any of their checkouts' paths there. An empty list stops the host looking anything up.
    pub(crate) fn want_pull_requests(&self, repositories: Vec<String>) {
        *self.pull_requests.lock().unwrap() = repositories;
    }
}

#[cfg(test)]
impl Monitor {
    pub(crate) fn dormant(target: RemoteTarget, generation: u64) -> Self {
        let (stop, _) = mpsc::channel();
        Self {
            target,
            generation,
            stop,
            connection: Arc::new(Mutex::new(None)),
            pull_requests: Arc::default(),
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(connection) = self.connection.lock().unwrap().as_ref() {
            let _ = connection.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn connect(
    target: &RemoteTarget,
    config: &crate::config::RemoteConfig,
) -> io::Result<(IpcConnection, std::thread::JoinHandle<String>)> {
    let (connection, stderr) = super::spawn_rozi_channel(target, config, &["sessions", "watch"])?;
    connection.set_read_timeout(Some(DEADLINE))?;
    Ok((connection, stderr))
}

fn snapshot(connection: &mut IpcConnection, target: &RemoteTarget) -> io::Result<HostSnapshot> {
    connection.write_all(b"?")?;
    connection.flush()?;
    let snapshot: Snapshot = read_message(connection)?;
    let bytes = serde_json::to_vec(&snapshot.sessions).map_err(io::Error::other)?;
    let mut rows =
        crate::session::discovery::parse_remote_list_json(&bytes, Some(target.display_label()))?;
    rows.retain(|row| !row.ephemeral);
    for row in &mut rows {
        row.remote_target = Some(target.clone());
    }
    // Ephemeral sessions are not listed, so neither is the work inside them.
    let mut projects = snapshot.projects;
    projects.retain(|project| rows.iter().any(|row| row.name == project.session));
    Ok(HostSnapshot {
        rows,
        agents: snapshot.agents,
        projects,
        pull_requests: BTreeMap::new(),
    })
}

fn pull_requests(
    connection: &mut (impl Read + Write),
    repositories: Vec<String>,
) -> io::Result<BTreeMap<String, WorktreeStatuses>> {
    connection.write_all(b"p")?;
    write_message(connection, &PullRequestQuery { repositories })?;
    let reply: PullRequestReply = read_message(connection)?;
    Ok(reply.repositories)
}

fn retry_delay(attempt: u32) -> Duration {
    Duration::from_millis((500_u64 << attempt.min(6)).min(30_000))
}

pub(crate) fn start(
    target: RemoteTarget,
    generation: u64,
    config: crate::config::RemoteConfig,
    report: impl Fn(Result<HostSnapshot, String>) + Send + 'static,
) -> Monitor {
    let (stop, stopped) = mpsc::channel();
    let shared = Arc::new(Mutex::new(None));
    let wanted = Arc::new(Mutex::new(Vec::new()));
    let monitor = Monitor {
        target: target.clone(),
        generation,
        stop,
        connection: shared.clone(),
        pull_requests: wanted.clone(),
    };
    std::thread::spawn(move || {
        let mut attempt = 0;
        loop {
            if stopped.try_recv() != Err(mpsc::TryRecvError::Empty) {
                break;
            }
            let mut delivered = false;
            let result = watch(
                &target,
                &config,
                &shared,
                &wanted,
                &stopped,
                &report,
                &mut delivered,
            );
            shared.lock().unwrap().take();
            let Err(error) = result else { break };
            if delivered {
                attempt = 0;
            }
            let unsupported = matches!(
                error.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
            );
            let message = if unsupported {
                format!("{error}; reconnect the host in Sessions to resolve this failure")
            } else {
                error.to_string()
            };
            // A channel that was answering gets one reconnect before its loss is reported. The
            // host ends a channel that has gone a minute without a request, as when this machine
            // slept, and reporting that would drop the host's live rows, agents, and attention
            // marks until the reconnect restores them.
            if !delivered {
                report(Err(message));
            }
            if unsupported {
                break;
            }
            let delay = retry_delay(attempt);
            #[cfg(test)]
            let delay = delay.min(Duration::from_millis(10));
            if stopped.recv_timeout(delay) != Err(mpsc::RecvTimeoutError::Timeout) {
                break;
            }
            attempt = attempt.saturating_add(1);
        }
    });
    monitor
}

fn watch(
    target: &RemoteTarget,
    config: &crate::config::RemoteConfig,
    shared: &Mutex<Option<IpcConnection>>,
    wanted: &Mutex<Vec<String>>,
    stopped: &mpsc::Receiver<()>,
    report: &impl Fn(Result<HostSnapshot, String>),
    delivered: &mut bool,
) -> io::Result<()> {
    let (mut connection, stderr) = connect(target, config)?;
    *shared.lock().unwrap() = Some(connection.try_clone()?);
    if stopped.try_recv() != Err(mpsc::TryRecvError::Empty) {
        return Ok(());
    }
    let peer = match handshake(&mut connection) {
        Ok(peer) => peer,
        Err(error) => {
            let status = connection.child_exit_code(super::connect::EXIT_REPORT_GRACE);
            super::binary::invalidate_after_failure(target, config, status);
            let _ = connection.shutdown(std::net::Shutdown::Both);
            let detail = stderr.join().unwrap_or_default();
            return Err(handshake_error(error, &detail));
        }
    };
    let answers_pull_requests = peer.supports(PULL_REQUESTS);
    // Whether the host was last asked about any repository, so it is told once when that stops.
    let mut asked = false;
    let mut previous = None;
    loop {
        let mut rows = snapshot(&mut connection, target)?;
        let repositories = wanted.lock().unwrap().clone();
        if answers_pull_requests && (asked || !repositories.is_empty()) {
            asked = !repositories.is_empty();
            rows.pull_requests = pull_requests(&mut connection, repositories)?;
        }
        *delivered = true;
        if previous.as_ref() != Some(&rows) {
            report(Ok(rows.clone()));
            previous = Some(rows);
        }
        #[cfg(test)]
        const INTERVAL: Duration = Duration::from_millis(10);
        if stopped.recv_timeout(INTERVAL) != Err(mpsc::RecvTimeoutError::Timeout) {
            return Ok(());
        }
    }
}

fn handshake(connection: &mut (impl Read + Write)) -> io::Result<Hello> {
    let mut client = Hello::current();
    client.capabilities.retain(|name| name != THEME);
    write_message(connection, &client)?;
    let hello: Hello = read_message(connection)?;
    hello.validate()?;
    Ok(hello)
}

fn handshake_error(error: io::Error, detail: &str) -> io::Error {
    let kind =
        if detail.contains("unknown sessions command") || detail.contains("unexpected argument") {
            io::ErrorKind::Unsupported
        } else if crate::session::discovery::ssh_failure_needs_user(detail) {
            io::ErrorKind::PermissionDenied
        } else {
            error.kind()
        };
    let detail = detail.trim();
    io::Error::new(
        kind,
        format!("Host metadata connection failed: {error}. {detail}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn monitor_retry_process_case() {
        let Ok(case) = std::env::var("ROZI_MONITOR_RETRY_CASE") else {
            return;
        };
        let target = RemoteTarget::Alias("monitor-retry-fixture".into());
        let config = crate::config::RemoteConfig::default();
        if case.ends_with("handshake") {
            super::super::binary::remember(
                &target,
                &config,
                "rozi".into(),
                super::super::bootstrap::RemoteFamily::Posix,
            )
            .unwrap();
        }
        let (send, receive) = mpsc::channel();
        let monitor = start(target, 1, config, move |result| {
            send.send(result).unwrap();
        });
        let first = receive
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap_err();
        if case.starts_with("auth") {
            assert!(first.contains("reconnect the host in Sessions"), "{first}");
            assert!(matches!(
                receive.recv_timeout(Duration::from_secs(2)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            ));
        } else {
            assert!(!first.contains("reconnect the host in Sessions"), "{first}");
            assert!(
                receive
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .is_err()
            );
        }
        drop(monitor);
    }

    #[cfg(unix)]
    #[test]
    fn monitor_stops_on_authentication_and_retries_timeouts() {
        use std::os::unix::fs::PermissionsExt;
        for case in [
            "auth-probe",
            "auth-handshake",
            "timeout-probe",
            "timeout-handshake",
        ] {
            let root = tempfile::tempdir().unwrap();
            let ssh = root.path().join("ssh");
            std::fs::write(&ssh, "#!/bin/sh\ncase \"$ROZI_MONITOR_RETRY_CASE\" in\nauth*) echo 'Permission denied (publickey,password).' >&2 ;;\n*) echo 'ssh: connect to host fixture port 22: Connection timed out' >&2 ;;\nesac\nexit 255\n").unwrap();
            std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::remote::monitor::tests::monitor_retry_process_case",
                    "--nocapture",
                ])
                .env("ROZI_MONITOR_RETRY_CASE", case)
                .env("PATH", format!("{}:/usr/bin:/bin", root.path().display()))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{case}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn reconnect_process_case() {
        let Ok(role) = std::env::var("ROZI_MONITOR_RECONNECT_ROLE") else {
            return;
        };
        if role == "host" {
            // The script routes stderr to the client so libtest's stdout stays off the wire.
            let (mut input, mut output) = (io::stdin().lock(), io::stderr().lock());
            read_message::<Hello>(&mut input)
                .unwrap()
                .validate()
                .unwrap();
            write_message(&mut output, &Hello::current()).unwrap();
            assert!(matches!(
                read_request(&mut input, IDLE_LIMIT, |_| {}).unwrap(),
                Some(Request::Snapshot)
            ));
            write_message(&mut output, &serde_json::json!({ "sessions": [] })).unwrap();
            return;
        }
        let target = RemoteTarget::Alias("monitor-reconnect-fixture".into());
        let config = crate::config::RemoteConfig::default();
        super::super::binary::remember(
            &target,
            &config,
            "rozi".into(),
            super::super::bootstrap::RemoteFamily::Posix,
        )
        .unwrap();
        let (send, receive) = mpsc::channel();
        let monitor = start(target, 1, config, move |result| {
            let _ = send.send(result.is_ok());
        });
        let reports: Vec<bool> = (0..3)
            .map(|_| receive.recv_timeout(Duration::from_secs(10)).unwrap())
            .collect();
        assert_eq!(
            reports,
            [true, true, false],
            "ok, quiet reconnect, then offline"
        );
        drop(monitor);
    }

    /// A host that ends a channel the client was polling, as after this machine slept, is
    /// reconnected without a failure in between. One that cannot be reached again is reported.
    #[cfg(unix)]
    #[test]
    fn a_dropped_channel_reconnects_once_before_reporting_the_host_offline() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let case = "session::remote::monitor::tests::reconnect_process_case";
        let ssh = root.path().join("ssh");
        // The first two channels answer the handshake and one poll, then close; the host is
        // unreachable after that.
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in *watch*) ;; *) exit 255 ;; esac\n\
             count=$(cat '{dir}/count' 2>/dev/null || echo 0)\n\
             echo $((count + 1)) > '{dir}/count'\n\
             if [ \"$count\" -ge 2 ]; then echo 'ssh: connect to host fixture port 22: Connection timed out' >&2; exit 255; fi\n\
             export ROZI_MONITOR_RECONNECT_ROLE=host\n\
             exec \"$ROZI_MONITOR_EXE\" --exact {case} --nocapture 2>&1 >/dev/null\n",
            dir = root.path().display(),
        );
        std::fs::write(&ssh, script).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = std::process::Command::new(&exe)
            .args(["--exact", case, "--nocapture"])
            .env("ROZI_MONITOR_RECONNECT_ROLE", "client")
            .env("ROZI_MONITOR_EXE", &exe)
            .env("PATH", format!("{}:/usr/bin:/bin", root.path().display()))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn capabilities_are_additive_and_required_features_are_checked() {
        let mut hello = Hello::current();
        hello.capabilities.push("future-feature".into());
        hello.validate().unwrap();
        hello.capabilities.retain(|value| value != "health-check");
        assert_eq!(
            hello.validate().unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }

    /// Agent summaries are the optional half of the set. Dropping one must cost the feature and
    /// nothing else — a client that predates them still gets a supervised host, just a quieter one.
    #[test]
    fn an_optional_capability_degrades_instead_of_refusing_the_connection() {
        let mut hello = Hello::current();
        hello
            .capabilities
            .retain(|value| value != crate::session::protocol::Capability::AgentSummaries.as_str());
        hello.validate().unwrap();
        assert!(!hello.supports(crate::session::protocol::Capability::AgentSummaries.as_str()));

        let mut request = Vec::new();
        write_message(&mut request, &hello).unwrap();
        request.push(b'?');
        let mut response = Vec::new();
        serve(io::Cursor::new(request), &mut response, IDLE_LIMIT, || {}).unwrap();
        let mut response = response.as_slice();
        read_message::<Hello>(&mut response)
            .unwrap()
            .validate()
            .unwrap();
        let snapshot: Snapshot = read_message(&mut response).unwrap();
        assert!(snapshot.sessions.is_array());
        assert!(snapshot.agents.is_empty());
    }

    /// The snapshot's agent list is a late addition to a message older builds already send, so it
    /// has to be absent from the wire when empty and readable when a peer omits it entirely.
    #[test]
    fn snapshot_agents_are_omitted_when_empty_and_optional_when_read() {
        let empty = serde_json::to_value(Snapshot {
            busy: Vec::new(),
            theme: None,
            projects: Vec::new(),
            sessions: serde_json::json!([]),
            agents: Vec::new(),
            quiet: Vec::new(),
            person_idle: Some(Duration::ZERO),
            looked_at: Vec::new(),
        })
        .unwrap();
        assert_eq!(empty, serde_json::json!({ "sessions": [] }));

        let decoded: Snapshot =
            serde_json::from_value(serde_json::json!({ "sessions": [] })).unwrap();
        assert!(decoded.agents.is_empty());
    }

    #[test]
    fn protocol_skew_and_oversized_metadata_are_rejected() {
        let mut hello = Hello::current();
        hello.protocol_min = VERSION + 1;
        hello.protocol_max = VERSION + 1;
        assert!(hello.validate().is_err());
        let oversized = (MAX_MESSAGE as u32 + 1).to_be_bytes();
        assert!(read_message::<Hello>(&mut oversized.as_slice()).is_err());
    }

    #[test]
    fn server_answers_health_requests_without_an_attachment() {
        let mut request = Vec::new();
        write_message(&mut request, &Hello::current()).unwrap();
        request.extend_from_slice(b"??");
        let mut response = Vec::new();
        serve(io::Cursor::new(request), &mut response, IDLE_LIMIT, || {}).unwrap();
        let mut response = response.as_slice();
        read_message::<Hello>(&mut response)
            .unwrap()
            .validate()
            .unwrap();
        for _ in 0..2 {
            let snapshot: Snapshot = read_message(&mut response).unwrap();
            assert!(snapshot.sessions.is_array());
        }
        assert!(response.is_empty());
    }

    /// A phone polls every few seconds, and shows the colors the desktop has just changed to.
    #[test]
    fn a_theme_is_sent_once_and_again_when_it_changes() {
        let _config = crate::test_support::lock_config_file();
        let path = crate::config::config_path();
        let before = std::fs::read(&path).ok();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let (host_in, client_out) = std::io::pipe().unwrap();
        let (client_in, mut host_out) = std::io::pipe().unwrap();
        // The scratch config is found by this test's thread, so the host runs on it.
        let client = std::thread::spawn({
            let path = path.clone();
            move || {
                let mut channel = Channel(client_in, client_out);
                write_message(&mut channel, &Hello::current()).unwrap();
                assert!(read_message::<Hello>(&mut channel).unwrap().supports(THEME));
                [
                    "name = \"nord\"",
                    "name = \"nord\"",
                    "name = ",
                    "name = \"dracula\"",
                ]
                .map(|theme| {
                    std::fs::write(&path, format!("[theme]\n{theme}\n")).unwrap();
                    channel.write_all(b"?").unwrap();
                    let snapshot: Snapshot = read_message(&mut channel).unwrap();
                    snapshot.theme.map(|theme| theme.name)
                })
            }
        });
        serve(host_in, &mut host_out, IDLE_LIMIT, || {}).unwrap();
        match before {
            Some(text) => std::fs::write(&path, text).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }
        assert_eq!(
            client.join().unwrap(),
            [Some("nord".into()), None, None, Some("dracula".into())]
        );
    }

    #[test]
    fn authentication_and_old_command_errors_require_attention() {
        for (detail, kind) in [
            (
                "unknown sessions command `watch`",
                io::ErrorKind::Unsupported,
            ),
            (
                "Permission denied (publickey)",
                io::ErrorKind::PermissionDenied,
            ),
            (
                "Host key verification failed",
                io::ErrorKind::PermissionDenied,
            ),
            ("connection reset", io::ErrorKind::UnexpectedEof),
        ] {
            assert_eq!(
                handshake_error(io::Error::from(io::ErrorKind::UnexpectedEof), detail).kind(),
                kind
            );
        }
    }

    struct Channel(std::io::PipeReader, std::io::PipeWriter);
    impl Read for Channel {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl Write for Channel {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.1.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.1.flush()
        }
    }

    /// A host serving `serve` on its own thread, and the client end of its channel.
    fn host(
        idle_limit: Duration,
        on_idle: impl FnOnce() + Send + 'static,
    ) -> (std::thread::JoinHandle<io::Result<()>>, Channel) {
        let (host_in, client_out) = std::io::pipe().unwrap();
        let (client_in, mut host_out) = std::io::pipe().unwrap();
        let host = std::thread::spawn(move || serve(host_in, &mut host_out, idle_limit, on_idle));
        (host, Channel(client_in, client_out))
    }

    /// A client whose connection died without closing, as when the host slept, never polls
    /// again. The host gives up on it instead of waiting forever, but not while it still polls.
    #[test]
    fn the_host_gives_up_on_a_client_that_stops_polling() {
        let (idle, gave_up) = mpsc::channel();
        let (_host, mut client) = host(Duration::from_millis(300), move || {
            let _ = idle.send(());
        });
        handshake(&mut client).unwrap();
        for _ in 0..6 {
            pull_requests(&mut client, Vec::new()).unwrap();
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(
            gave_up.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "gave up on a polling client"
        );
        // The connection dies partway through a request: the host still gives up.
        client.write_all(b"p").unwrap();
        gave_up.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    fn hold(client: &mut Channel, seconds: u32) {
        client.write_all(b"w").unwrap();
        write_message(
            client,
            &HoldQuery {
                seconds,
                quiet: false,
            },
        )
        .unwrap();
    }

    /// A sleeping phone hears of an agent that needs it because the host answers by itself. It is
    /// not woken for anything else, and it can still have an answer at once when it wakes up.
    #[test]
    fn a_held_snapshot_is_answered_when_an_agent_changes_or_the_client_asks_again() {
        use crate::session::protocol::AgentState;
        let agent = |state, task: &str, changed_at| {
            serde_json::from_value::<crate::session::protocol::AgentSummary>(serde_json::json!({
                "session": "dev",
                "reference": {
                    "pane": {
                        "session_instance": crate::session::protocol::SessionInstanceId::for_test("dev"),
                        "pane_id": 1,
                        "generation": 1,
                    },
                    "incarnation": 1,
                },
                "agent": "claude",
                "label": "Claude Code",
                "state": state,
                "task": task,
                "changed_at": changed_at,
            }))
            .unwrap()
        };
        // `None` while the session is too busy to say.
        let current = Arc::new(Mutex::new(Some(agent(AgentState::Working, "one", 1))));
        let (looked, looks) = mpsc::channel();
        let (idle, gave_up) = mpsc::channel();
        let (host_in, client_out) = std::io::pipe().unwrap();
        let (client_in, mut host_out) = std::io::pipe().unwrap();
        let shown = current.clone();
        let host = std::thread::spawn(move || {
            serve_with(
                host_in,
                &mut host_out,
                Duration::from_millis(200),
                move || {
                    let _ = idle.send(());
                },
                Duration::from_millis(5),
                |_| {
                    let _ = looked.send(());
                    let agents = Vec::from_iter(shown.lock().unwrap().clone());
                    Ok(Snapshot {
                        sessions: serde_json::json!([]),
                        busy: Vec::from_iter(agents.is_empty().then(|| "dev".into())),
                        agents,
                        projects: Vec::new(),
                        theme: None,
                        quiet: Vec::new(),
                        person_idle: None,
                        looked_at: Vec::new(),
                    })
                },
            )
        });
        let mut client = Channel(client_in, client_out);
        assert!(handshake(&mut client).unwrap().supports(HOLD));
        let answer = |client: &mut Channel| read_message::<Snapshot>(client).unwrap().agents;

        // Nothing was told yet, so there is nothing to wait for.
        hold(&mut client, 600);
        assert_eq!(answer(&mut client)[0].state, AgentState::Working);

        hold(&mut client, 600);
        for shown in [None, Some(agent(AgentState::Working, "two", 1))] {
            *current.lock().unwrap() = shown;
            while looks.try_recv().is_ok() {}
            for _ in 0..3 {
                looks.recv_timeout(Duration::from_secs(5)).unwrap();
            }
        }
        // Longer than the client may be silent when no answer is held.
        assert!(gave_up.recv_timeout(Duration::from_millis(400)).is_err());
        *current.lock().unwrap() = Some(agent(AgentState::Blocked, "three", 2));
        let told = answer(&mut client);
        assert_eq!(told[0].state, AgentState::Blocked);
        assert_eq!(
            told[0].task.as_deref(),
            Some("three"),
            "answered for a busy session or the new task alone"
        );

        // Two answers for two questions, the held one first.
        hold(&mut client, 600);
        client.write_all(b"?").unwrap();
        assert_eq!(answer(&mut client).len(), 1);
        assert_eq!(answer(&mut client).len(), 1);

        // The time is up.
        hold(&mut client, 0);
        assert_eq!(answer(&mut client).len(), 1);

        hold(&mut client, 600);
        drop(client);
        host.join().unwrap().unwrap();
    }

    /// Someone sits at the computer when an agent finishes. The phone sleeps until it is time to
    /// say so, and learns of it at once when it asks, with a word to keep quiet.
    #[test]
    fn a_held_snapshot_waits_for_an_agent_that_is_kept_quiet() {
        use crate::session::protocol::AgentState;
        let agent = |state, seen, age: u64| {
            serde_json::from_value::<crate::session::protocol::AgentSummary>(serde_json::json!({
                "session": "dev",
                "reference": {
                    "pane": {
                        "session_instance": crate::session::protocol::SessionInstanceId::for_test("dev"),
                        "pane_id": 1,
                        "generation": 1,
                    },
                    "incarnation": 1,
                },
                "agent": "claude",
                "label": "Claude Code",
                "state": state,
                "completions": 1,
                "seen": seen,
                "changed_at": crate::runtime_metrics::unix_time_millis() - age,
            }))
            .unwrap()
        };
        let idle = Some(Duration::from_secs(300));
        let attended = Arc::new(Mutex::new(Vec::new()));
        let looked_at = attended.clone();
        // The agent, unless the session is too busy to say, and how long the person is idle.
        let current = Arc::new(Mutex::new((
            Some(agent(AgentState::Working, 1, 60_000)),
            idle,
        )));
        let (looked, looks) = mpsc::channel();
        let (host_in, client_out) = std::io::pipe().unwrap();
        let (client_in, mut host_out) = std::io::pipe().unwrap();
        let shown = current.clone();
        let host = std::thread::spawn(move || {
            serve_with(
                host_in,
                &mut host_out,
                Duration::from_secs(5),
                || {},
                Duration::from_millis(5),
                |_| {
                    let (agent, person_idle) = shown.lock().unwrap().clone();
                    let _ = looked.send(());
                    Ok(Snapshot {
                        sessions: serde_json::json!([]),
                        busy: Vec::from_iter(agent.is_none().then(|| "dev".into())),
                        agents: Vec::from_iter(agent),
                        projects: Vec::new(),
                        theme: None,
                        quiet: Vec::new(),
                        person_idle,
                        looked_at: looked_at.lock().unwrap().clone(),
                    })
                },
            )
        });
        let mut client = Channel(client_in, client_out);
        assert!(handshake(&mut client).unwrap().supports(QUIET));
        let ask = |client: &mut Channel| {
            client.write_all(b"w").unwrap();
            let query = HoldQuery {
                seconds: 600,
                quiet: true,
            };
            write_message(client, &query).unwrap();
        };
        let answer = |client: &mut Channel| {
            let told = read_message::<Snapshot>(client).unwrap();
            (told.agents[0].state, told.quiet.len())
        };
        ask(&mut client);
        assert_eq!(answer(&mut client), (AgentState::Working, 0));

        ask(&mut client);
        let done = agent(AgentState::Done, 0, 1_000);
        for shown in [(Some(done.clone()), idle), (None, None), (Some(done), idle)] {
            *current.lock().unwrap() = shown;
            while looks.try_recv().is_ok() {}
            for _ in 0..3 {
                looks.recv_timeout(Duration::from_secs(5)).unwrap();
            }
        }
        // Whoever asks meanwhile hears of it, so the held answer was still to come.
        client.write_all(b"?").unwrap();
        assert_eq!(answer(&mut client), (AgentState::Done, 1));
        assert_eq!(answer(&mut client), (AgentState::Done, 1));

        // Told quietly before, it is news when nobody reacted.
        ask(&mut client);
        *current.lock().unwrap() = (Some(agent(AgentState::Done, 0, 50_000)), idle);
        assert_eq!(answer(&mut client), (AgentState::Done, 0));

        // One that waits long since is kept quiet for good once they looked at it.
        let blocked = agent(AgentState::Blocked, 1, 600_000);
        *attended.lock().unwrap() = vec![blocked.reference.clone()];
        *current.lock().unwrap() = (Some(blocked), None);
        client.write_all(b"?").unwrap();
        assert_eq!(answer(&mut client), (AgentState::Blocked, 1));

        drop(client);
        host.join().unwrap().unwrap();
    }

    /// The watch hello announces `agent-seen`, and advancing `seen` wakes a held snapshot even
    /// when the agent's raw state and `changed_at` stay the same.
    #[test]
    fn hello_announces_agent_seen_and_held_snapshot_wakes_on_seen_change() {
        use crate::session::protocol::{AgentState, Capability};
        let agent = |seen: Option<u64>| {
            serde_json::from_value::<crate::session::protocol::AgentSummary>(serde_json::json!({
                "session": "dev",
                "reference": {
                    "pane": {
                        "session_instance": crate::session::protocol::SessionInstanceId::for_test("dev"),
                        "pane_id": 1,
                        "generation": 1,
                    },
                    "incarnation": 1,
                },
                "agent": "claude",
                "label": "Claude Code",
                "state": AgentState::Done,
                "completions": 1,
                "seen": seen,
                "changed_at": 10,
            }))
            .unwrap()
        };
        let current = Arc::new(Mutex::new(agent(Some(0))));
        let (host_in, client_out) = std::io::pipe().unwrap();
        let (client_in, mut host_out) = std::io::pipe().unwrap();
        let shown = current.clone();
        let host = std::thread::spawn(move || {
            serve_with(
                host_in,
                &mut host_out,
                Duration::from_secs(5),
                || {},
                Duration::from_millis(5),
                |_| {
                    Ok(Snapshot {
                        sessions: serde_json::json!([]),
                        busy: Vec::new(),
                        agents: vec![shown.lock().unwrap().clone()],
                        projects: Vec::new(),
                        theme: None,
                        quiet: Vec::new(),
                        person_idle: None,
                        looked_at: Vec::new(),
                    })
                },
            )
        });
        let mut client = Channel(client_in, client_out);
        let peer = handshake(&mut client).unwrap();
        assert!(peer.supports(Capability::AgentSeen.as_str()));

        hold(&mut client, 600);
        let first = read_message::<Snapshot>(&mut client).unwrap();
        assert_eq!(first.agents[0].seen, Some(0));

        hold(&mut client, 600);
        *current.lock().unwrap() = agent(Some(1));
        let second = read_message::<Snapshot>(&mut client).unwrap();
        assert_eq!(second.agents[0].seen, Some(1));
        assert_eq!(second.agents[0].state, AgentState::Done);

        drop(client);
        host.join().unwrap().unwrap();
    }

    /// A client asks the host's watch channel about pull requests between snapshots: the host
    /// answers as its lookups complete and stops looking once asked about nothing.
    #[test]
    fn the_host_answers_pull_request_queries_on_the_watch_channel() {
        let (host, mut client) = host(IDLE_LIMIT, || {});
        let peer = handshake(&mut client).unwrap();
        assert!(peer.supports(PULL_REQUESTS));

        // Not a repository, so the lookup reports status unavailable: an answer all the same.
        let directory = tempfile::tempdir().unwrap();
        let repository = directory.path().to_string_lossy().into_owned();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let answer = loop {
            let answer = pull_requests(&mut client, vec![repository.clone()]).unwrap();
            if let Some(statuses) = answer.get(&repository) {
                break statuses.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the host never answered"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(answer.unavailable && answer.checkouts.is_empty());
        assert!(pull_requests(&mut client, Vec::new()).unwrap().is_empty());

        drop(client);
        host.join().unwrap().unwrap();
    }

    #[test]
    fn dropping_monitor_interrupts_a_silent_channel_and_retry_wait() {
        let (_input, writer) = std::io::pipe().unwrap();
        let (reader, _output) = std::io::pipe().unwrap();
        let connection = IpcConnection::from_piped(
            crate::platform::ipc::PipedConnection::from_reader_writer(writer, reader),
        );
        connection
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reading = connection.try_clone().unwrap();
        let (stop, stopped) = mpsc::channel();
        let monitor = Monitor {
            target: RemoteTarget::Alias("test.invalid".into()),
            generation: 1,
            stop,
            connection: Arc::new(Mutex::new(Some(connection))),
            pull_requests: Arc::default(),
        };
        let blocked = std::thread::spawn(move || {
            let mut byte = [0];
            reading.read(&mut byte)
        });
        drop(monitor);
        stopped.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(blocked.join().unwrap().unwrap(), 0);
    }

    #[test]
    fn retry_is_bounded() {
        assert_eq!(retry_delay(0), Duration::from_millis(500));
        assert_eq!(retry_delay(1), Duration::from_secs(1));
        assert_eq!(retry_delay(u32::MAX), Duration::from_secs(30));
    }
}
