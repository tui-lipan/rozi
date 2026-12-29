//! Offer SSH key login on a host the user just logged in to with a password.
//!
//! A password works only while someone is there to type it, so background reconnects to such a host
//! stop as soon as the shared connection closes. The offer does what `ssh-copy-id` does, over the
//! connection that is already open, and then logs in once with the key to see whether it worked.
//!
//! OpenSSH stays in charge throughout. Its own resolved configuration says which keys it would try,
//! so rozi never picks a key that `ssh` would not use, and never edits the user's configuration.
//! Nothing is created or sent before the user agrees.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;

use crate::config::RemoteConfig;
use crate::platform::command::{CommandOutput, quote_posix_arg, run_bounded_argv_command_with_env};

use super::bootstrap::{RemoteFamily, SshDeadline, SshMultiplexing};
use super::bootstrap::{
    append_ssh_destination, run_ssh_command, ssh_base_command, ssh_base_command_with,
};
use super::{RemoteTarget, ResolvedRemote};

/// For `ssh -G`, `ssh-add` and `ssh-keygen`, none of which contact the host.
const LOCAL_TOOL_TIMEOUT: Duration = Duration::from_secs(10);
/// A key file is a few kilobytes. Anything larger is not one.
const MAX_KEY_FILE: u64 = 64 * 1024;
const NEW_KEY_NAME: &str = "id_ed25519";

/// Adds the key line in `$key` to the host's `authorized_keys`, unless it is there already.
///
/// A key that is commented out does not count as present. A last line without a newline is ended
/// first, or the two keys would become one invalid line.
const AUTHORIZE_SCRIPT: &str = r#"set -e
umask 077
set -f
set -- $key
dir="$HOME/.ssh"
file="$dir/authorized_keys"
mkdir -p "$dir"
if [ -f "$file" ] && grep -v '^[[:space:]]*#' "$file" | grep -qF -- "$2"; then
  exit 0
fi
if [ -s "$file" ] && [ -n "$(tail -c 1 "$file")" ]; then
  echo >> "$file"
fi
printf '%s\n' "$key" >> "$file"
if command -v restorecon >/dev/null 2>&1; then
  restorecon -F "$dir" "$file" >/dev/null 2>&1 || :
fi
"#;

/// Hosts offered key login in this run, which is not repeated.
static OFFERED: Mutex<Vec<RemoteTarget>> = Mutex::new(Vec::new());
/// Held while a key is created, so two hosts that were offered the same new key share it.
static CREATING: Mutex<()> = Mutex::new(());

/// How a key login the user agreed to turned out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyLoginOutcome {
    /// The host let the key in.
    Works,
    /// The key was added. It has a passphrase and is in no agent, so `ssh` still asks for that.
    AsksPassphrase,
    /// The key was added, and the host turned it down.
    Refused,
    /// The key was added, and the check ended before the host gave an answer.
    Unchecked(String),
    /// Nothing was added.
    Failed(String),
    /// "Never" could not be written down, so the host will be asked about again.
    ChoiceNotSaved(String),
}

impl KeyLoginOutcome {
    /// What to do about it, where there is something, with names to type in backticks.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Self::AsksPassphrase => Some("Load it with `ssh-add`, or SSH asks for its passphrase"),
            Self::Refused => Some("Check who can write to your home directory and `~/.ssh` there"),
            _ => None,
        }
    }
}

/// One thing done for a key login, in the order they happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyLoginStep {
    Create,
    Authorize,
    Check,
}

/// Which steps accepting an offer takes, known before it is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyLoginPlan {
    /// There is no key yet.
    pub creates: bool,
    /// The key can be tried without anyone typing its passphrase.
    pub checks: bool,
}

impl KeyLoginPlan {
    pub fn steps(self) -> impl Iterator<Item = KeyLoginStep> {
        [
            (self.creates, KeyLoginStep::Create),
            (true, KeyLoginStep::Authorize),
            (self.checks, KeyLoginStep::Check),
        ]
        .into_iter()
        .filter_map(|(taken, step)| taken.then_some(step))
    }
}

