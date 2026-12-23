//! Capture OpenSSH's interactive prompts instead of letting them reach the terminal.
//!
//! `ssh` reads a password, a key passphrase, or a host-key confirmation from `/dev/tty` — not from
//! the stdin rozi handed it. A prompt raised while the TUI owns the terminal therefore paints over
//! the running UI *and* swallows the keystrokes meant for it, which neither side recovers from.
//!
//! `SSH_ASKPASS_REQUIRE=force` (OpenSSH 8.4+) redirects every one of those prompts to a helper
//! program, and this module makes rozi its own helper. The client binds a private endpoint,
//! [`configure`] points each ssh/scp child at it, and the re-executed `rozi` relays the prompt to
//! the running UI and prints back whatever the user typed. Nothing touches the terminal.
//!
//! The broker exists only while the TUI is up, and [`configure`] is a no-op without it. Every
//! pre-TUI path — the `--remote` startup install prompt, `rozi sessions list --remote` — therefore
//! keeps ssh's ordinary terminal prompt, which is the right answer when there is no UI to cover.
//!
//! Which invocations may prompt at all is the caller's [`SshPrompts`] choice. Once the TUI has
//! claimed the terminal, a prompt goes through the broker or nowhere: a bind failure, or an `ssh`
//! older than 8.4 that would ignore the redirect, runs every ssh in batch mode rather than letting a
//! prompt reach the terminal. A bind failure is not fatal and is not reported; a runtime directory rozi cannot bind in has already failed the session endpoints the
//! user will hear about first.

use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tui_lipan::CommandLink;

use crate::Msg;
use crate::platform::ipc::{IpcConnection, IpcEndpoint, IpcListener};
use crate::session::protocol::{read_frame_with_limit, write_frame};

/// Endpoint the helper connects back to. Set by [`configure`] on the ssh/scp child alone, so it
/// never reaches a pane's shell or the remote end of the connection.
const ENDPOINT_ENV: &str = "ROZI_ASKPASS_ENDPOINT";
/// Proof the helper is one rozi launched rather than an unrelated process that guessed the
/// endpoint name. The endpoint already lives in the private runtime directory; this is the second
/// lock on a door that only opens for prompts.
const TOKEN_ENV: &str = "ROZI_ASKPASS_TOKEN";
/// Which ssh is asking. Minted per [`configure`] call — that is, once per ssh or scp invocation —
/// and inherited by every helper that invocation runs, so all three of its retries carry one value
/// and the next invocation carries a different one.
///
/// This is what lets the UI tell "ssh asking again about the answer you just gave" from "a new
/// connection asking for the first time", which decides whether a refusal still stands and whether
/// a repeated question means the last answer was rejected. A pid would say the same thing, but
/// there is no cross-platform way to read one, and a nonce set before the spawn needs no OS.
const SESSION_ENV: &str = "ROZI_ASKPASS_SESSION";
/// The host connection an ssh belongs to, so its prompts go away with that connection and no other.
const CONNECT_EPOCH_ENV: &str = "ROZI_ASKPASS_CONNECT_EPOCH";
/// Attachment epoch for a reconnect-owned ssh process. Lets the UI reject a prompt that arrives
/// after Esc abandoned that reconnect.
const ATTACH_EPOCH_ENV: &str = "ROZI_ASKPASS_ATTACH_EPOCH";
/// OpenSSH sets this to `confirm` for a yes/no question and `none` for an informational message.
/// It has existed since 8.4 but is empty for several prompts that still want a yes/no answer
/// (host-key verification among them), so [`kind_for`] reads the prompt text as well.
const SSH_PROMPT_KIND_ENV: &str = "SSH_ASKPASS_PROMPT";

/// A prompt and its answer are each a line of text. Anything larger is a peer we should not be
/// talking to, so the frame limit stays far below the session protocol's.
const MAX_FRAME: usize = 64 * 1024;

/// How long the helper waits before giving up and failing its ssh. Long enough to go find a
/// password manager, short enough that a modal nobody answers cannot pin an ssh process forever.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);

/// Extra wall-clock budget for an ssh that may still have to be authenticated by hand.
///
/// `ssh` authenticates before its remote command can say anything, so a password typed into a
/// prompt is spent inside any deadline on that ssh. Charging the user's typing to the remote's
/// latency is what turns a slow password into "did not send a valid preamble" or "timed out".
/// Generous, because the wait ends the moment the answer is given, and because a genuinely dead
/// remote closes the pipe rather than going quiet, which fails immediately whatever this says.
pub(crate) const INTERACTIVE_AUTH_ALLOWANCE: Duration = Duration::from_secs(180);