/// Offer key login on `target`, whose connection asked the questions in `prompts`, and set it up
/// if the user agrees. Blocks until they answer, so it runs on a thread of its own.
pub(crate) fn run(target: RemoteTarget, config: RemoteConfig, prompts: Vec<String>) {
    if crate::session::key_login_declined(&target) {
        return;
    }
    let Some(offer) = Offer::prepare(&target, &config, &prompts) else {
        return;
    };
    if !first_offer(&target) {
        return;
    }
    let Some(asked) = super::askpass::offer_key_login(offer.question(), offer.plan()) else {
        return;
    };
    let outcome = match asked.answer.as_deref() {
        Some("yes") => offer
            .accept(|step| asked.advanced(offer.plan().steps().position(|taken| taken == step))),
        Some("never") => match crate::session::decline_key_login(&target) {
            Ok(()) => return,
            Err(error) => KeyLoginOutcome::ChoiceNotSaved(error),
        },
        _ => return,
    };
    asked.key_login(&target, outcome);
}

/// Claim the one offer `target` gets in a run. Claimed only once there is something to offer, so a
/// connection that asked for something else leaves the offer to a later one.
fn first_offer(target: &RemoteTarget) -> bool {
    let mut offered = OFFERED.lock().unwrap_or_else(|held| held.into_inner());
    if offered.contains(target) {
        return false;
    }
    offered.push(target.clone());
    true
}

/// Treat `target` as a host nobody was asked about, now that it is forgotten or edited.
pub(crate) fn forget(target: &RemoteTarget) {
    OFFERED
        .lock()
        .unwrap_or_else(|held| held.into_inner())
        .retain(|entry| entry != target);
    crate::session::forget_key_login_choice(target);
}

struct Offer {
    resolved: ResolvedRemote,
    config: RemoteConfig,
    ssh: SshSettings,
    key: OfferedKey,
    home: PathBuf,
}

impl Offer {
    fn prepare(target: &RemoteTarget, config: &RemoteConfig, prompts: &[String]) -> Option<Self> {
        // Windows keeps administrators' keys in a shared file with an access list of its own.
        if super::binary::last_known(target, config)?.family != RemoteFamily::Posix {
            return None;
        }
        let home = crate::platform::paths::PlatformEnv::from_process()
            .home
            .or_else(|| crate::platform::paths::home_directory().map(Into::into))?;
        let resolved = ResolvedRemote::resolve(target, config);
        let ssh = SshSettings::read(&resolved, config)?;
        if !ssh.pubkey_authentication || !password_logged_in(prompts, &ssh) {
            return None;
        }
        let key = choose_key(&ssh, &home)?;
        Some(Self {
            resolved,
            config: config.clone(),
            ssh,
            key,
            home,
        })
    }

    /// The offer's `Label: value` lines.
    fn question(&self) -> String {
        let key = match &self.key {
            OfferedKey::Unattended { shown, .. } => shown.clone(),
            OfferedKey::Passphrase { shown, .. } => format!("{shown} (has a passphrase)"),
            OfferedKey::New(path) => format!(
                "{} (new, without a passphrase)",
                fold_home(path, &self.home)
            ),
        };
        format!(
            "Host: {}@{}\nKey: {key}\nAdded to: ~/.ssh/authorized_keys on the host",
            self.ssh.user, self.ssh.hostname
        )
    }

    fn plan(&self) -> KeyLoginPlan {
        KeyLoginPlan {
            creates: matches!(self.key, OfferedKey::New(_)),
            checks: !matches!(self.key, OfferedKey::Passphrase { .. }),
        }
    }

    /// Set key login up, saying which step is reached through `advanced`.
    fn accept(&self, advanced: impl Fn(KeyLoginStep)) -> KeyLoginOutcome {
        let public = match &self.key {
            OfferedKey::Unattended { public, .. } | OfferedKey::Passphrase { public, .. } => {
                public.clone()
            }
            OfferedKey::New(path) => match create_key(path) {
                Ok(public) => public,
                Err(error) => return KeyLoginOutcome::Failed(error),
            },
        };
        advanced(KeyLoginStep::Authorize);
        if let Err(error) = self.authorize(&public) {
            return KeyLoginOutcome::Failed(error);
        }
        if matches!(self.key, OfferedKey::Passphrase { .. }) {
            return KeyLoginOutcome::AsksPassphrase;
        }
        advanced(KeyLoginStep::Check);
        self.verify()
    }

    fn authorize(&self, public: &PublicKey) -> Result<(), String> {
        let mut command = ssh_base_command(&self.resolved, &self.config);
        append_ssh_destination(&mut command, &self.resolved);
        command
            .args(["sh", "-s"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = run_ssh_command(
            &mut command,
            Some(Box::new(std::io::Cursor::new(authorize_script(public)))),
            SshDeadline::for_config(&self.config).command(),
        )
        .map_err(|error| error.to_string())?;
        if output.status == Some(0) {
            return Ok(());
        }
        Err(last_line(&output.stderr)
            .unwrap_or_else(|| "the host did not accept the change".to_string()))
    }

    /// Log in once more the way a background reconnect does: over a connection of its own, with
    /// nobody to answer a prompt.
    fn verify(&self) -> KeyLoginOutcome {
        let config = self.config.unattended();
        let mut command = ssh_base_command_with(
            &self.resolved,
            &config,
            config.connection_timeout_secs,
            SshMultiplexing::Disabled,
        );
        super::askpass::refuse_prompts(&mut command);
        command
            .args(["-o", "ClearAllForwardings=yes"])
            .args(["-o", "PreferredAuthentications=publickey"]);
        append_ssh_destination(&mut command, &self.resolved);
        command
            .arg("true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match run_ssh_command(
            &mut command,
            None,
            SshDeadline::with_prompts(config.connection_timeout_secs, false).command(),
        ) {
            Ok(output) if output.status == Some(0) => KeyLoginOutcome::Works,
            Ok(output) => {
                // A jump host can turn the check away too, and says nothing about this key.
                let refused = format!("{}@{}: Permission denied", self.ssh.user, self.ssh.hostname);
                if String::from_utf8_lossy(&output.stderr).contains(&refused) {
                    KeyLoginOutcome::Refused
                } else {
                    KeyLoginOutcome::Unchecked(
                        last_line(&output.stderr)
                            .unwrap_or_else(|| "ssh did not say why".to_string()),
                    )
                }
            }
            Err(error) => KeyLoginOutcome::Unchecked(error.to_string()),
        }
    }
}

/// The script for the host's `sh` to read on stdin. The login shell sees only `sh -s`, because csh
/// and fish quote differently. `sh` reads a braced block to its end before running any of it, so a
/// connection that drops halfway changes nothing.
fn authorize_script(public: &PublicKey) -> String {
    format!(
        "{{\nkey={}\n{AUTHORIZE_SCRIPT}}}\n",
        quote_posix_arg(&public.line)
    )
}

/// What `ssh -G` says it would do for a host, as far as key login is concerned.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct SshSettings {
    user: String,
    /// Where it connects to.
    pub(super) address: String,
    /// The name `ssh` puts in its password prompt.
    hostname: String,
    /// The files it takes keys from, as written: `~` is not expanded.
    identity_files: Vec<String>,
    identity_agent: Option<String>,
    identities_only: bool,
    pubkey_authentication: bool,
    /// Another machine is on the way and may have asked for a password of its own.
    proxied: bool,
}

impl SshSettings {
    pub(super) fn read(resolved: &ResolvedRemote, config: &RemoteConfig) -> Option<Self> {
        let mut command = ssh_base_command_with(
            resolved,
            &config.unattended(),
            config.connection_timeout_secs,
            SshMultiplexing::Disabled,
        );
        command.arg("-G");
        append_ssh_destination(&mut command, resolved);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = run_ssh_command(&mut command, None, LOCAL_TOOL_TIMEOUT).ok()?;
        (output.status == Some(0))
            .then(|| Self::parse(&String::from_utf8_lossy(&output.stdout)))
            .flatten()
    }

    fn parse(text: &str) -> Option<Self> {
        let mut settings = Self {
            pubkey_authentication: true,
            ..Self::default()
        };
        let mut host_key_alias = None;
        for line in text.lines() {
            let Some((name, value)) = line.trim().split_once(' ') else {
                continue;
            };
            let value = value.trim();
            match name.to_ascii_lowercase().as_str() {
                "user" => settings.user = value.to_string(),
                "hostname" => settings.hostname = value.to_string(),
                "hostkeyalias" => host_key_alias = Some(value.to_string()),
                "identityfile" => settings.identity_files.push(value.to_string()),
                "identityagent" => settings.identity_agent = Some(value.to_string()),
                "identitiesonly" => settings.identities_only = value == "yes",
                "pubkeyauthentication" => {
                    settings.pubkey_authentication &= !matches!(value, "no" | "false")
                }
                "preferredauthentications" => {
                    settings.pubkey_authentication &= value
                        .split(',')
                        .any(|method| method.trim().eq_ignore_ascii_case("publickey"))
                }
                "proxyjump" | "proxycommand" => settings.proxied |= value != "none",
                _ => {}
            }
        }
        settings.address.clone_from(&settings.hostname);
        if let Some(alias) = host_key_alias {
            settings.hostname = alias;
        }
        (!settings.user.is_empty() && !settings.hostname.is_empty()).then_some(settings)
    }