/// What the prompt is asking for, which decides whether the answer is masked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskpassKind {
    /// A password or key passphrase. Masked, and never echoed anywhere.
    Secret,
    /// A permission question OpenSSH asks through the helper — agent key confirmation, and
    /// anything else it flags with `SSH_ASKPASS_PROMPT`. Two answers and no third: `ask_permission`
    /// takes an empty reply or `yes` as consent and everything else as a refusal, so the dialog
    /// offers the two words rather than a field to type one into.
    Confirm,
    /// Host-key verification. Shown in clear — the fingerprint the user is checking is the whole
    /// point of the question — and answered by typing, because which answers OpenSSH accepts here
    /// has changed across versions: `yes` and `no` always, the fingerprint itself only since 8.1.
    /// Offering two buttons would quietly drop the third answer on the versions that take it.
    HostKey,
    /// Installation requested by a connection. A picker epoch rejects abandoned attempts.
    Install {
        probe_epoch: Option<u64>,
        plan: super::InstallPlan,
    },
    /// Rozi's own offer to log in with a key next time, on a host that just took a password.
    KeyLogin { plan: super::KeyLoginPlan },
}

impl AskpassKind {
    pub fn is_secret(self) -> bool {
        matches!(self, Self::Secret)
    }

    /// Whether the answer is one of two words rather than something typed. Decides whether the
    /// modal shows a button row or a field.
    pub fn is_choice(self) -> bool {
        matches!(
            self,
            Self::Confirm | Self::Install { .. } | Self::KeyLogin { .. }
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AskpassRequest {
    token: String,
    session: String,
    #[serde(default)]
    attach_epoch: Option<u64>,
    #[serde(default)]
    connect_epoch: Option<u64>,
    kind: AskpassKind,
    prompt: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AskpassReply {
    Answer { text: String },
    Cancel,
}

struct Broker {
    endpoint: IpcEndpoint,
    token: String,
    /// The UI, for news that is not a question: an accepted install reporting its progress.
    link: CommandLink<Msg>,
}

static BROKER: OnceLock<Broker> = OnceLock::new();
/// Claimed once so a second [`start`] cannot bind a second endpoint while the first is still
/// coming up.
static STARTED: AtomicBool = AtomicBool::new(false);
/// Set once the TUI is about to own the terminal. From then on a prompt belongs in the UI or
/// nowhere: ssh asking on `/dev/tty` would paint over the UI and take its keystrokes.
static UI_OWNS_TERMINAL: AtomicBool = AtomicBool::new(false);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Prompt workers waiting on the UI, by request id. A `Vec` rather than a map: at most a couple of
/// ssh processes ever prompt at once, and `HashMap::new` is not const.
static PENDING: Mutex<Vec<(u64, SyncSender<AskpassReply>)>> = Mutex::new(Vec::new());
/// The login questions the user answered for each host connection still under way, by its epoch.
/// The questions only: an answer is never kept.
static ANSWERED_SECRETS: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());

/// Who may answer an OpenSSH prompt raised by one ssh or scp invocation.
///
/// The caller chooses, because only it knows whether a person asked for this connection. An
/// automatic reconnect or a background probe passes [`Never`](Self::Never) even inside a running
/// UI; `[remote] batch_mode = true` turns every policy into `Never`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SshPrompts {
    /// The running UI answers through this client's broker. Without the broker nobody does: ssh
    /// runs in batch mode rather than falling back to the terminal the UI is drawing on.
    Ui,
    /// ssh asks on the controlling terminal, which no UI owns.
    Terminal,
    /// Nobody is there to answer.
    Never,
}

impl SshPrompts {
    /// Who answers for an operation a person just asked for in this process: the UI once it owns
    /// the terminal, otherwise the terminal when there is one.
    pub(crate) fn interactive() -> Self {
        Self::interactive_for(
            UI_OWNS_TERMINAL.load(Ordering::SeqCst),
            io::stdin().is_terminal(),
        )
    }

    fn interactive_for(ui_owns_terminal: bool, terminal: bool) -> Self {
        if ui_owns_terminal {
            Self::Ui
        } else if terminal {
            Self::Terminal
        } else {
            Self::Never
        }
    }

    /// Whether ssh may prompt under this policy. `batch_mode` is `[remote] batch_mode`.
    pub(crate) fn allows_prompt(self, batch_mode: bool) -> bool {
        self.allows_prompt_with(batch_mode, || may_prompt() && ssh_redirects_prompts())
    }

    /// `ui_can_answer` is asked only for [`Ui`](Self::Ui), so a CLI run never spawns `ssh -V`.
    fn allows_prompt_with(self, batch_mode: bool, ui_can_answer: impl FnOnce() -> bool) -> bool {
        !batch_mode
            && match self {
                Self::Ui => ui_can_answer(),
                Self::Terminal => true,
                Self::Never => false,
            }
    }
}

/// Whether the `ssh` on `PATH` honours `SSH_ASKPASS_REQUIRE=force`, which arrived in OpenSSH 8.4.
/// An older client ignores it and asks on the terminal the UI is drawing on, so it gets no prompts
/// at all. Asked once per process; an `ssh -V` that fails or names no OpenSSH version counts as
/// too old.
pub(crate) fn ssh_redirects_prompts() -> bool {
    static REDIRECTS: OnceLock<bool> = OnceLock::new();
    *REDIRECTS.get_or_init(|| {
        crate::platform::command::run_bounded_argv_command(
            "ssh",
            &["-V"],
            Duration::from_secs(5),
            4096,
        )
        .ok()
        .and_then(|output| {
            // OpenSSH prints its version on stderr; read both in case a wrapper does otherwise.
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&output.stdout)
            );
            openssh_version(&text)
        })
        .is_some_and(|version| version >= (8, 4))
    })
}