    /// Where `ssh-add` finds the agent `ssh` would ask, or `None` when it asks none.
    fn agent_environment(&self, home: &Path) -> Option<Vec<(String, String)>> {
        let socket = match self.identity_agent.as_deref() {
            None | Some("SSH_AUTH_SOCK") => return Some(Vec::new()),
            Some("none") => return None,
            Some(value) => match value.strip_prefix('$') {
                Some(name) => {
                    std::env::var(name.trim_start_matches('{').trim_end_matches('}')).ok()?
                }
                None => expand_home(value, home)?.to_str()?.to_string(),
            },
        };
        Some(vec![("SSH_AUTH_SOCK".to_string(), socket)])
    }
}

/// Whether `prompts`, the questions the user answered while connecting, show that this host itself
/// logged them in with an account password.
///
/// The password of a jump host says nothing about the host behind it. A host that also wants a
/// code has a policy that a key alone would not satisfy.
fn password_logged_in(prompts: &[String], ssh: &SshSettings) -> bool {
    let mut password = false;
    for prompt in prompts {
        match AccountPrompt::read(prompt, &ssh.user) {
            AccountPrompt::Password(Some((user, host))) => {
                password |= user == ssh.user && host.eq_ignore_ascii_case(&ssh.hostname);
            }
            AccountPrompt::Password(None) => password |= !ssh.proxied,
            AccountPrompt::Passphrase => {}
            AccountPrompt::Other => return false,
        }
    }
    password
}

#[derive(Debug, PartialEq, Eq)]
enum AccountPrompt {
    /// The account password, with the login it is for when the prompt names one.
    Password(Option<(String, String)>),
    /// The passphrase of a local key.
    Passphrase,
    /// A code, or anything else a password does not answer.
    Other,
}

impl AccountPrompt {
    /// OpenSSH writes `user@host's password:` itself. A server that asks through
    /// keyboard-interactive words the question, and OpenSSH puts `(user@host)` in front of it.
    ///
    /// `user` is the account being logged in to: a server that names whose password it wants has to
    /// name that one, or it is asking for something else.
    fn read(prompt: &str, user: &str) -> Self {
        let login = |text: &str| {
            text.rsplit_once('@')
                .map(|(user, host)| (user.to_string(), host.to_string()))
        };
        let prompt = prompt.trim();
        let (named, question) = match prompt
            .strip_prefix('(')
            .and_then(|rest| rest.split_once(") "))
        {
            Some((account, question)) => (login(account), question),
            None => (None, prompt),
        };
        let question = question.trim().trim_end_matches(':').trim_end();
        let lowered = question.to_ascii_lowercase();
        if lowered.starts_with("enter passphrase for") {
            return Self::Passphrase;
        }
        if matches!(
            lowered.as_str(),
            "password" | "enter password" | "enter your password" | "unix password"
        ) {
            return Self::Password(named);
        }
        // Lowering ASCII keeps every byte in place, so the lengths carry over.
        let account = if lowered.ends_with("'s password") {
            let account = &question[..question.len() - "'s password".len()];
            if let (None, Some(login)) = (&named, login(account)) {
                return Self::Password(Some(login));
            }
            account
        } else if lowered.starts_with("password for ") {
            &question["password for ".len()..]
        } else {
            return Self::Other;
        };
        // What follows an `@` here can be a realm rather than the host.
        if account.split('@').next() == Some(user) {
            Self::Password(named)
        } else {
            Self::Other
        }
    }
}

/// One line of an `authorized_keys` or `.pub` file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PublicKey {
    line: String,
    algorithm: String,
    blob: String,
}