/// `(major, minor)` from `ssh -V` output such as `OpenSSH_9.6p1 Ubuntu-3ubuntu13, OpenSSL 3.0.13`
/// or `OpenSSH_for_Windows_8.1p1, LibreSSL 3.0.2`.
fn openssh_version(text: &str) -> Option<(u32, u32)> {
    let rest = &text[text.find("OpenSSH_")? + "OpenSSH_".len()..];
    let rest = rest.strip_prefix("for_Windows_").unwrap_or(rest);
    let (major, rest) = rest.split_once('.')?;
    let minor_len = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    Some((major.parse().ok()?, rest[..minor_len].parse().ok()?))
}

/// Record that the TUI is about to take the terminal. Called before mount, so even an ssh spawned
/// before the broker binds counts as UI-owned and fails closed instead of prompting on the tty.
pub(crate) fn claim_terminal() {
    UI_OWNS_TERMINAL.store(true, Ordering::SeqCst);
}

/// Bind the endpoint and start answering prompts. Idempotent; safe to call before any remote host
/// is configured, since nothing connects until an ssh child actually prompts.
pub(crate) fn start(link: CommandLink<Msg>) {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Ok((broker, listener)) = bind(link.clone()) else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("rozi-askpass".to_string())
        .spawn(move || accept_loop(listener, link));
    if spawned.is_ok() {
        let _ = BROKER.set(broker);
    }
}

fn bind(link: CommandLink<Msg>) -> io::Result<(Broker, IpcListener)> {
    let dir = crate::control::runtime_dir()?;
    // Named by pid like the control endpoint, so a crashed predecessor's leftover is reclaimed by
    // `bind` (which replaces only an endpoint nothing answers) rather than accumulating.
    let endpoint = IpcEndpoint::at_path(dir.join(format!("askpass-{}.sock", std::process::id())));
    let bound = endpoint.bind()?;
    let broker = Broker {
        endpoint: bound.endpoint().clone(),
        token: fresh_token(),
        link,
    };
    Ok((broker, bound.into_listener()))
}

/// Whether an ssh spawned now could raise a prompt in the UI — that is, whether the broker is up.
/// Callers use it to decide how long a wait might legitimately include a person typing.
pub(crate) fn may_prompt() -> bool {
    BROKER.get().is_some()
}

/// A question rozi asked itself, answered. What comes of it is reported under the same name.
#[derive(Clone)]
pub(crate) struct Asked {
    session: String,
    /// `None` when the question was closed.
    pub(crate) answer: Option<String>,
}

/// Ask whether to install rozi on a host.
pub(crate) fn confirm_install(
    question: String,
    probe_epoch: Option<u64>,
    plan: super::InstallPlan,
) -> Result<Asked, String> {
    let broker = BROKER
        .get()
        .ok_or("remote installation requires an interactive UI")?;
    let kind = AskpassKind::Install { probe_epoch, plan };
    ask(broker, kind, probe_epoch, question)
}

/// Ask whether to set up key login: `yes`, `no`, or `never`. `None` when there is no UI to ask it.
pub(crate) fn offer_key_login(question: String, plan: super::KeyLoginPlan) -> Option<Asked> {
    ask(
        BROKER.get()?,
        AskpassKind::KeyLogin { plan },
        None,
        question,
    )
    .ok()
}