impl PublicKey {
    /// Reads the first line of `text` and nothing else, so a crafted file cannot add a second key
    /// or an `authorized_keys` option to the host.
    fn parse(text: &str) -> Option<Self> {
        let line = text.lines().next()?.trim();
        if line.chars().any(char::is_control) {
            return None;
        }
        let mut words = line.split_ascii_whitespace();
        let (algorithm, blob) = (words.next()?, words.next()?);
        let known = ["ssh-", "ecdsa-", "sk-"]
            .iter()
            .any(|prefix| algorithm.starts_with(prefix));
        // Certificates are signed elsewhere and never listed. sshd no longer accepts DSA.
        if !known || algorithm.contains("-cert-") || algorithm == "ssh-dss" {
            return None;
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(blob)
            .ok()?;
        let name_len = u32::from_be_bytes(decoded.get(..4)?.try_into().ok()?) as usize;
        if decoded.get(4..4usize.checked_add(name_len)?)? != algorithm.as_bytes() {
            return None;
        }
        Some(Self {
            line: line.to_string(),
            algorithm: algorithm.to_string(),
            blob: blob.to_string(),
        })
    }

    /// A security key wants a touch for each login, which a background reconnect cannot give it.
    fn needs_touch(&self) -> bool {
        self.algorithm.starts_with("sk-")
    }
}

#[derive(Debug, PartialEq, Eq)]
enum OfferedKey {
    /// `ssh` can use this key without asking anything.
    Unattended { public: PublicKey, shown: String },
    /// Works once the user types its passphrase or loads it into an agent.
    Passphrase { public: PublicKey, shown: String },
    /// There is no key to use, so one would be created here.
    New(PathBuf),
}

/// The key `ssh` would log in with, preferring one that needs nobody at the keyboard.
fn choose_key(ssh: &SshSettings, home: &Path) -> Option<OfferedKey> {
    let agent = agent_keys(ssh, home);
    let files: Vec<PathBuf> = ssh
        .identity_files
        .iter()
        .filter_map(|file| expand_home(file, home))
        .collect();
    let mut locked = None;
    for path in &files {
        match read_identity(path) {
            Some(Identity::Usable(public)) if !public.needs_touch() => {
                let shown = fold_home(path, home);
                return Some(OfferedKey::Unattended { public, shown });
            }
            Some(Identity::Locked(public)) if !public.needs_touch() => {
                let shown = fold_home(path, home);
                if agent.iter().any(|key| key.blob == public.blob) {
                    return Some(OfferedKey::Unattended { public, shown });
                }
                locked.get_or_insert(OfferedKey::Passphrase { public, shown });
            }
            Some(Identity::AgentOnly(public))
                if !public.needs_touch() && agent.iter().any(|key| key.blob == public.blob) =>
            {
                let shown = fold_home(path, home);
                return Some(OfferedKey::Unattended { public, shown });
            }
            _ => {}
        }
    }
    if !ssh.identities_only
        && let Some(public) = agent.into_iter().find(|key| !key.needs_touch())
    {
        let comment = public.line.splitn(3, ' ').nth(2).unwrap_or_default();
        let shown = if comment.is_empty() {
            "from your SSH agent".to_string()
        } else {
            format!("{comment} (from your SSH agent)")
        };
        return Some(OfferedKey::Unattended { public, shown });
    }
    locked.or_else(|| new_key_path(&files).map(OfferedKey::New))
}

/// Where a new key goes: the file `ssh` already looks for, so no configuration has to change.
fn new_key_path(files: &[PathBuf]) -> Option<PathBuf> {
    files
        .iter()
        .find(|path| {
            path.file_name().is_some_and(|name| name == NEW_KEY_NAME)
                && absent(path)
                && absent(&public_path(path))
        })
        .cloned()
}

/// Whether nothing at all is at `path`, a dangling link included.
fn absent(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn public_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".pub");
    PathBuf::from(name)
}

enum Identity {
    Usable(PublicKey),
    /// Only its owner's passphrase, or an agent that holds it, can use this key.
    Locked(PublicKey),
    /// The file is the public half, so the key is of use only while an agent holds it.
    AgentOnly(PublicKey),
}

fn read_identity(path: &Path) -> Option<Identity> {
    let text = read_key_file(path)?;
    if let Some(public) = PublicKey::parse(&text) {
        return Some(Identity::AgentOnly(public));
    }
    let output = local_tool("ssh-keygen", &["-y", "-P", "", "-f", path.to_str()?], &[])?;
    // Derived from the private key rather than read from the file beside it, which may be stale.
    if output.status == Some(0) {
        return PublicKey::parse(&String::from_utf8_lossy(&output.stdout)).map(Identity::Usable);
    }
    // Any other failure, such as a file others can read, stops `ssh` from using the key as well.
    if !String::from_utf8_lossy(&output.stderr).contains("passphrase") {
        return None;
    }
    PublicKey::parse(&read_key_file(&public_path(path))?).map(Identity::Locked)
}