impl Asked {
    /// Work on a question nobody had to be asked. No card carries this name.
    pub(crate) fn unasked() -> Self {
        Self {
            session: String::new(),
            answer: None,
        }
    }

    pub(crate) fn accepted(&self) -> bool {
        self.answer
            .as_deref()
            .is_some_and(|text| matches!(text.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
    }

    /// Tell the UI which of the steps it agreed to is reached.
    pub(crate) fn advanced(&self, step: Option<usize>) {
        if let Some(step) = step {
            self.send(crate::msg::HostMsg::TaskAdvanced {
                session: self.session.clone(),
                step,
            });
        }
    }

    /// Tell the UI how much of that step is done.
    pub(crate) fn progressed(&self, done: u64, total: u64) {
        self.send(crate::msg::HostMsg::TaskProgressed {
            session: self.session.clone(),
            done,
            total,
        });
    }

    pub(crate) fn installed(
        &self,
        target: &super::RemoteTarget,
        connect_epoch: Option<u64>,
        result: Result<(), String>,
    ) {
        self.send(crate::msg::HostMsg::Installed {
            session: self.session.clone(),
            target: target.clone(),
            connect_epoch,
            result,
        });
    }

    pub(crate) fn key_login(&self, target: &super::RemoteTarget, outcome: super::KeyLoginOutcome) {
        self.send(crate::msg::HostMsg::KeyLogin {
            session: self.session.clone(),
            target: target.clone(),
            outcome,
        });
    }

    fn send(&self, msg: crate::msg::HostMsg) {
        if let Some(broker) = BROKER.get() {
            broker.link.send(Msg::Host(msg));
        }
    }
}

/// Queue a question of rozi's own with the prompts ssh raises, and wait for the answer.
fn ask(
    broker: &Broker,
    kind: AskpassKind,
    connect_epoch: Option<u64>,
    prompt: String,
) -> Result<Asked, String> {
    // Names the question, where a prompt of ssh carries its invocation's name.
    let session = format!("rozi-{}", fresh_token());
    let helper = Helper {
        endpoint: broker.endpoint.clone(),
        token: broker.token.clone(),
        session: session.clone(),
        attach_epoch: None,
        connect_epoch,
        kind,
        prompt,
    };
    let answer = match helper.request().map_err(|error| error.to_string())? {
        AskpassReply::Answer { text } => Some(text),
        AskpassReply::Cancel => None,
    };
    Ok(Asked { session, answer })
}

/// Take the login questions answered for host connection `epoch`, which is over.
pub(crate) fn take_answered_secrets(epoch: u64) -> Vec<String> {
    let Ok(mut answered) = ANSWERED_SECRETS.lock() else {
        return Vec::new();
    };
    let (taken, kept) = std::mem::take(&mut *answered)
        .into_iter()
        .partition(|(asked_for, _)| *asked_for == epoch);
    *answered = kept;
    taken.into_iter().map(|(_, question)| question).collect()
}

/// Tell the UI an accepted install on `target` started or finished, so the host can read as
/// installing while the binary is copied. Without a UI there is nobody to tell.
pub(crate) fn report_install(target: &super::RemoteTarget, installing: bool) {
    if let Some(broker) = BROKER.get() {
        broker.link.send(Msg::RemoteInstallProgress {
            target: target.clone(),
            installing,
        });
    }
}

/// Retire the endpoint on the way out, so a quit does not leave a socket behind in the runtime
/// directory. The accept thread dies with the process; only the on-disk trace needs retiring.
pub(crate) fn shutdown() {
    if let Some(broker) = BROKER.get() {
        broker.endpoint.remove_stale();
    }
}

fn accept_loop(listener: IpcListener, link: CommandLink<Msg>) {
    loop {
        match listener.accept() {
            Ok(conn) => {
                let link = link.clone();
                // One thread per prompt: the worker blocks until the user answers, and a second
                // ssh must not queue behind it at the accept.
                let _ = std::thread::Builder::new()
                    .name("rozi-askpass-prompt".to_string())
                    .spawn(move || serve(conn, link));
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn serve(mut conn: IpcConnection, link: CommandLink<Msg>) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(request) = read_frame_with_limit::<_, AskpassRequest>(&mut conn, MAX_FRAME) else {
        return;
    };
    let Some(broker) = BROKER.get() else {
        return;
    };
    if !token_matches(&request.token, &broker.token) {
        return;
    }

    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = sync_channel(1);
    if let Ok(mut pending) = PENDING.lock() {
        pending.push((id, tx));
    } else {
        return;
    }
    let secret_of = request
        .connect_epoch
        .filter(|_| {
            request.kind.is_secret()
                || (request.kind == AskpassKind::HostKey && !asks_about_host_key(&request.prompt))
        })
        .map(|epoch| (epoch, request.prompt.clone()));
    link.send(Msg::RemoteAskpassPrompt {
        id,
        session: request.session,
        attach_epoch: request.attach_epoch,
        connect_epoch: request.connect_epoch,
        kind: request.kind,
        prompt: request.prompt,
    });

    let reply = match rx.recv_timeout(ANSWER_TIMEOUT) {
        Ok(reply) => reply,
        Err(RecvTimeoutError::Timeout) => {
            // The modal is still up in front of a user who walked away; take it down with the ssh
            // it belonged to rather than leaving a dialog that answers nothing.
            link.send(Msg::RemoteAskpassExpired { id });
            AskpassReply::Cancel
        }
        Err(RecvTimeoutError::Disconnected) => AskpassReply::Cancel,
    };
    forget(id);
    // Before ssh gets the answer, so it is on record by the time the connection succeeds.
    if matches!(reply, AskpassReply::Answer { .. })
        && let Some(question) = secret_of
        && let Ok(mut answered) = ANSWERED_SECRETS.lock()
    {
        answered.push(question);
    }

    let _ = conn.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = write_frame(&mut conn, &reply);
}

fn forget(id: u64) {
    if let Ok(mut pending) = PENDING.lock() {
        pending.retain(|(pending_id, _)| *pending_id != id);
    }
}

fn take(id: u64) -> Option<SyncSender<AskpassReply>> {
    let mut pending = PENDING.lock().ok()?;
    let index = pending
        .iter()
        .position(|(pending_id, _)| *pending_id == id)?;
    Some(pending.swap_remove(index).1)
}

/// Hand the user's answer to the waiting ssh. Answering an id twice, or answering one whose helper
/// already gave up, is a no-op.
pub(crate) fn answer(id: u64, text: String) {
    if let Some(tx) = take(id) {
        let _ = tx.send(AskpassReply::Answer { text });
    }
}

/// Refuse the prompt. `ssh` treats a helper that declines as an authentication failure and stops,
/// which is what makes Esc a way out of a host that keeps asking.
pub(crate) fn cancel(id: u64) {
    if let Some(tx) = take(id) {
        let _ = tx.send(AskpassReply::Cancel);
    }
}

/// Point one ssh or scp child at this client's broker.
///
/// Overrides any `SSH_ASKPASS` the user's environment already carries: a desktop askpass would pop
/// a window for a terminal the multiplexer is drawing, and the whole point here is that the answer
/// is collected in the UI the user is looking at.
pub(crate) fn configure(command: &mut Command) {
    let Some(broker) = BROKER.get() else {
        return;
    };
    let Some(exe) = crate::platform::paths::current_binary() else {
        return;
    };
    command
        .env("SSH_ASKPASS", exe)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env(ENDPOINT_ENV, broker.endpoint.path())
        .env(TOKEN_ENV, &broker.token)
        .env(SESSION_ENV, fresh_token());
    match CONNECT_EPOCH.get() {
        Some(epoch) => command.env(CONNECT_EPOCH_ENV, epoch.to_string()),
        None => command.env_remove(CONNECT_EPOCH_ENV),
    };
}

/// Make `command` fail at a prompt instead of showing it, prompts of a jump host's own `ssh`
/// included: `BatchMode` does not reach that one, and it inherits this environment.
pub(crate) fn refuse_prompts(command: &mut Command) {
    command
        .env("SSH_ASKPASS", "rozi-answers-no-prompts")
        .env("SSH_ASKPASS_REQUIRE", "force");
    // With the way to the UI gone too, nothing ssh starts can ask through it.
    for name in [
        ENDPOINT_ENV,
        TOKEN_ENV,
        SESSION_ENV,
        CONNECT_EPOCH_ENV,
        ATTACH_EPOCH_ENV,
    ] {
        command.env_remove(name);
    }
}

thread_local! {
    static CONNECT_EPOCH: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Mark every ssh this thread starts from now on as part of host connection `epoch`. Reaching a
/// host takes several commands in a row, on a thread that does nothing else.
pub(crate) fn scope_thread_to_connection(epoch: u64) {
    CONNECT_EPOCH.set(Some(epoch));
}

/// Scope prompts from one reconnect so a later epoch can reject them without putting a stale SSH
/// dialog over the session picker.
pub(crate) fn scope_attach(command: &mut Command, epoch: u64) {
    command.env(ATTACH_EPOCH_ENV, epoch.to_string());
}

/// This binary re-executed by `ssh` as its askpass helper: the prompt arrives as the argument, the
/// endpoint and token in the environment.
///
/// Recognized before CLI parsing, because the prompt text is not an argument `rozi` accepts and
/// there is no argv shape that could be mistaken for one. Both environment variables are required,
/// and [`configure`] is the only thing that sets either.
pub struct Helper {
    endpoint: IpcEndpoint,
    token: String,
    session: String,
    attach_epoch: Option<u64>,
    connect_epoch: Option<u64>,
    kind: AskpassKind,
    prompt: String,
}

pub fn helper_invocation() -> Option<Helper> {
    let endpoint = std::env::var_os(ENDPOINT_ENV).filter(|path| !path.is_empty())?;
    let token = std::env::var(TOKEN_ENV).ok().filter(|t| !t.is_empty())?;
    // OpenSSH passes the whole prompt as a single argument, but joining is free insurance against
    // a build that splits it.
    let prompt = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    Some(Helper {
        endpoint: IpcEndpoint::at_path(PathBuf::from(endpoint)),
        token,
        session: std::env::var(SESSION_ENV).unwrap_or_default(),
        attach_epoch: std::env::var(ATTACH_EPOCH_ENV)
            .ok()
            .and_then(|epoch| epoch.parse().ok()),
        connect_epoch: std::env::var(CONNECT_EPOCH_ENV)
            .ok()
            .and_then(|epoch| epoch.parse().ok()),
        kind: kind_for(&prompt),
        prompt,
    })
}

impl Helper {
    /// Ask the running UI, print the answer the way `ssh` reads it, and exit.
    ///
    /// A failure here exits non-zero rather than falling back to the terminal. Falling back would
    /// reintroduce the exact prompt this module exists to keep off a terminal the TUI is drawing
    /// on; failing the connection is recoverable, a scrambled UI is not.
    pub fn run(self) -> ! {
        match self.request() {
            Ok(AskpassReply::Answer { text }) => {
                use std::io::Write as _;
                let mut stdout = io::stdout().lock();
                if stdout
                    .write_all(text.as_bytes())
                    .and_then(|()| stdout.write_all(b"\n"))
                    .and_then(|()| stdout.flush())
                    .is_err()
                {
                    std::process::exit(1);
                }
                std::process::exit(0)
            }
            Ok(AskpassReply::Cancel) | Err(_) => std::process::exit(1),
        }
    }

    fn request(&self) -> io::Result<AskpassReply> {
        let mut conn = self.endpoint.connect()?;
        conn.set_write_timeout(Some(Duration::from_secs(5)))?;
        // No read timeout: the answer arrives when the user finishes typing, and the broker's own
        // `ANSWER_TIMEOUT` is what bounds the wait. Set before the request goes out, not after: a
        // broker can answer and close at once, and macOS refuses a socket option on a socket whose
        // peer has closed (`EINVAL`), which would fail the helper with the answer already waiting.
        conn.set_read_timeout(None)?;
        write_frame(
            &mut conn,
            &AskpassRequest {
                token: self.token.clone(),
                session: self.session.clone(),
                attach_epoch: self.attach_epoch,
                connect_epoch: self.connect_epoch,
                kind: self.kind,
                prompt: self.prompt.clone(),
            },
        )?;
        read_frame_with_limit(&mut conn, MAX_FRAME)
    }
}

/// Whether the prompt wants a secret, a typed host-key answer, or one of two words.
///
/// The text is read first, and only for the one shape it identifies beyond doubt: a prompt that
/// spells out its own answers is host-key verification, whatever `SSH_ASKPASS_PROMPT` says about
/// it — and that env var says nothing at all on the versions where it is unset for this prompt.
/// Getting it wrong the other way costs the user the fingerprint answer, so the words win.
///
/// Everything else defers to `SSH_ASKPASS_PROMPT`, which is authoritative where OpenSSH sets it.
fn kind_for(prompt: &str) -> AskpassKind {
    let lowered = prompt.to_ascii_lowercase();
    if lowered.contains("(yes/no") || lowered.contains("type 'yes'") {
        return AskpassKind::HostKey;
    }
    match std::env::var(SSH_PROMPT_KIND_ENV).as_deref() {
        Ok("confirm") | Ok("none") => AskpassKind::Confirm,
        _ => AskpassKind::Secret,
    }
}

/// Whether a prompt that spells out its answers is OpenSSH's own about a host key, rather than a
/// server's (`Approve the push (yes/no)?`) that is one more step of the login.
fn asks_about_host_key(prompt: &str) -> bool {
    let lowered = prompt.to_ascii_lowercase();
    lowered.contains("continue connecting") || lowered.contains("or the fingerprint")
}

/// The fingerprint a host-key prompt is asking the user to compare, if it names one.
///
/// Lifted out so the dialog can repeat it on a line of its own. It is the one string in the prompt
/// that has to be read character by character, and inside the sentence OpenSSH wraps it in it
/// breaks across lines with a full stop attached — which is exactly the shape you cannot compare
/// against a fingerprint someone read out to you.
///
/// Deliberately additive. The verbatim question stays on screen above it, so a prompt this does not
/// recognise costs the convenience line and nothing else. Reformatting OpenSSH's own security
/// question would mean a phrasing change silently altering what the user agreed to; repeating one
/// token out of it cannot.
pub(crate) fn host_key_fingerprint(prompt: &str) -> Option<&str> {
    prompt.split_whitespace().find_map(|token| {
        let token = token.trim_end_matches(['.', ',', ')']);
        let named = token
            .strip_prefix("SHA256:")
            .or_else(|| token.strip_prefix("MD5:"))?;
        // Long enough to be a digest rather than a bare label at the end of a line.
        (named.len() >= 16).then_some(token)
    })
}

/// Length-checked, branch-free-ish comparison. The endpoint's directory permissions are the real
/// boundary; this only keeps a wrong token from being told it was close.
fn token_matches(candidate: &str, expected: &str) -> bool {
    if candidate.len() != expected.len() {
        return false;
    }
    candidate
        .bytes()
        .zip(expected.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

fn fresh_token() -> String {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("operating-system randomness unavailable");
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut token, "{byte:02x}").expect("writing to a String cannot fail");
    }
    token
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_prompts_go_to_the_ui_once_it_owns_the_terminal() {
        assert_eq!(SshPrompts::interactive_for(true, true), SshPrompts::Ui);
        assert_eq!(SshPrompts::interactive_for(true, false), SshPrompts::Ui);
        assert_eq!(
            SshPrompts::interactive_for(false, true),
            SshPrompts::Terminal
        );
        assert_eq!(SshPrompts::interactive_for(false, false), SshPrompts::Never);
    }

    #[test]
    fn ui_prompts_fail_closed_without_a_broker_and_batch_mode_always_wins() {
        for ui in [false, true] {
            for policy in [SshPrompts::Ui, SshPrompts::Terminal, SshPrompts::Never] {
                assert!(!policy.allows_prompt_with(true, || ui));
            }
            assert!(!SshPrompts::Never.allows_prompt_with(false, || ui));
            assert!(SshPrompts::Terminal.allows_prompt_with(false, || ui));
        }
        assert!(SshPrompts::Ui.allows_prompt_with(false, || true));
        assert!(!SshPrompts::Ui.allows_prompt_with(false, || false));
        assert!(
            SshPrompts::Terminal.allows_prompt_with(false, || panic!("CLI must not probe ssh")),
            "only the UI policy depends on the broker and the ssh version"
        );
    }

    #[test]
    fn only_opensshs_host_key_question_is_no_step_of_the_login() {
        assert!(asks_about_host_key(
            "The authenticity of host 'h (10.0.0.5)' can't be established.\n\
             Are you sure you want to continue connecting (yes/no/[fingerprint])? "
        ));
        assert!(asks_about_host_key(
            "Please type 'yes', 'no' or the fingerprint: "
        ));
        assert!(!asks_about_host_key(
            "(dev@h) Approve the push on your phone (yes/no)? "
        ));
    }

    #[test]
    fn refusing_prompts_takes_the_way_to_the_ui_away() {
        let mut command = Command::new("ssh");
        for name in [ENDPOINT_ENV, TOKEN_ENV, SESSION_ENV, CONNECT_EPOCH_ENV] {
            command.env(name, "set");
        }
        refuse_prompts(&mut command);
        let left: Vec<_> = command
            .get_envs()
            .filter_map(|(name, value)| value.map(|_| name.to_owned()))
            .collect();
        assert_eq!(left, ["SSH_ASKPASS", "SSH_ASKPASS_REQUIRE"]);
    }

    #[test]
    fn openssh_versions_parse_from_ssh_dash_v() {
        assert_eq!(
            openssh_version("OpenSSH_9.6p1 Ubuntu-3ubuntu13, OpenSSL 3.0.13 30 Jan 2024\n"),
            Some((9, 6))
        );
        assert_eq!(
            openssh_version("OpenSSH_for_Windows_8.1p1, LibreSSL 3.0.2"),
            Some((8, 1))
        );
        assert_eq!(openssh_version("OpenSSH_8.4, LibreSSL 3.3.6"), Some((8, 4)));
        assert_eq!(
            openssh_version("OpenSSH_10.0p2, OpenSSL 3.5.0"),
            Some((10, 0))
        );
        assert_eq!(openssh_version("Dropbear v2022.83"), None);
        assert_eq!(openssh_version(""), None);
        assert!((8, 1) < (8, 4) && (10, 0) >= (8, 4));
    }

    /// The prompt that keeps its field: it names its own answers, and one of them is a string only
    /// the user can supply.
    #[test]
    fn host_key_verification_is_recognised_by_its_words_and_not_by_a_prompt_kind() {
        let prompt = "The authenticity of host 'localhost (::1)' can't be established.\n\
             ED25519 key fingerprint is: SHA256:abc\n\
             Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
        assert_eq!(kind_for(prompt), AskpassKind::HostKey);
        assert_eq!(
            kind_for("Please type 'yes', 'no' or the fingerprint: "),
            AskpassKind::HostKey
        );
        assert!(!AskpassKind::HostKey.is_choice());
    }

    /// A permission question carries no answers in its text, so the env var is all there is to go
    /// on — and it is enough, because `ask_permission` only ever takes two answers.
    #[test]
    fn a_permission_prompt_is_answered_by_choosing_rather_than_typing() {
        assert!(AskpassKind::Confirm.is_choice());
        assert!(
            AskpassKind::Install {
                probe_epoch: None,
                plan: crate::session::remote::InstallPlan { downloads: false }
            }
            .is_choice()
        );
        assert!(!AskpassKind::Secret.is_choice());
    }

    /// The prompt OpenSSH 10.5 actually sends, captured from a live connection to an unknown host.
    #[test]
    fn the_fingerprint_is_lifted_out_of_the_sentence_that_wraps_it() {
        let prompt = "The authenticity of host '127.0.0.1 (127.0.0.1)' can't be established.\n\
             ED25519 key fingerprint is: SHA256:BjOtNAS/Ufwm/M92ccSyM40S6UxInjnigz9bv2mmza8\n\
             This key is not known by any other names.\n\
             Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
        assert_eq!(
            host_key_fingerprint(prompt),
            Some("SHA256:BjOtNAS/Ufwm/M92ccSyM40S6UxInjnigz9bv2mmza8")
        );
        // The full stop OpenSSH ends the sentence with is not part of what you compare.
        assert_eq!(
            host_key_fingerprint("ED25519 key fingerprint is SHA256:qJv1zHtestqJv1zHtest."),
            Some("SHA256:qJv1zHtestqJv1zHtest")
        );
        assert_eq!(
            host_key_fingerprint("MD5:0123456789abcdef0123456789abcdef"),
            Some("MD5:0123456789abcdef0123456789abcdef")
        );
        // Nothing to lift is a normal outcome, not a failure: the question above it is still
        // complete.
        assert_eq!(host_key_fingerprint("dev@workbox's password: "), None);
        assert_eq!(
            host_key_fingerprint("Please type 'yes', 'no' or the fingerprint: "),
            None
        );
        assert_eq!(
            host_key_fingerprint("the SHA256: prefix alone is a label"),
            None
        );
    }

    #[test]
    fn a_password_prompt_is_masked() {
        assert_eq!(kind_for("dev@workbox's password: "), AskpassKind::Secret);
        assert_eq!(
            kind_for("Enter passphrase for key '/home/dev/.ssh/id_ed25519': "),
            AskpassKind::Secret
        );
    }

    #[test]
    fn a_token_of_the_wrong_length_or_the_wrong_bytes_is_refused() {
        let expected = fresh_token();
        assert!(token_matches(&expected, &expected));
        assert!(!token_matches("", &expected));
        assert!(!token_matches(&expected[..expected.len() - 1], &expected));
        let mut wrong = expected.clone();
        wrong.replace_range(0..1, if expected.starts_with('a') { "b" } else { "a" });
        assert!(!token_matches(&wrong, &expected));
        // A constant token would let any caller past the broker.
        assert_ne!(expected, fresh_token());
    }
}