fn read_key_file(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_KEY_FILE {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn agent_keys(ssh: &SshSettings, home: &Path) -> Vec<PublicKey> {
    let Some(environment) = ssh.agent_environment(home) else {
        return Vec::new();
    };
    local_tool("ssh-add", &["-L"], &environment)
        .filter(|output| output.status == Some(0))
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(PublicKey::parse)
                .collect()
        })
        .unwrap_or_default()
}

/// Create the key at `path`, or take the one that came to be there since it was offered, which can
/// be another host's answer to the same offer.
fn create_key(path: &Path) -> Result<PublicKey, String> {
    let _creating = CREATING.lock().unwrap_or_else(|held| held.into_inner());
    if !absent(path) {
        return match read_identity(path) {
            Some(Identity::Usable(public)) if !public.needs_touch() => Ok(public),
            _ => Err(format!("{} already exists", path.display())),
        };
    }
    // `ssh-keygen` asks before it replaces a private key, and replaces this one without a word.
    if !absent(&public_path(path)) {
        return Err(format!("{} already exists", public_path(path).display()));
    }
    if let Some(dir) = path.parent() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(dir)
            .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    }
    let shown = path.display();
    let output = path
        .to_str()
        .and_then(|path| {
            local_tool(
                "ssh-keygen",
                &["-q", "-t", "ed25519", "-N", "", "-f", path],
                &[],
            )
        })
        .ok_or_else(|| "could not run ssh-keygen".to_string())?;
    if output.status != Some(0) {
        let reason = last_line(&output.stderr).unwrap_or_else(|| "ssh-keygen failed".to_string());
        return Err(format!("could not create {shown}: {reason}"));
    }
    read_key_file(&public_path(path))
        .and_then(|text| PublicKey::parse(&text))
        .ok_or_else(|| format!("ssh-keygen left no usable key at {shown}"))
}

fn local_tool(
    program: &str,
    args: &[&str],
    environment: &[(String, String)],
) -> Option<CommandOutput> {
    run_bounded_argv_command_with_env(
        program,
        args,
        environment,
        None,
        LOCAL_TOOL_TIMEOUT,
        MAX_KEY_FILE as usize,
    )
    .ok()
}

/// The absolute path of a file named in SSH configuration, or `None` for one written with tokens
/// that only `ssh` expands.
fn expand_home(file: &str, home: &Path) -> Option<PathBuf> {
    let path = match file.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(file),
    };
    (path.is_absolute() && !file.contains('%')).then_some(path)
}

fn fold_home(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn last_line(text: &[u8]) -> Option<String> {
    String::from_utf8_lossy(text)
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDAxMjM0NTY3ODkwMTIzNDU2Nzg5MDEyMzQ1Njc4OTAx";

    fn settings(text: &str) -> SshSettings {
        SshSettings::parse(text).expect("complete ssh -G output")
    }

    fn typed(prompts: &[&str], ssh: &SshSettings) -> bool {
        let prompts: Vec<_> = prompts.iter().map(|prompt| prompt.to_string()).collect();
        password_logged_in(&prompts, ssh)
    }

    #[test]
    fn only_this_hosts_account_password_calls_for_an_offer() {
        let direct = settings("user dev\nhostname 10.0.0.5\n");
        assert!(typed(&["dev@10.0.0.5's password: "], &direct));
        assert!(typed(&["(dev@10.0.0.5) Password: "], &direct));
        assert!(typed(&["(dev@10.0.0.5) Password for dev@box:"], &direct));
        assert!(typed(&["Password:"], &direct));
        assert!(typed(
            &[
                "Enter passphrase for key '/home/me/.ssh/id_rsa': ",
                "dev@10.0.0.5's password: "
            ],
            &direct
        ));
        assert!(!typed(&[], &direct));
        assert!(!typed(
            &["Enter passphrase for key '/home/me/.ssh/id_rsa': "],
            &direct
        ));
        assert!(!typed(&["dev@bastion's password: "], &direct));
        assert!(!typed(&["root@10.0.0.5's password: "], &direct));
        // A second factor stays, whatever a key replaces.
        assert!(!typed(
            &[
                "(dev@10.0.0.5) Password: ",
                "(dev@10.0.0.5) Verification code: "
            ],
            &direct
        ));

        for prompt in [
            "(dev@10.0.0.5) dev@10.0.0.5's password: ",
            "(dev@10.0.0.5) dev's Password:",
            "(dev@10.0.0.5) Enter password: ",
            "Password for dev@EXAMPLE.COM: ",
        ] {
            assert!(typed(&[prompt], &direct), "{prompt}");
        }
        assert!(!typed(
            &[
                "(dev@10.0.0.5) Password: ",
                "(dev@10.0.0.5) Password for token: "
            ],
            &direct
        ));

        // A jump host on the way may be the one that asked without saying who it is.
        let jumped = settings("user dev\nhostname 10.0.0.5\nproxyjump bastion\n");
        assert!(!typed(&["Password:"], &jumped));
        assert!(!typed(&["dev@bastion's password: "], &jumped));
        assert!(typed(
            &["dev@bastion's password: ", "dev@10.0.0.5's password: "],
            &jumped
        ));
        let aliased = settings("user dev\nhostname 10.0.0.5\nhostkeyalias box\nproxyjump none\n");
        assert!(typed(&["dev@box's password: "], &aliased));
        assert!(!aliased.proxied);
    }

    #[test]
    fn ssh_settings_that_rule_a_key_out_are_read() {
        assert!(settings("user dev\nhostname h\n").pubkey_authentication);
        let off = settings("user dev\nhostname h\npubkeyauthentication false\nidentitiesonly yes");
        assert!(!off.pubkey_authentication);
        assert!(off.identities_only);
        assert_eq!(SshSettings::parse("hostname h\n"), None);
        let prefers = |methods: &str| {
            settings(&format!(
                "user dev\nhostname h\npubkeyauthentication true\n\
                 preferredauthentications {methods}\n"
            ))
            .pubkey_authentication
        };
        assert!(!prefers("password"));
        assert!(!prefers("keyboard-interactive,password"));
        assert!(prefers("password,publickey"));

        let home = Path::new("/home/me");
        let agent = |value: &str| {
            settings(&format!("user dev\nhostname h\nidentityagent {value}\n"))
                .agent_environment(home)
        };
        assert_eq!(agent("none"), None);
        assert_eq!(agent("SSH_AUTH_SOCK"), Some(Vec::new()));
        #[cfg(unix)]
        assert_eq!(
            agent("~/agent.sock"),
            Some(vec![(
                "SSH_AUTH_SOCK".to_string(),
                "/home/me/agent.sock".to_string()
            )])
        );
    }

    #[test]
    fn a_public_key_is_one_plain_line() {
        let key = PublicKey::parse(&format!("{ED25519} me@laptop\n{ED25519} second\n")).unwrap();
        assert_eq!(key.line, format!("{ED25519} me@laptop"));
        for refused in [
            String::new(),
            format!("command=\"sh\" {ED25519}"),
            format!("# {ED25519}"),
            format!("{ED25519}\u{7} me"),
            ED25519.replace("ssh-ed25519 ", "ssh-rsa "),
            "ssh-ed25519 not-base64!".to_string(),
            "ssh-ed25519 AAAA".to_string(),
            "-----BEGIN OPENSSH PRIVATE KEY-----".to_string(),
        ] {
            assert_eq!(PublicKey::parse(&refused), None, "{refused:?}");
        }
    }

    fn keygen(path: &Path, passphrase: &str) -> PublicKey {
        let path = path.to_str().unwrap();
        let output = local_tool(
            "ssh-keygen",
            &[
                "-q", "-t", "ed25519", "-N", passphrase, "-C", "", "-f", path,
            ],
            &[],
        )
        .expect("run ssh-keygen");
        assert_eq!(output.status, Some(0));
        PublicKey::parse(&std::fs::read_to_string(format!("{path}.pub")).unwrap()).unwrap()
    }

    #[test]
    fn a_key_that_asks_nothing_wins_and_a_new_one_is_the_last_resort() {
        if !crate::platform::command::program_exists("ssh-keygen") {
            eprintln!("skipping: ssh-keygen is not installed");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let ssh = settings(
            "user dev\nhostname h\nidentityagent none\nidentityfile ~/.ssh/id_rsa\n\
             identityfile ~/.ssh/id_ed25519\nidentityfile ~/.ssh/%h\n",
        );
        let dir = home.join(".ssh");
        let new = dir.join("id_ed25519");
        assert_eq!(choose_key(&ssh, home), Some(OfferedKey::New(new.clone())));
        assert!(!dir.exists(), "looking for a key creates nothing");

        // Created only on request, where ssh already looks, and never over an existing file.
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(public_path(&new), "appeared since").unwrap();
        assert!(create_key(&new).is_err());
        assert_eq!(
            std::fs::read_to_string(public_path(&new)).unwrap(),
            "appeared since"
        );
        std::fs::remove_dir_all(&dir).unwrap();
        let public = create_key(&new).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&dir), mode(&new)), (0o700, 0o600));
        }
        let before = std::fs::read(&new).unwrap();
        assert_eq!(
            create_key(&new).unwrap().blob,
            public.blob,
            "a second host offered the same new key gets that one"
        );
        assert_eq!(std::fs::read(&new).unwrap(), before);

        // The public file beside a key can belong to another one.
        std::fs::write(public_path(&new), format!("{ED25519} stale\n")).unwrap();
        let Some(OfferedKey::Unattended { public: used, .. }) = choose_key(&ssh, home) else {
            panic!("a key without a passphrase is used");
        };
        assert_eq!(used.blob, public.blob);

        // A locked key listed first gives way to one that asks nothing, and is used without one.
        let locked = keygen(&dir.join("id_rsa"), "a passphrase");
        assert!(matches!(
            choose_key(&ssh, home),
            Some(OfferedKey::Unattended { public, .. }) if public.blob == used.blob
        ));
        std::fs::remove_file(&new).unwrap();
        assert!(matches!(
            choose_key(&ssh, home),
            Some(OfferedKey::Passphrase { public, .. }) if public == locked
        ));

        assert!(create_key(&dir.join("id_rsa")).is_err(), "it is locked");

        // The public file is still there, so its name is not free for a new key.
        std::fs::remove_file(dir.join("id_rsa")).unwrap();
        assert_eq!(choose_key(&ssh, home), None);

        // The public half alone is a key only while an agent holds it, and none is running here.
        let public_only =
            settings("user dev\nhostname h\nidentityagent none\nidentityfile ~/.ssh/id_rsa.pub\n");
        assert!(dir.join("id_rsa.pub").exists());
        assert_eq!(choose_key(&public_only, home), None);
    }

    #[cfg(unix)]
    #[test]
    fn authorizing_a_key_keeps_the_file_valid_and_adds_it_once() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(".ssh/authorized_keys");
        let authorize = |line: &str| {
            let script = authorize_script(&PublicKey::parse(line).unwrap());
            let output = crate::platform::command::run_bounded_command(
                std::process::Command::new("sh")
                    .arg("-s")
                    .env("HOME", root.path())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
                Some(Box::new(std::io::Cursor::new(script))),
                LOCAL_TOOL_TIMEOUT,
                4096,
            )
            .unwrap();
            assert_eq!(
                output.status,
                Some(0),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            std::fs::read_to_string(&file).unwrap()
        };
        let mine = format!("{ED25519} * $(touch pwned) '; exit 1 # me@laptop");
        assert_eq!(authorize(&mine), format!("{mine}\n"));
        assert_eq!(authorize(&mine), format!("{mine}\n"));
        assert_eq!(
            authorize(&format!("{ED25519} renamed")),
            format!("{mine}\n"),
            "the same key under another comment is not a second key"
        );
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(file.parent().unwrap()), 0o700);
        }

        // An unfinished last line, and this key commented out.
        std::fs::write(&file, format!("# {ED25519} off\nssh-rsa other")).unwrap();
        assert_eq!(
            authorize(ED25519),
            format!("# {ED25519} off\nssh-rsa other\n{ED25519}\n")
        );
    }

    #[test]
    fn a_host_gets_one_offer_until_it_is_forgotten() {
        let _lock = crate::test_support::lock_persisted_state();
        let _state = crate::test_support::preserve_persisted_state();
        let target = RemoteTarget::Alias("one-key-login-offer".into());
        assert!(first_offer(&target));
        assert!(!first_offer(&target));
        forget(&target);
        assert!(first_offer(&target));
    }

    #[test]
    fn never_is_remembered_until_the_host_is_forgotten() {
        let _lock = crate::test_support::lock_persisted_state();
        let _state = crate::test_support::preserve_persisted_state();
        let target = RemoteTarget::Alias("key-login-choice".into());
        assert!(!crate::session::key_login_declined(&target));
        crate::session::decline_key_login(&target).unwrap();
        crate::session::decline_key_login(&target).unwrap();
        assert!(crate::session::key_login_declined(&target));
        crate::session::forget_key_login_choice(&target);
        assert!(!crate::session::key_login_declined(&target));
    }
}
