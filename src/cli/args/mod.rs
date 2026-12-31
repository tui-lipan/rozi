//! Parsing `rozi`'s argv into the [`ParsedCli`] shape `main.rs` dispatches on.
//!
//! Nothing here performs work: every variant is a decision already made, so a bad command line
//! fails before any socket, config file, or session is touched.

use std::path::PathBuf;

use crate::{control, session};

mod agents;
mod context;
mod extensions;
mod layout;
mod pair;
mod ports;
mod record;
mod sessions;
mod skill;
mod worktrees;

#[cfg(test)]
pub(super) use agents::HELP_SECTIONS as AGENTS_HELP_SECTIONS;
pub(crate) use agents::print_help as print_agents_help;
#[cfg(test)]
pub(super) use extensions::HELP_SECTIONS as EXTENSIONS_HELP_SECTIONS;
pub(crate) use extensions::print_check_help as print_extensions_check_help;
pub(crate) use extensions::print_help as print_extensions_help;
pub(crate) use extensions::print_install_help as print_extensions_install_help;
pub(crate) use extensions::print_remove_help as print_extensions_remove_help;
pub(crate) use extensions::print_update_help as print_extensions_update_help;
pub(crate) use pair::PairCli;
#[cfg(test)]
pub(super) use ports::HELP_SECTIONS as PORTS_HELP_SECTIONS;
pub(crate) use ports::print_help as print_ports_help;
#[cfg(test)]
pub(super) use record::HELP_SECTIONS as RECORD_HELP_SECTIONS;
pub(crate) use record::print_help as print_record_help;
pub(crate) use record::{ExportTarget, RecordCli};
#[cfg(test)]
pub(super) use sessions::HELP_SECTIONS as SESSIONS_HELP_SECTIONS;
pub(crate) use sessions::print_help as print_sessions_help;
#[cfg(test)]
pub(super) use worktrees::HELP_SECTIONS as WORKTREES_HELP_SECTIONS;
pub(crate) use worktrees::print_help as print_worktrees_help;
pub(crate) use worktrees::{WorktreesCli, WorktreesCommand};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CliArgs {
    pub(crate) session_command: SessionCommand,
    pub(crate) config_path: Option<String>,
    pub(crate) attach_session: Option<String>,
    /// Whether [`Self::attach_session`] was spelled `--session <NAME>` rather than positionally.
    ///
    /// The two are interchangeable for launching, and deliberately not for control: `rozi dev`
    /// starts a UI, so reading `rozi dev list-panes` as "talk to the session server called dev"
    /// would let one trailing word change what the command *is*. `--session` says it outright.
    pub(crate) session_flag_target: bool,
    pub(crate) here: bool,
    /// The parser accepted an explicit `--target self`. Bind the pane only after
    /// checking the calling process's exact identity, even with no foreground UI.
    pub(crate) target_self: bool,
    /// Force the startup session picker, overriding whatever `[session] startup` selects. A target
    /// wins over it, and `--remote` skips it: the session lives on the far host, which local
    /// discovery does not describe.
    pub(crate) pick: bool,
    /// SSH remote host alias or `ssh://` URL (`--remote`).
    pub(crate) remote: Option<String>,
    /// Trusted peer identity (`--peer`), resolved via a live reverse peer bridge or
    /// `[remote.peers.<id>]`.
    pub(crate) peer: Option<String>,
}

impl CliArgs {
    pub(crate) fn read_only(&self) -> bool {
        self.session_command.access().is_read_only()
    }

    /// The first option given that only shapes how a UI launches, for the commands that launch
    /// none and must refuse it rather than ignore it.
    fn launch_only_option(&self) -> Option<&'static str> {
        if self.read_only() {
            Some("--read-only")
        } else if self.pick {
            Some("--pick")
        } else {
            None
        }
    }
}

/// What a launch does with its session target. Each command carries the options only it accepts,
/// so a parsed launch cannot hold an option its command would ignore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SessionCommand {
    /// A bare target: attach when it is running, otherwise launch its same-name profile.
    Dwim { read_only: bool },
    /// `sessions attach`: join a running session, never create one.
    Attach(crate::state::AttachAccess),
    /// `sessions new`: create a session.
    New(NewSession),
}

impl Default for SessionCommand {
    fn default() -> Self {
        Self::Dwim { read_only: false }
    }
}

impl SessionCommand {
    pub(crate) fn access(&self) -> crate::state::AttachAccess {
        match self {
            Self::Dwim { read_only: true } => crate::state::AttachAccess::ReadOnly,
            Self::Dwim { read_only: false } | Self::New(_) => crate::state::AttachAccess::WRITABLE,
            Self::Attach(access) => *access,
        }
    }
}

/// `sessions new` and what the created session is seeded with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NewSession {
    /// Seed the session from this profile (`--profile`).
    pub(crate) profile: Option<String>,
    /// First-pane directory, on the session's host (`--cwd`).
    pub(crate) cwd: Option<String>,
    /// Record [`Self::cwd`] as the session's worktree origin, with its repository's checkouts on the
    /// session host. Set by `worktrees open`, never by argv.
    pub(crate) worktree_checkouts: Option<Vec<String>>,
}

/// `extensions deploy`: a bundle is too large for one control request, so the CLI streams it in
/// chunks to the named session and prints the final answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExtensionsDeployCli {
    pub(crate) id: String,
    pub(crate) session: String,
    pub(crate) remote: Option<String>,
    pub(crate) config_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ControlCli {
    pub(crate) config_path: Option<String>,
    pub(super) endpoint: ControlEndpoint,
    pub(super) request: control::ControlRequest,
    /// Explicit report format. Without one, a terminal gets human output and a pipe gets JSON.
    pub(super) output_format: Option<ListFormat>,
    /// `capture-pane --output`: write the capture itself to this file instead of reporting it.
    pub(super) output: Option<PathBuf>,
}

/// Which rozi a control command talks to.
///
/// Two endpoints answer the same commands. A UI endpoint belongs to a running rozi and can serve
/// everything, including the parts that only mean something on a screen. A session endpoint
/// belongs to a named session server and serves the subset that does not need one — which is what
/// makes a detached session scriptable at all.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ControlEndpoint {
    /// The local UI endpoint named by `--socket`, `ROZI_SOCKET`, or discovery.
    Ui(Option<PathBuf>),
    /// Resolve and verify the calling pane before issuing a control command.
    Here,
    /// Like `--here` with an explicit target, bound to the verified pane at dispatch.
    HereSelf,
    /// Report caller identity even when its environment is absent or stale.
    CallerContext,
    /// The named session server, reached with no UI in the picture (`--session <NAME>`).
    Session(String),
    /// A named session server on another host, reached over the SSH transport `--remote` attach
    /// already uses (`--remote <HOST> --session <NAME>`).
    Remote { target: String, session: String },
    /// A named session server on a trusted peer, reached over a live reverse peer bridge when one
    /// is open or else over the SSH target configured in `[remote.peers.<PEER>]`.
    Peer { peer: String, session: String },
    /// The session server the calling pane runs in, found by the pane's `ROZI_SESSION_INSTANCE`.
    ///
    /// Only `agents report` and `agents release` land here, and only when no UI endpoint was named.
    /// A remote pane has no `ROZI_SOCKET` because the UI is on another machine, and a restored or
    /// headless pane has none because there is no UI at all, but the server that owns the pane's
    /// agent state is always on this host. See [`own_session_endpoint`].
    OwnSession(crate::session::protocol::SessionInstanceId),
}

impl ControlEndpoint {
    /// Whether this endpoint is a session server, wherever it runs.
    ///
    /// The commands a session owns - waits, prompts, integration reports - are owned by it just as
    /// much when it is a hop away, so the checks that gate them cannot be a test for `Session`
    /// alone.
    pub(crate) fn is_session(&self) -> bool {
        matches!(
            self,
            Self::Session(_)
                | Self::Remote { .. }
                | Self::Peer { .. }
                | Self::OwnSession(_)
                | Self::Here
                | Self::HereSelf
        )
    }
}

/// `rozi publish`: the stdio bridge a program uses to publish the activity rows running inside its
/// own pane.
///
/// This exists so a publisher needs no IPC code of its own. On Windows `ROZI_SOCKET` names a
/// discovery entry rather than the pipe itself, and the pipe name must be derived rather than read
/// out of it, so a program cannot portably open the endpoint directly. Bridging through the binary
/// that already owns endpoint discovery and its security checks keeps every publisher to plain
/// line-delimited JSON on stdin and stdout.
#[derive(Debug)]
pub(crate) struct PublishCli {
    /// The UI named with `--socket`: the only endpoint tried when given.
    pub(super) socket: Option<PathBuf>,
    /// The `publish` request, carrying the declared `--kind` and `--name`.
    pub(super) command: control::ControlCommand,
}

#[derive(Debug)]
pub(crate) struct SubscribeCli {
    pub(super) endpoint: ControlEndpoint,
    pub(super) events: Vec<String>,
    pub(super) snapshot: bool,
    pub(super) after: Option<String>,
}

#[derive(Debug)]
pub(crate) struct PickCli {
    pub title: Option<String>,
    pub placeholder: Option<String>,
    pub socket: Option<PathBuf>,
    /// Speak the wire format on both sides instead of plain lines. Plain mode exists so a shell
    /// pipeline needs no `jq` on either end; `--json` is for a caller that wants groups, badges,
    /// disabled rows, or to replace the row set while the palette is open.
    pub json: bool,
}

#[derive(Debug)]
pub(crate) struct PromptCli {
    pub title: String,
    pub placeholder: Option<String>,
    pub value: Option<String>,
    pub masked: bool,
    pub socket: Option<PathBuf>,
    /// Print the reply object instead of the bare text.
    pub json: bool,
}

#[derive(Debug)]
pub(crate) enum ParsedCli {
    Help {
        /// Also show the plumbing a normal run never touches (`--help --advanced`).
        advanced: bool,
    },
    Version,
    Doctor {
        config_path: Option<String>,
    },
    Pair(PairCli),
    /// The hosts of [`PairCli::remote`] that this machine knows.
    PairList {
        json: bool,
        config_path: Option<String>,
    },
    /// The far side of a pairing over `--remote`.
    PairServe {
        also: Option<String>,
    },
    /// What the one-time key of a [`Self::Pair`] runs.
    PairAccept {
        ticket: std::path::PathBuf,
        keys: std::path::PathBuf,
    },
    /// What a [`Self::Pair`] has an administrator run on Windows.
    PairHold {
        ticket: std::path::PathBuf,
        public: String,
    },
    /// Print the release notes this binary embeds for a release, or for itself, byte for byte
    /// (`--release-notes [VERSION]`).
    ReleaseNotes(Option<semver::Version>),
    ApiDescribe,
    ApiSchema,
    ApiCommands,
    ApiCommand(String),
    Skill(SkillCommand),
    SkillHelp,
    AgentsHelp,
    Sessions(SessionsCommand),
    Extensions(ExtensionsCommand),
    ExtensionsDeploy(ExtensionsDeployCli),
    SessionsHelp,
    Worktrees(WorktreesCli),
    WorktreesHelp,
    PortsHelp,
    ExtensionsHelp,
    ExtensionsCheckHelp,
    ExtensionsInstallHelp,
    ExtensionsRemoveHelp,
    ExtensionsUpdateHelp,
    Install,
    InstallDesktop,
    Update(UpdateCommand),
    Run(CliArgs),
    /// `--resume-handoff <ID>`: come back as the client that relaunched into this build. Only a
    /// relaunch passes it, and always alone.
    ResumeHandoff(String),
    /// `--resume-program <PAYLOAD>`: run a reported command a restored pane held at its prompt.
    /// Only ever typed by Rozi itself; see [`crate::pane::launch::held_program_line`].
    ResumeProgram(String),
    Control(ControlCli),
    /// `agents ask --wait`, or `agents await --require-reply`: collect a request's answer.
    AgentAnswer(ControlCli, crate::cli::control::AnswerOptions),
    /// `agents launch`: open the agent with this id as `control` says, a `new-pane` naming nothing
    /// to run yet.
    AgentLaunch {
        control: ControlCli,
        agent: String,
    },
    Publish(PublishCli),
    Subscribe(SubscribeCli),
    Pick(PickCli),
    Prompt(PromptCli),
    Record(RecordCli),
    RecordHelp,
    Server {
        name: String,
        fresh: bool,
        config_path: Option<String>,
        startup_nonce: Option<String>,
        cwd: Option<String>,
        /// `false` keeps the server from writing snapshots (`--no-resurrect`).
        resurrect: bool,
    },
    /// Hidden: print this process's environment between two copies of a nonce, for reading the
    /// user's login environment (`platform::login_environment`).
    PrintEnvironment {
        nonce: String,
    },
    /// Hidden remote-side stdio proxy.
    RemoteServe {
        name: String,
        autostart: bool,
    },
    /// Hidden remote-side runner for one action call, which ends if its standard input closes.
    RemoteCall {
        name: String,
    },
    /// Hidden remote-side control runner: one JSON request in, one JSON response out.
    RemoteControl {
        name: String,
    },
    /// Hidden remote-side reverse peer bridge: exposes a client-owned private IPC endpoint on the
    /// remote host so agents there can reach back over the UI's existing outbound SSH channel.
    RemotePeerBridge {
        peer: String,
    },
    /// Hidden remote-side worktree runner: one JSON call in, one JSON reply out.
    RemoteWorktrees,
    /// Hidden remote-side file reader: one JSON request in, one JSON reply out.
    RemoteReadFile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SessionsCommand {
    Watch {
        config_path: Option<String>,
    },
    List {
        format: ListFormat,
        remote: Option<String>,
        config_path: Option<String>,
    },
    /// `sessions new <NAME> --detach [--cwd <DIR>] [--no-resurrect] [--remote <HOST>]`.
    NewDetached {
        name: String,
        cwd: Option<String>,
        /// `false` for `--no-resurrect`: the server never writes a snapshot.
        resurrect: bool,
        remote: Option<String>,
        config_path: Option<String>,
    },
    /// `sessions restart <NAME> [--no-resurrect] [--remote <HOST>]`.
    Restart {
        name: String,
        /// `false` for `--no-resurrect`: the new server never writes a snapshot.
        resurrect: bool,
        remote: Option<String>,
        config_path: Option<String>,
    },
    /// `sessions upgrade <NAME> [--remote <HOST>]`.
    Upgrade {
        name: String,
        remote: Option<String>,
        config_path: Option<String>,
    },
    Kill {
        name: String,
        remote: Option<String>,
        config_path: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExtensionsCommand {
    List {
        json: bool,
        verbose: bool,
        config_path: Option<String>,
    },
    New {
        id: String,
    },
    Check {
        path: PathBuf,
        json: bool,
    },
    Install {
        source: String,
        link: bool,
        config_path: Option<String>,
    },
    Remove {
        id: String,
        /// Also delete the extension's state directory on this machine.
        purge: bool,
        config_path: Option<String>,
    },
    Update {
        /// `None` (`--all`) updates every Git-managed installation.
        id: Option<String>,
        config_path: Option<String>,
    },
    /// Print what an extension's processes on this machine printed.
    Logs {
        id: String,
        /// Only this unit's log; every unit's when `None`.
        unit: Option<String>,
        lines: usize,
    },
    /// Serve a client's extension runtime over stdio. Started by Rozi itself over SSH; not listed
    /// in help.
    Runtime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillCommand {
    Install { global: bool, force: bool },
    Uninstall { global: bool },
    Status { global: bool },
    Print,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateCommand {
    Check,
    Apply,
    Rollback,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ListFormat {
    #[default]
    Text,
    Json,
}

/// Find a help namespace without treating global option values as command tokens.
fn help_namespace_index(args: &[String]) -> Option<usize> {
    let mut iter = args.iter().enumerate().peekable();
    while let Some((index, arg)) = iter.next() {
        if !arg.starts_with('-') {
            return matches!(
                arg.as_str(),
                "agents" | "sessions" | "worktrees" | "ports" | "extensions" | "skill" | "record"
            )
            .then_some(index);
        }
        let values = help_option_values(arg, iter.peek().map(|(_, value)| value.as_str()));
        for _ in 0..values {
            iter.next();
        }
    }
    None
}

fn help_option_values(option: &str, next: Option<&str>) -> usize {
    match option {
        "--session"
        | "--profile"
        | "--cwd"
        | "--config"
        | "--socket"
        | "--server"
        | "--remote-serve"
        | "--print-environment"
        | "--remote-control"
        | "--remote-call"
        | "--remote-peer-bridge"
        | "--remote-serve-existing"
        | "--peer" => 1,
        "--server-start" | "--fresh-server-start" => 2,
        "--remote" => usize::from(next.is_some_and(|value| {
            !value.starts_with('-') && !matches!(value, "sessions" | "worktrees" | "ports")
        })),
        _ => 0,
    }
}

/// The line printed under a parse error: the help of the namespace the arguments are in, since
/// that is where the failed command's syntax is, or the top-level help otherwise.
pub(crate) fn usage_hint(args: &[String]) -> String {
    match help_namespace_index(args).map(|index| args[index].as_str()) {
        Some(namespace) => format!("Run `rozi {namespace} --help` for usage."),
        None => "Run `rozi --help` for usage.".to_string(),
    }
}

pub(crate) fn parse_cli_args(args: Vec<String>) -> std::result::Result<ParsedCli, String> {
    if args.first().is_some_and(|arg| arg == "--resume-handoff") {
        return match &args[1..] {
            [id] => Ok(ParsedCli::ResumeHandoff(id.clone())),
            _ => Err("--resume-handoff takes one handoff id and nothing else".to_string()),
        };
    }
    if args
        .first()
        .is_some_and(|arg| arg == crate::pane::launch::RESUME_PROGRAM_FLAG)
    {
        return match &args[1..] {
            [payload] => Ok(ParsedCli::ResumeProgram(payload.clone())),
            _ => Err(format!(
                "{} takes one encoded command and nothing else",
                crate::pane::launch::RESUME_PROGRAM_FLAG
            )),
        };
    }
    if args.first().is_some_and(|arg| arg == "--skill") {
        return if args.len() == 1 {
            Ok(ParsedCli::Skill(SkillCommand::Print))
        } else {
            Err("--skill must be used without other arguments".to_string())
        };
    }
    if args.first().is_some_and(|arg| arg == "--release-notes") {
        return match &args[1..] {
            [] => Ok(ParsedCli::ReleaseNotes(None)),
            [version] => semver::Version::parse(version.strip_prefix('v').unwrap_or(version))
                .map(|version| ParsedCli::ReleaseNotes(Some(version)))
                .map_err(|_| format!("--release-notes: `{version}` is not a version")),
            _ => Err("--release-notes takes at most one version".to_string()),
        };
    }
    if args.first().is_some_and(|arg| arg == "skill") {
        return skill::parse_skill_args(&args[1..]);
    }
    // Help wins over whatever else was typed unless a namespace comes first, in which case that
    // namespace owns its help. `--advanced` is only ever read here, so it can never be silently
    // swallowed by another command.
    let help_index = args.iter().position(|arg| arg == "--help" || arg == "-h");
    let namespace_index = help_index.and_then(|help| help_namespace_index(&args[..help]));
    if help_index.is_some_and(|_| namespace_index.is_none()) {
        return Ok(ParsedCli::Help {
            advanced: args.iter().any(|arg| arg == "--advanced"),
        });
    }
    let mut cli = CliArgs::default();
    let mut socket: Option<PathBuf> = None;
    let mut socket_flag_seen = false;
    let mut iter = args.into_iter().peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--version" | "-V" => return Ok(ParsedCli::Version),
            "api" => {
                reject_peer(&cli, "api")?;
                let subcommand = require_value(
                    &mut iter,
                    "api requires a subcommand (expected `describe`, `schema`, `commands`, or `command`)",
                )?;
                return match subcommand.as_str() {
                    "describe" => {
                        reject_trailing_control_args(&mut iter, "api describe")?;
                        Ok(ParsedCli::ApiDescribe)
                    }
                    "schema" => {
                        reject_trailing_control_args(&mut iter, "api schema")?;
                        Ok(ParsedCli::ApiSchema)
                    }
                    "commands" => {
                        reject_trailing_control_args(&mut iter, "api commands")?;
                        Ok(ParsedCli::ApiCommands)
                    }
                    "command" => {
                        let id = require_value(&mut iter, "api command requires a command id")?;
                        reject_trailing_control_args(&mut iter, "api command")?;
                        Ok(ParsedCli::ApiCommand(id))
                    }
                    other => Err(format!(
                        "unknown api subcommand `{other}`; expected `describe`, `schema`, `commands`, or `command`"
                    )),
                };
            }
            "doctor" => {
                if cli
                    != (CliArgs {
                        config_path: cli.config_path.clone(),
                        ..CliArgs::default()
                    })
                    || socket_flag_seen
                {
                    return Err("doctor accepts only --config <PATH>".to_string());
                }
                let mut config_path = cli.config_path;
                while let Some(option) = iter.next() {
                    match option.as_str() {
                        "--config" => {
                            config_path =
                                Some(require_value(&mut iter, "--config requires a path")?)
                        }
                        other => return Err(format!("unexpected argument `{other}` after doctor")),
                    }
                }
                return Ok(ParsedCli::Doctor { config_path });
            }
            "pair" => {
                let (remote, config_path) = (cli.remote.take(), cli.config_path.take());
                if cli != CliArgs::default() || socket_flag_seen {
                    return Err("pair takes no launch options but --remote and --config".into());
                }
                return pair::parse(&mut iter, remote, config_path);
            }
            "--pair-serve" => {
                let also = iter.next();
                reject_trailing_control_args(&mut iter, "--pair-serve")?;
                return Ok(ParsedCli::PairServe { also });
            }
            "--pair-accept" => {
                let ticket = require_value(&mut iter, "--pair-accept requires a file")?.into();
                let keys =
                    require_value(&mut iter, "--pair-accept requires a file of keys")?.into();
                reject_trailing_control_args(&mut iter, "--pair-accept")?;
                return Ok(ParsedCli::PairAccept { ticket, keys });
            }
            "--pair-hold" => {
                let ticket = require_value(&mut iter, "--pair-hold requires a file")?.into();
                let public = require_value(&mut iter, "--pair-hold requires a key")?;
                reject_trailing_control_args(&mut iter, "--pair-hold")?;
                return Ok(ParsedCli::PairHold { ticket, public });
            }
            "install" => {
                reject_peer(&cli, "install")?;
                if iter.peek().is_some_and(|argument| argument == "--desktop") {
                    iter.next();
                    reject_trailing_control_args(&mut iter, "install --desktop")?;
                    return Ok(ParsedCli::InstallDesktop);
                }
                reject_trailing_control_args(&mut iter, "install")?;
                return Ok(ParsedCli::Install);
            }
            "update" => {
                reject_peer(&cli, "update")?;
                let command = match iter.next().as_deref() {
                    None => UpdateCommand::Apply,
                    Some("--check") => {
                        reject_trailing_control_args(&mut iter, "update --check")?;
                        UpdateCommand::Check
                    }
                    Some("--rollback") => {
                        reject_trailing_control_args(&mut iter, "update --rollback")?;
                        UpdateCommand::Rollback
                    }
                    Some(other) => {
                        return Err(format!("unexpected argument `{other}` after update"));
                    }
                };
                return Ok(ParsedCli::Update(command));
            }
            "sessions" => {
                reject_peer(&cli, "sessions")?;
                if socket_flag_seen {
                    return Err("--socket requires a control command".to_string());
                }
                if cli.here {
                    return Err("--here requires a control command".into());
                }
                return sessions::parse(&mut iter, cli);
            }
            "--here" => cli.here = true,
            "context" => {
                reject_peer(&cli, "context")?;
                return context::parse(&mut iter, cli, socket);
            }
            "worktrees" => {
                reject_peer(&cli, "worktrees")?;
                return worktrees::parse(&mut iter, &mut cli);
            }
            "ports" => {
                reject_peer(&cli, "ports")?;
                return ports::parse(&mut iter, &mut cli, socket);
            }
            "extensions" => {
                reject_peer(&cli, "extensions")?;
                return extensions::parse(&mut iter, cli);
            }
            "--server" => {
                if cli.remote.is_some() || cli.peer.is_some() {
                    return Err("--remote/--peer cannot be combined with --server".to_string());
                }
                if cli.read_only() {
                    return Err("--read-only cannot be combined with --server".to_string());
                }
                let name = match cli.attach_session.take() {
                    Some(name) => {
                        if !cli.session_flag_target {
                            return Err("--server must follow --session <NAME>".to_string());
                        }
                        name
                    }
                    None => require_value(&mut iter, "--server requires a session name")?,
                };
                reject_trailing_control_args(&mut iter, "--server")?;
                return Ok(ParsedCli::Server {
                    name,
                    fresh: false,
                    config_path: cli.config_path,
                    startup_nonce: None,
                    cwd: None,
                    resurrect: true,
                });
            }
            "--fresh-server" => {
                let Some(name) = cli.attach_session.take() else {
                    return Err("--fresh-server must follow --session <NAME>".to_string());
                };
                if !cli.session_flag_target {
                    return Err("--fresh-server must follow --session <NAME>".to_string());
                }
                if cli.remote.is_some() || cli.peer.is_some() {
                    return Err(
                        "--remote/--peer cannot be combined with --fresh-server".to_string()
                    );
                }
                if cli.read_only() {
                    return Err("--read-only cannot be combined with --fresh-server".to_string());
                }
                reject_trailing_control_args(&mut iter, "--fresh-server")?;
                return Ok(ParsedCli::Server {
                    name,
                    fresh: true,
                    config_path: cli.config_path,
                    startup_nonce: None,
                    cwd: None,
                    resurrect: true,
                });
            }
            flag @ ("--server-start" | "--fresh-server-start") => {
                reject_peer(&cli, flag)?;
                let name = require_value(&mut iter, &format!("{flag} requires a session name"))?;
                let nonce = require_value(&mut iter, &format!("{flag} requires a nonce"))?;
                if nonce.len() != 32 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(format!("{flag} requires a 32-digit hexadecimal nonce"));
                }
                let no_resurrect = iter.next_if(|arg| arg == "--no-resurrect").is_some();
                let cwd = if flag == "--fresh-server-start"
                    && iter.next_if(|arg| arg == "--cwd").is_some()
                {
                    Some(require_value(&mut iter, "--cwd requires a directory")?)
                } else {
                    None
                };
                reject_trailing_control_args(&mut iter, flag)?;
                return Ok(ParsedCli::Server {
                    name,
                    fresh: flag == "--fresh-server-start",
                    config_path: cli.config_path,
                    startup_nonce: Some(nonce),
                    cwd,
                    resurrect: !no_resurrect,
                });
            }
            "--print-environment" => {
                reject_peer(&cli, "--print-environment")?;
                let nonce = require_value(&mut iter, "--print-environment requires a nonce")?;
                reject_trailing_control_args(&mut iter, "--print-environment")?;
                return Ok(ParsedCli::PrintEnvironment { nonce });
            }
            "--remote-serve" => {
                reject_peer(&cli, "--remote-serve")?;
                let name = require_value(&mut iter, "--remote-serve requires a session name")?;
                reject_trailing_control_args(&mut iter, "--remote-serve")?;
                return Ok(ParsedCli::RemoteServe {
                    name,
                    autostart: true,
                });
            }
            "--remote-call" => {
                reject_peer(&cli, "--remote-call")?;
                let name = require_value(&mut iter, "--remote-call requires a session name")?;
                reject_trailing_control_args(&mut iter, "--remote-call")?;
                return Ok(ParsedCli::RemoteCall { name });
            }
            "--remote-control" => {
                reject_peer(&cli, "--remote-control")?;
                let name = require_value(&mut iter, "--remote-control requires a session name")?;
                reject_trailing_control_args(&mut iter, "--remote-control")?;
                return Ok(ParsedCli::RemoteControl { name });
            }
            "--remote-peer-bridge" => {
                reject_peer(&cli, "--remote-peer-bridge")?;
                let peer =
                    require_value(&mut iter, "--remote-peer-bridge requires a peer identity")?;
                reject_trailing_control_args(&mut iter, "--remote-peer-bridge")?;
                return Ok(ParsedCli::RemotePeerBridge { peer });
            }
            "--remote-worktrees" => {
                reject_peer(&cli, "--remote-worktrees")?;
                reject_trailing_control_args(&mut iter, "--remote-worktrees")?;
                return Ok(ParsedCli::RemoteWorktrees);
            }
            "--remote-read-file" => {
                reject_peer(&cli, "--remote-read-file")?;
                reject_trailing_control_args(&mut iter, "--remote-read-file")?;
                return Ok(ParsedCli::RemoteReadFile);
            }
            "--remote-serve-existing" => {
                reject_peer(&cli, "--remote-serve-existing")?;
                let name =
                    require_value(&mut iter, "--remote-serve-existing requires a session name")?;
                reject_trailing_control_args(&mut iter, "--remote-serve-existing")?;
                return Ok(ParsedCli::RemoteServe {
                    name,
                    autostart: false,
                });
            }
            _ if take_launch_option(&arg, &mut iter, &mut cli)? => {}
            "--peer" => {
                let peer = require_value(&mut iter, "--peer requires a peer identity")?;
                if !session::remote::valid_peer_identity(&peer) {
                    return Err(format!("invalid peer identity `{peer}`"));
                }
                if cli.peer.replace(peer).is_some() {
                    return Err("--peer specified more than once".to_string());
                }
            }
            "--session" => {
                let name = require_value(&mut iter, "--session requires a session name")?;
                if cli.attach_session.is_some() {
                    return Err("session target specified more than once".to_string());
                }
                cli.attach_session = Some(name);
                cli.session_flag_target = true;
            }
            "--profile" | "--cwd" => return Err(sessions::new_only(&arg)),
            "--take-control" | "--follow" => return Err(sessions::attach_only(&arg)),
            // `sessions attach` and `sessions new` read the rest of the line themselves, so the
            // command here is still the bare target's.
            "--read-only" => cli.session_command = SessionCommand::Dwim { read_only: true },
            "--socket" => {
                socket_flag_seen = true;
                let path = require_value(&mut iter, "--socket requires a path")?;
                if socket.replace(PathBuf::from(path)).is_some() {
                    return Err("--socket specified more than once".to_string());
                }
            }
            "agents" => {
                let args = iter.collect::<Vec<_>>();
                if agents::wants_help(&args) {
                    return Ok(ParsedCli::AgentsHelp);
                }
                if args.first().is_some_and(|arg| arg == "launch") {
                    let (agent, command, output_format) =
                        parse_agent_launch(&mut cli, args.into_iter().skip(1))?;
                    return Ok(ParsedCli::AgentLaunch {
                        control: ControlCli {
                            config_path: cli.config_path.clone(),
                            endpoint: control_endpoint(&cli, socket, &command)?,
                            request: control_request(command),
                            output_format,
                            output: None,
                        },
                        agent,
                    });
                }
                let agents::ParsedAgents {
                    mut command,
                    format: output_format,
                    await_ms,
                    require_reply,
                    attachments,
                } = agents::parse_agents(args, &mut cli)?;
                if let Some(target) = command.agent_target_mut()
                    && matches!(target, control::AgentTarget::Handle(name) if name == "self")
                {
                    cli.target_self = true;
                    *target = control::AgentTarget::Pane(0);
                }
                let endpoint = control_endpoint(&cli, socket, &command)?;
                let request = control_request(command);
                let command = &request.command;
                if matches!(
                    endpoint,
                    ControlEndpoint::Session(_)
                        | ControlEndpoint::Remote { .. }
                        | ControlEndpoint::Peer { .. }
                ) && matches!(
                    command,
                    control::ControlCommand::AgentReport { target: None, .. }
                        | control::ControlCommand::AgentRelease { target: None, .. }
                        | control::ControlCommand::AgentSession { target: None, .. }
                ) {
                    return Err(
                        "agents report/release with --session requires --target; inherited ROZI_PANE belongs to a different namespace"
                            .to_string(),
                    );
                }
                let control = ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint,
                    request,
                    output_format,
                    output: None,
                };
                return Ok(
                    if await_ms.is_some() || require_reply || !attachments.is_empty() {
                        ParsedCli::AgentAnswer(
                            control,
                            crate::cli::control::AnswerOptions {
                                ask_then_await_ms: await_ms,
                                require_reply,
                                attachments: attachments.into_iter().map(PathBuf::from).collect(),
                            },
                        )
                    } else {
                        ParsedCli::Control(control)
                    },
                );
            }
            "record" => {
                let args = iter.collect::<Vec<_>>();
                if record::wants_help(&args) {
                    return Ok(ParsedCli::RecordHelp);
                }
                return match record::parse(args, &mut cli)? {
                    record::RecordArgs::Offline(command) => {
                        if cli.attach_session.is_some()
                            || cli.remote.is_some()
                            || cli.peer.is_some()
                            || socket.is_some()
                        {
                            return Err(
                                "record export and play read a file here; they take no session"
                                    .to_string(),
                            );
                        }
                        Ok(ParsedCli::Record(command))
                    }
                    record::RecordArgs::Control {
                        command,
                        output_format,
                        foreground,
                    } => {
                        let endpoint = control_endpoint(&cli, socket, &command)?;
                        if !endpoint.is_session() {
                            record::check_ui_endpoint(foreground)?;
                        }
                        Ok(ParsedCli::Record(record::control_cli(
                            endpoint,
                            command,
                            output_format,
                            foreground,
                        )))
                    }
                };
            }
            "list-panes" => {
                let (attached, rest) = parse_list_scope(iter.collect())?;
                let output_format = parse_output_format(&mut rest.into_iter(), "list-panes")?;
                let command = if attached {
                    control::ControlCommand::ListAttachedPanes
                } else {
                    control::ControlCommand::ListPanes
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format,
                    output: None,
                }));
            }
            // Keep a bare `rozi linked` available to a session or profile named linked.
            "layout" | "pane" | "linked"
                if arg != "linked" || iter.peek().is_some_and(|next| !next.starts_with('-')) =>
            {
                let (command, output_format) = match arg.as_str() {
                    "layout" => layout::parse_layout_args(&mut iter)?,
                    "linked" => layout::parse_linked_args(&mut iter)?,
                    _ => layout::parse_pane_args(&mut iter, &mut cli)?,
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format,
                    output: None,
                }));
            }
            "metrics" => {
                let output_format = parse_output_format(&mut iter, "metrics")?;
                let command = control::ControlCommand::Metrics;
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format,
                    output: None,
                }));
            }
            "focus" => {
                let target = iter
                    .next()
                    .ok_or_else(|| "focus requires a pane id".to_string())?
                    .parse()
                    .map_err(|_| "focus requires a numeric pane id".to_string())?;
                reject_trailing_control_args(&mut iter, "focus")?;
                let command = control::ControlCommand::Focus { target };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: None,
                    output: None,
                }));
            }
            "send-text" => {
                let mut target = None;
                let mut text = None;
                let mut wait = PaneWaitArgs::default();
                let mut reply = SendReplyArgs::default();
                while let Some(next) = iter.next() {
                    if text.is_none() && next == "--" {
                        text = iter.next();
                        continue;
                    }
                    if wait.take(&next, &mut iter, "send-text")?
                        || reply.take(&next, &mut iter, "send-text")?
                    {
                        continue;
                    }
                    match next.as_str() {
                        "--target" => target = Some(parse_target(&mut iter, &mut cli)?),
                        _ if text.is_none() => text = Some(next),
                        other => {
                            return Err(format!("unexpected argument `{other}` after send-text"));
                        }
                    }
                }
                let text = text.ok_or_else(|| "send-text requires literal text".to_string())?;
                let wait = wait.finish()?;
                reply.check(wait.as_ref())?;
                let command = control::ControlCommand::SendText {
                    target,
                    text,
                    wait,
                    capture: reply.capture,
                    scale: reply.scale,
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: reply.output_format,
                    output: reply.output,
                }));
            }
            "send-keys" => {
                let mut literal = false;
                let mut target = None;
                let mut keys = Vec::new();
                let mut passthrough = false;
                let mut wait = PaneWaitArgs::default();
                let mut reply = SendReplyArgs::default();
                while let Some(arg) = iter.next() {
                    if !passthrough {
                        if arg == "--" {
                            passthrough = true;
                            continue;
                        }
                        if arg == "-l" || arg == "--literal" {
                            literal = true;
                            continue;
                        }
                        if arg == "--target" && keys.is_empty() {
                            target = Some(parse_target(&mut iter, &mut cli)?);
                            continue;
                        }
                        if wait.take(&arg, &mut iter, "send-keys")?
                            || reply.take(&arg, &mut iter, "send-keys")?
                        {
                            continue;
                        }
                        if arg.starts_with('-') && keys.is_empty() && arg != "-" {
                            return Err(format!("unexpected send-keys flag `{arg}`"));
                        }
                    }
                    keys.push(arg);
                }
                if keys.is_empty() {
                    return Err("send-keys requires at least one key or text argument".to_string());
                }
                let wait = wait.finish()?;
                reply.check(wait.as_ref())?;
                let command = control::ControlCommand::SendKeys {
                    target,
                    keys,
                    literal,
                    wait,
                    capture: reply.capture,
                    scale: reply.scale,
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: reply.output_format,
                    output: reply.output,
                }));
            }
            "send-mouse" => {
                let mut target = None;
                let mut gesture: Option<String> = None;
                let mut coords: Vec<u16> = Vec::new();
                let mut button: Option<control::MouseButton> = None;
                let mut count: Option<u16> = None;
                let mut modifiers: Option<control::MouseModifiers> = None;
                let mut wait = PaneWaitArgs::default();
                let mut reply = SendReplyArgs::default();
                while let Some(arg) = iter.next() {
                    if arg == "--target" {
                        if target.is_some() {
                            return Err("send-mouse --target specified more than once".to_string());
                        }
                        target = Some(parse_target(&mut iter, &mut cli)?);
                        continue;
                    }
                    if wait.take(&arg, &mut iter, "send-mouse")?
                        || reply.take(&arg, &mut iter, "send-mouse")?
                    {
                        continue;
                    }
                    match arg.as_str() {
                        "--button" => {
                            let value = require_value(
                                &mut iter,
                                "--button requires left, middle, or right",
                            )?;
                            if button
                                .replace(control::MouseButton::parse_cli(&value)?)
                                .is_some()
                            {
                                return Err(
                                    "send-mouse --button specified more than once".to_string()
                                );
                            }
                        }
                        "--count" => {
                            let value = require_value(
                                &mut iter,
                                "--count requires a positive integer (1..=100)",
                            )?;
                            let parsed = value.parse::<u16>().map_err(|_| {
                                format!(
                                    "--count must be an integer between 1 and {}, got `{value}`",
                                    control::MAX_MOUSE_COUNT
                                )
                            })?;
                            if count.replace(parsed).is_some() {
                                return Err(
                                    "send-mouse --count specified more than once".to_string()
                                );
                            }
                        }
                        "--modifiers" => {
                            let value = require_value(
                                &mut iter,
                                "--modifiers requires ctrl, alt, and/or shift",
                            )?;
                            if modifiers
                                .replace(control::MouseModifiers::parse_cli(&value)?)
                                .is_some()
                            {
                                return Err(
                                    "send-mouse --modifiers specified more than once".to_string()
                                );
                            }
                        }
                        other if other.starts_with('-') => {
                            return Err(format!("unexpected send-mouse flag `{other}`"));
                        }
                        _ => {
                            if gesture.is_none() {
                                gesture = Some(arg);
                            } else {
                                let coord = arg.parse::<u16>().map_err(|_| {
                                    format!(
                                        "send-mouse coordinates must be non-negative integers, got `{arg}`"
                                    )
                                })?;
                                coords.push(coord);
                            }
                        }
                    }
                }
                let Some(gesture) = gesture else {
                    return Err(
                        "send-mouse requires a gesture: click, scroll-up, scroll-down, move, or drag"
                            .to_string(),
                    );
                };
                let modifiers = modifiers.unwrap_or_default();
                let action = match gesture.as_str() {
                    "click" => {
                        let [x, y] = coords.as_slice() else {
                            return Err("send-mouse click requires X Y coordinates".to_string());
                        };
                        control::MouseAction::Click {
                            position: control::MousePoint { x: *x, y: *y },
                            button: button.unwrap_or_default(),
                            count: count.unwrap_or(1),
                            modifiers,
                        }
                    }
                    "scroll-up" | "scroll-down" => {
                        if button.is_some() {
                            return Err(format!("send-mouse {gesture} does not accept --button"));
                        }
                        let [x, y] = coords.as_slice() else {
                            return Err(format!("send-mouse {gesture} requires X Y coordinates"));
                        };
                        control::MouseAction::Scroll {
                            position: control::MousePoint { x: *x, y: *y },
                            direction: if gesture == "scroll-up" {
                                control::MouseScrollDirection::Up
                            } else {
                                control::MouseScrollDirection::Down
                            },
                            count: count.unwrap_or(1),
                            modifiers,
                        }
                    }
                    "move" => {
                        if button.is_some() {
                            return Err("send-mouse move does not accept --button".to_string());
                        }
                        if count.is_some() {
                            return Err("send-mouse move does not accept --count".to_string());
                        }
                        let [x, y] = coords.as_slice() else {
                            return Err("send-mouse move requires X Y coordinates".to_string());
                        };
                        control::MouseAction::Move {
                            position: control::MousePoint { x: *x, y: *y },
                            modifiers,
                        }
                    }
                    "drag" => {
                        if count.is_some() {
                            return Err("send-mouse drag does not accept --count".to_string());
                        }
                        let [x1, y1, x2, y2] = coords.as_slice() else {
                            return Err(
                                "send-mouse drag requires X1 Y1 X2 Y2 coordinates".to_string()
                            );
                        };
                        control::MouseAction::Drag {
                            from: control::MousePoint { x: *x1, y: *y1 },
                            to: control::MousePoint { x: *x2, y: *y2 },
                            button: button.unwrap_or_default(),
                            modifiers,
                        }
                    }
                    other => {
                        return Err(format!(
                            "unknown send-mouse gesture `{other}` (expected click, scroll-up, scroll-down, move, or drag)"
                        ));
                    }
                };
                action.validate()?;
                let wait = wait.finish()?;
                reply.check(wait.as_ref())?;
                let command = control::ControlCommand::SendMouse {
                    target,
                    action,
                    wait,
                    capture: reply.capture,
                    scale: reply.scale,
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: reply.output_format,
                    output: reply.output,
                }));
            }
            "notify" => {
                let mut message = None;
                let mut title = None;
                let mut level = control::NotifyLevel::default();
                let mut passthrough = false;
                while let Some(arg) = iter.next() {
                    match arg.as_str() {
                        "--" if !passthrough => passthrough = true,
                        "--title" if !passthrough => {
                            title = Some(require_value(&mut iter, "--title requires text")?);
                        }
                        "--level" if !passthrough => {
                            let value = require_value(&mut iter, "--level requires a value")?;
                            level = control::NotifyLevel::parse_cli(&value)?;
                        }
                        other if !passthrough && other.starts_with('-') && other != "-" => {
                            return Err(format!("unexpected notify flag `{other}`"));
                        }
                        _ if message.is_none() => message = Some(arg),
                        _ => return Err(format!("unexpected argument `{arg}` after notify")),
                    }
                }
                let Some(message) = message else {
                    return Err("notify requires a message".to_string());
                };
                let command = control::ControlCommand::Notify {
                    message,
                    title,
                    level,
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: None,
                    output: None,
                }));
            }
            verb @ ("show-command" | "hide-command") => {
                // The one argument is taken as given, whatever it starts with: a manifest command
                // ID may begin with `-`, and these commands have no flags it could be mistaken for.
                // A leading `--` is a separator only when an ID follows it; otherwise it is the ID.
                let mut rest: Vec<String> = iter.by_ref().collect();
                if rest.len() > 1 && rest.first().is_some_and(|arg| arg == "--") {
                    rest.remove(0);
                }
                let mut rest = rest.into_iter();
                let command = match (rest.next(), rest.next()) {
                    (Some(command), None) => command,
                    (None, _) => return Err(format!("{verb} requires a command id")),
                    (Some(_), Some(arg)) => {
                        return Err(format!("unexpected argument `{arg}` after {verb}"));
                    }
                };
                let command = control::ControlCommand::CommandVisibility {
                    command,
                    visible: verb == "show-command",
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: None,
                    output: None,
                }));
            }
            "status" => {
                // A script driving a session it is not running inside has no `ROZI_PANE` and no
                // focused pane to fall back to, so `--target` is the only way it can name a pane.
                // It is accepted on either side of the value, since `status working --target 3`
                // and `status --target 3 working` both read naturally.
                let mut target = None;
                let mut value = None;
                let mut reason = None;
                let mut clear = false;
                while let Some(arg) = iter.next() {
                    match arg.as_str() {
                        "--target" => {
                            if target.replace(parse_target(&mut iter, &mut cli)?).is_some() {
                                return Err("status --target specified more than once".to_string());
                            }
                        }
                        "--clear" => clear = true,
                        "--reason" => {
                            if reason
                                .replace(require_value(&mut iter, "--reason requires text")?)
                                .is_some()
                            {
                                return Err("status --reason specified more than once".to_string());
                            }
                        }
                        other if other.starts_with('-') && other != "-" => {
                            return Err(format!("unexpected status flag `{other}`"));
                        }
                        _ if value.is_none() => value = Some(arg),
                        _ => return Err(format!("unexpected argument `{arg}` after status")),
                    }
                }
                if clear && value.is_some() {
                    return Err("status takes a value or --clear, not both".to_string());
                }
                if clear && reason.is_some() {
                    return Err("status --clear takes no --reason".to_string());
                }
                if !clear && value.is_none() {
                    return Err("status requires a value or --clear".to_string());
                }
                let command = control::ControlCommand::SetStatus {
                    target,
                    status: value,
                    reason,
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: None,
                    output: None,
                }));
            }
            "publish" => {
                let mut kind = crate::session::protocol::PublisherKind::default();
                let mut name = None;
                while let Some(arg) = iter.next() {
                    let (flag, inline) = match arg.split_once('=') {
                        Some((flag, value)) => (flag.to_string(), Some(value.to_string())),
                        None => (arg.clone(), None),
                    };
                    match flag.as_str() {
                        "--kind" | "--name" => {
                            let value = inline
                                .or_else(|| iter.next())
                                .ok_or_else(|| format!("{flag} requires a value"))?;
                            if flag == "--kind" {
                                kind = crate::session::protocol::PublisherKind::parse(&value)
                                    .ok_or_else(|| {
                                        format!(
                                            "unknown publish kind `{value}`; expected `agent` or `activity`"
                                        )
                                    })?;
                            } else {
                                name = Some(value);
                            }
                        }
                        _ => return Err(format!("unexpected argument `{arg}` after publish")),
                    }
                }
                let command = control::ControlCommand::Publish { kind, name };
                // A publisher speaks for the pane it runs in, and reaches that pane's UI or session
                // on its own; naming another session would publish into a pane it is not in.
                if cli.here
                    || cli.attach_session.is_some()
                    || cli.remote.is_some()
                    || cli.peer.is_some()
                {
                    return Err(
                        "publish runs inside the pane it publishes for and finds its UI or session itself; drop --here, --session, --remote, and --peer"
                            .to_string(),
                    );
                }
                return Ok(ParsedCli::Publish(PublishCli {
                    socket: ui_stream_socket(&cli, socket, &command)?,
                    command,
                }));
            }
            group @ ("sidebar" | "menu") => {
                let Some(verb) = iter.next() else {
                    return Err(format!("{group} requires a subcommand: publish"));
                };
                if verb != "publish" {
                    return Err(format!(
                        "unknown {group} subcommand `{verb}`; expected `publish`"
                    ));
                }
                let target_flag = if group == "menu" { "--menu" } else { "--tab" };
                let mut target = None;
                let mut name = None;
                while let Some(arg) = iter.next() {
                    let (flag, inline) = match arg.split_once('=') {
                        Some((flag, value)) => (flag.to_string(), Some(value.to_string())),
                        None => (arg.clone(), None),
                    };
                    match flag.as_str() {
                        "--name" | "--tab" | "--menu"
                            if flag == "--name" || flag == target_flag =>
                        {
                            let value = inline
                                .or_else(|| iter.next())
                                .ok_or_else(|| format!("{flag} requires a value"))?;
                            if flag == "--name" {
                                name = Some(value);
                            } else {
                                target = Some(value);
                            }
                        }
                        _ => {
                            return Err(format!(
                                "unexpected argument `{arg}` after {group} publish"
                            ));
                        }
                    }
                }
                let target =
                    target.ok_or_else(|| format!("{group} publish requires {target_flag}"))?;
                let command = if group == "menu" {
                    control::ControlCommand::MenuPublish { menu: target, name }
                } else {
                    control::ControlCommand::SidebarPublish { tab: target, name }
                };
                return Ok(ParsedCli::Publish(PublishCli {
                    socket: ui_stream_socket(&cli, socket, &command)?,
                    command,
                }));
            }
            "subscribe" => {
                let mut events = Vec::new();
                let mut snapshot = false;
                let mut after = None;
                let mut passthrough = false;
                while let Some(arg) = iter.next() {
                    if arg == "--" && !passthrough {
                        passthrough = true;
                    } else if !passthrough && arg == "--snapshot" {
                        snapshot = true;
                    } else if !passthrough && arg == "--after" {
                        let val = iter.next().ok_or_else(|| {
                            "--after requires an INSTANCE:SEQ argument".to_string()
                        })?;
                        after = Some(val);
                    } else if let Some(val) = arg.strip_prefix("--after=").filter(|_| !passthrough)
                    {
                        after = Some(val.to_string());
                    } else if !passthrough && arg.starts_with('-') {
                        return Err(format!("unexpected subscribe flag `{arg}`"));
                    } else {
                        events.push(arg);
                    }
                }
                if snapshot && after.is_some() {
                    return Err("--snapshot and --after cannot be combined".to_string());
                }
                let command = control::ControlCommand::Subscribe {
                    events: events.clone(),
                    snapshot,
                    after: after.clone(),
                };
                let endpoint = control_endpoint(&cli, socket, &command)?;
                let endpoint = own_session_endpoint(
                    endpoint,
                    &mut control_request(command),
                    std::env::var_os("ROZI_SOCKET").is_some_and(|value| !value.is_empty()),
                );
                if !endpoint.is_session() && (snapshot || after.is_some()) {
                    return Err(
                        "--snapshot and --after require a session endpoint (--session)".to_string(),
                    );
                }
                return Ok(ParsedCli::Subscribe(SubscribeCli {
                    endpoint,
                    events,
                    snapshot,
                    after,
                }));
            }
            "prompt" => {
                let mut title = None;
                let mut placeholder = None;
                let mut value = None;
                let mut masked = false;
                let mut json = false;
                while let Some(arg) = iter.next() {
                    let mut text = |flag: &str| {
                        iter.next()
                            .ok_or_else(|| format!("{flag} requires a value"))
                    };
                    match arg.as_str() {
                        "--title" | "-t" => title = Some(text("--title")?),
                        "--placeholder" | "-p" => placeholder = Some(text("--placeholder")?),
                        "--value" => value = Some(text("--value")?),
                        "--masked" => masked = true,
                        "--json" => json = true,
                        _ => return Err(format!("unexpected argument `{arg}` after prompt")),
                    }
                }
                let title = title.ok_or_else(|| "prompt requires --title".to_string())?;
                let command = control::ControlCommand::Prompt {
                    title: title.clone(),
                    placeholder: placeholder.clone(),
                    value: value.clone(),
                    masked,
                };
                return Ok(ParsedCli::Prompt(PromptCli {
                    socket: ui_stream_socket(&cli, socket, &command)?,
                    title,
                    placeholder,
                    value,
                    masked,
                    json,
                }));
            }
            "pick" => {
                let mut title = None;
                let mut placeholder = None;
                let mut json = false;
                let mut passthrough = false;
                while let Some(arg) = iter.next() {
                    match arg.as_str() {
                        "--" if !passthrough => passthrough = true,
                        "--json" if !passthrough => json = true,
                        "--title" | "-t" if !passthrough => {
                            title = Some(
                                iter.next()
                                    .ok_or_else(|| "--title requires a title".to_string())?,
                            );
                        }
                        other if !passthrough && other.starts_with("--title=") => {
                            title = Some(other.trim_start_matches("--title=").to_string());
                        }
                        "--placeholder" | "-p" if !passthrough => {
                            placeholder = Some(iter.next().ok_or_else(|| {
                                "--placeholder requires a placeholder".to_string()
                            })?);
                        }
                        other if !passthrough && other.starts_with("--placeholder=") => {
                            placeholder =
                                Some(other.trim_start_matches("--placeholder=").to_string());
                        }
                        other if !passthrough && other.starts_with('-') && other != "-" => {
                            return Err(format!("unexpected pick flag `{other}`"));
                        }
                        _ => {
                            return Err(format!("unexpected argument `{arg}` after pick"));
                        }
                    }
                }
                return Ok(ParsedCli::Pick(PickCli {
                    socket: ui_stream_socket(
                        &cli,
                        socket,
                        &control::ControlCommand::Pick {
                            title: title.clone(),
                            placeholder: placeholder.clone(),
                            empty: None,
                            width: None,
                            actions: Vec::new(),
                            tabs: Vec::new(),
                            tab: None,
                            report_query: false,
                            preview: false,
                            multi: false,
                        },
                    )?,
                    title,
                    placeholder,
                    json,
                }));
            }
            "split" => {
                let (command, output_format) = parse_new_pane(iter.by_ref(), "split", &mut cli)?;
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format,
                    output: None,
                }));
            }
            "run-action" => {
                let action = require_value(&mut iter, "run-action requires an action id")?;
                reject_trailing_control_args(&mut iter, "run-action")?;
                let command = control::ControlCommand::RunAction { action };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: None,
                    output: None,
                }));
            }
            "invoke" => {
                let (command, output_format) = parse_invoke(&mut iter)?;
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format,
                    output: None,
                }));
            }
            "actions" => {
                let verb =
                    require_value(&mut iter, "actions requires a subcommand (expected `list`)")?;
                if verb != "list" {
                    return Err(format!(
                        "unknown actions subcommand `{verb}`; expected `list`"
                    ));
                }
                let rest: Vec<String> = iter.by_ref().collect();
                let output_format = if rest == ["--json"] {
                    Some(ListFormat::Json)
                } else {
                    parse_output_format(&mut rest.into_iter(), "actions list")?
                };
                let command = control::ControlCommand::ActionsList;
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format,
                    output: None,
                }));
            }
            "invocation" => {
                let verb = require_value(
                    &mut iter,
                    "invocation requires a subcommand (expected `list` or `cancel`)",
                )?;
                let mut output_format = None;
                let command = match verb.as_str() {
                    "list" => {
                        output_format = parse_output_format(&mut iter, "invocation list")?;
                        control::ControlCommand::InvocationList
                    }
                    "cancel" => {
                        let invocation_id = require_value(
                            &mut iter,
                            "invocation cancel requires an invocation id",
                        )?;
                        reject_trailing_control_args(&mut iter, "invocation cancel")?;
                        control::ControlCommand::InvocationCancel { invocation_id }
                    }
                    other => {
                        return Err(format!(
                            "unknown invocation subcommand `{other}`; expected `list` or `cancel`"
                        ));
                    }
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format,
                    output: None,
                }));
            }
            "capture-pane" => {
                let mut target = None;
                let mut scrollback = None;
                let mut output_format = None;
                let mut render = control::CaptureRender::Text;
                let mut output = None;
                let mut scale = None;
                let mut wait = PaneWaitArgs::default();
                let mut image_pixels = false;
                while let Some(next) = iter.next() {
                    if wait.take(&next, &mut iter, "capture-pane")? {
                        continue;
                    }
                    match next.as_str() {
                        "--target" => target = Some(parse_target(&mut iter, &mut cli)?),
                        "--scale" => scale = Some(parse_capture_scale(&mut iter)?),
                        "--image-pixels" => image_pixels = true,
                        "--render" => {
                            let value = require_value(
                                &mut iter,
                                "--render requires text, ansi, png, or spans",
                            )?;
                            render = control::CaptureRender::parse_cli(&value)?;
                        }
                        "--output" => {
                            let value = require_value(&mut iter, "--output requires a file path")?;
                            output = Some(PathBuf::from(value));
                        }
                        "--scrollback" => {
                            let value = iter.next().ok_or_else(|| {
                                "--scrollback requires a line count or `full`".to_string()
                            })?;
                            scrollback = Some(control::CaptureScrollback::parse_cli(&value)?);
                        }
                        "--last-output" => {
                            scrollback = Some(control::CaptureScrollback::Named(
                                control::CaptureScrollbackNamed::LastOutput,
                            ));
                        }
                        "--format" => {
                            let value = require_value(&mut iter, "--format requires text or json")?;
                            if output_format
                                .replace(parse_list_format(&value, "capture-pane")?)
                                .is_some()
                            {
                                return Err(
                                    "capture-pane --format specified more than once".to_string()
                                );
                            }
                        }
                        other => {
                            return Err(format!(
                                "unexpected argument `{other}` after capture-pane"
                            ));
                        }
                    }
                }
                if output.is_some() && output_format.is_some() {
                    return Err(
                        "capture-pane --output writes the capture itself; drop --format"
                            .to_string(),
                    );
                }
                require_png_for_scale(render, scale)?;
                let wait = wait.finish()?;
                require_spans_for_image_pixels(render, image_pixels)?;
                let command = control::ControlCommand::CapturePane {
                    target,
                    scrollback,
                    render,
                    scale,
                    wait,
                    image_pixels,
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format,
                    output,
                }));
            }
            "capture-ui" => {
                let mut output_format = None;
                let mut render = control::CaptureRender::Text;
                let mut output = None;
                let mut scale = None;
                let mut image_pixels = false;
                while let Some(next) = iter.next() {
                    match next.as_str() {
                        "--scale" => scale = Some(parse_capture_scale(&mut iter)?),
                        "--image-pixels" => image_pixels = true,
                        "--render" => {
                            let value = require_value(
                                &mut iter,
                                "--render requires text, ansi, png, or spans",
                            )?;
                            render = control::CaptureRender::parse_cli(&value)?;
                        }
                        "--output" => {
                            let value = require_value(&mut iter, "--output requires a file path")?;
                            output = Some(PathBuf::from(value));
                        }
                        "--format" => {
                            let value = require_value(&mut iter, "--format requires text or json")?;
                            if output_format
                                .replace(parse_list_format(&value, "capture-ui")?)
                                .is_some()
                            {
                                return Err(
                                    "capture-ui --format specified more than once".to_string()
                                );
                            }
                        }
                        other => {
                            return Err(format!("unexpected argument `{other}` after capture-ui"));
                        }
                    }
                }
                if output.is_some() && output_format.is_some() {
                    return Err(
                        "capture-ui --output writes the capture itself; drop --format".to_string(),
                    );
                }
                require_png_for_scale(render, scale)?;
                require_spans_for_image_pixels(render, image_pixels)?;
                let command = control::ControlCommand::CaptureUi {
                    render,
                    scale,
                    image_pixels,
                };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format,
                    output,
                }));
            }
            "switch-workspace" => {
                let index = iter
                    .next()
                    .ok_or_else(|| "switch-workspace requires a workspace number".to_string())?
                    .parse()
                    .map_err(|_| {
                        "switch-workspace requires a numeric workspace number".to_string()
                    })?;
                reject_trailing_control_args(&mut iter, "switch-workspace")?;
                let command = control::ControlCommand::SwitchWorkspace { index };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: None,
                    output: None,
                }));
            }
            "move-to-workspace" => {
                let index = iter
                    .next()
                    .ok_or_else(|| "move-to-workspace requires a workspace number".to_string())?
                    .parse()
                    .map_err(|_| {
                        "move-to-workspace requires a numeric workspace number".to_string()
                    })?;
                reject_trailing_control_args(&mut iter, "move-to-workspace")?;
                let command = control::ControlCommand::MoveToWorkspace { index };
                return Ok(ParsedCli::Control(ControlCli {
                    config_path: cli.config_path.clone(),
                    endpoint: control_endpoint(&cli, socket, &command)?,
                    request: control_request(command),
                    output_format: None,
                    output: None,
                }));
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag `{other}`"));
            }
            name => {
                if socket_flag_seen {
                    return Err(format!(
                        "--socket requires a control command before `{name}`"
                    ));
                }
                if cli.attach_session.is_some() {
                    return Err(format!("unexpected argument `{name}`"));
                }
                cli.attach_session = Some(name.to_string());
            }
        }
    }
    if socket_flag_seen {
        return Err("--socket requires a control command".to_string());
    }
    if cli.read_only() && cli.attach_session.is_none() {
        return Err("--read-only requires a target or --session".to_string());
    }
    if cli.here {
        return Err("--here requires a control command".into());
    }
    if cli.peer.is_some() {
        return Err("--peer requires --session <NAME> and a control command".into());
    }
    Ok(ParsedCli::Run(cli))
}

/// Reject `--peer` on command namespaces that do not route through a peer, so a flag before a
/// subcommand like `rozi --peer workstation sessions kill dev` can never silently run locally.
fn reject_peer(cli: &CliArgs, command: &str) -> std::result::Result<(), String> {
    if cli.peer.is_some() {
        return Err(format!(
            "--peer does not apply to `{command}`; use --remote <HOST> or a control command with --session <NAME>"
        ));
    }
    Ok(())
}

/// Read `arg` if it is an option that qualifies any launch, wherever it appears: before the
/// command, or after a `sessions attach` or `sessions new` target. `Ok(false)` leaves it alone.
fn take_launch_option(
    arg: &str,
    iter: &mut std::iter::Peekable<std::vec::IntoIter<String>>,
    cli: &mut CliArgs,
) -> std::result::Result<bool, String> {
    match arg {
        "--remote" => {
            // Host is optional when `[remote] default_host` is set (resolved in app::run).
            let target = match iter.peek().map(|s| s.as_str()) {
                Some(next)
                    if !next.starts_with('-')
                        && !matches!(next, "sessions" | "worktrees" | "pair") =>
                {
                    let target = iter.next().expect("peeked");
                    session::remote::parse_remote_target(&target)?;
                    target
                }
                _ => String::new(),
            };
            if cli.remote.replace(target).is_some() {
                return Err("--remote specified more than once".to_string());
            }
        }
        "--config" => {
            let path = require_value(iter, "--config requires a path")?;
            if cli.config_path.replace(path).is_some() {
                return Err("--config specified more than once".to_string());
            }
        }
        "--pick" => cli.pick = true,
        _ => return Ok(false),
    }
    Ok(true)
}

/// Take the value that must follow a name-taking flag or verb, rejecting a flag-shaped one.
///
/// The pane id after a `--target` flag, shared by every control command that accepts one.
pub(super) fn parse_target(
    iter: &mut impl Iterator<Item = String>,
    cli: &mut CliArgs,
) -> std::result::Result<crate::pane::id::PaneId, String> {
    let value = require_value(iter, "--target requires a pane id")?;
    if cli.target_self {
        return Err("--target specified more than once".into());
    }
    if value == "self" {
        // The endpoint, never a magic pane number on the wire, identifies this selector.
        cli.target_self = true;
        return Ok(0);
    }
    value
        .parse()
        .map_err(|_| "--target requires a numeric pane id".to_string())
}

/// `--scale`: how many times larger than 1 a PNG capture is drawn.
fn parse_capture_scale(iter: &mut impl Iterator<Item = String>) -> Result<u8, String> {
    let max = control::MAX_CAPTURE_SCALE;
    let message = || format!("--scale requires a number from 1 to {max}");
    let value = require_value(iter, &message())?;
    value
        .parse::<u8>()
        .ok()
        .filter(|scale| (1..=max).contains(scale))
        .ok_or_else(message)
}

/// Refuse `--scale` for a text or ANSI capture, which has no pixels to scale.
fn require_png_for_scale(render: control::CaptureRender, scale: Option<u8>) -> Result<(), String> {
    if scale.is_some() && render != control::CaptureRender::Png {
        return Err("--scale applies to --render png".to_string());
    }
    Ok(())
}

/// Parse the duration for a CLI flag, reporting which flag rejected the value.
pub(super) fn parse_duration_ms(value: &str, flag: &str) -> Result<u64, String> {
    crate::recording::units::parse_duration_ms(value.strip_prefix('+').unwrap_or(value))
        .map_err(|_| format!("{flag} requires a duration such as 30s, 6h, or 1h30m"))
}

/// `--wait-for`, `--settle`, and `--timeout`, which `capture-pane`, `send-text`, and `send-keys`
/// read the same way.
#[derive(Default)]
struct PaneWaitArgs {
    text: Option<String>,
    settle_ms: Option<u64>,
    timeout_ms: Option<u64>,
}

impl PaneWaitArgs {
    /// Read `flag` and its value if it is one of the wait flags; `Ok(false)` leaves it alone.
    fn take(
        &mut self,
        flag: &str,
        iter: &mut impl Iterator<Item = String>,
        command: &str,
    ) -> Result<bool, String> {
        let repeated = |flag: &str| format!("{command} {flag} specified more than once");
        match flag {
            // The text is taken as given, even when it starts with a dash: `--- PASS` is a
            // perfectly good thing to wait for.
            "--wait-for" => {
                let text = iter
                    .next()
                    .ok_or_else(|| "--wait-for requires the text to wait for".to_string())?;
                if self.text.replace(text).is_some() {
                    return Err(repeated(flag));
                }
            }
            "--settle" => {
                let value = require_value(iter, "--settle requires a duration such as 300ms")?;
                if self
                    .settle_ms
                    .replace(parse_duration_ms(&value, flag)?)
                    .is_some()
                {
                    return Err(repeated(flag));
                }
            }
            "--timeout" => {
                let value = require_value(iter, "--timeout requires a duration such as 30s")?;
                if self
                    .timeout_ms
                    .replace(parse_duration_ms(&value, flag)?)
                    .is_some()
                {
                    return Err(repeated(flag));
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn finish(self) -> Result<Option<control::PaneWait>, String> {
        let waits = self.text.is_some() || self.settle_ms.is_some();
        let timeout_ms = match (waits, self.timeout_ms) {
            (false, None) => return Ok(None),
            (false, Some(_)) => return Err("--timeout needs --wait-for or --settle".to_string()),
            (true, None) => {
                return Err("--wait-for and --settle need a --timeout".to_string());
            }
            (true, Some(timeout_ms)) => timeout_ms,
        };
        let wait = control::PaneWait {
            text: self.text,
            settle_ms: self.settle_ms,
            timeout_ms,
        };
        wait.validate()
            .map_err(|response| response.error.unwrap_or_default())?;
        Ok(Some(wait))
    }
}

/// `--capture`, `--scale`, `--output`, and `--format` on a send: how its reply carries the pane's
/// screen once a wait resolves.
#[derive(Default)]
struct SendReplyArgs {
    capture: Option<control::CaptureRender>,
    scale: Option<u8>,
    output: Option<PathBuf>,
    output_format: Option<ListFormat>,
}

impl SendReplyArgs {
    fn take(
        &mut self,
        flag: &str,
        iter: &mut impl Iterator<Item = String>,
        command: &str,
    ) -> Result<bool, String> {
        let repeated = |flag: &str| format!("{command} {flag} specified more than once");
        match flag {
            "--capture" => {
                let value = require_value(iter, "--capture requires text, ansi, png, or spans")?;
                let render = control::CaptureRender::parse_cli(&value).map_err(|_| {
                    format!("--capture must be text, ansi, png, or spans, got `{value}`")
                })?;
                if self.capture.replace(render).is_some() {
                    return Err(repeated(flag));
                }
            }
            "--scale" => self.scale = Some(parse_capture_scale(iter)?),
            "--output" => {
                let value = require_value(iter, "--output requires a file path")?;
                self.output = Some(PathBuf::from(value));
            }
            "--format" => {
                let value = require_value(iter, "--format requires text or json")?;
                if self
                    .output_format
                    .replace(parse_list_format(&value, command)?)
                    .is_some()
                {
                    return Err(repeated(flag));
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn check(&self, wait: Option<&control::PaneWait>) -> Result<(), String> {
        match self.capture {
            None if self.scale.is_some() || self.output.is_some() => {
                Err("--scale and --output apply to --capture".to_string())
            }
            Some(_) if wait.is_none() => {
                Err("--capture needs --wait-for or --settle to capture after".to_string())
            }
            Some(_) if self.output.is_some() && self.output_format.is_some() => {
                Err("--output writes the capture itself; drop --format".to_string())
            }
            Some(render) => require_png_for_scale(render, self.scale),
            None => Ok(()),
        }
    }
}

fn require_spans_for_image_pixels(
    render: control::CaptureRender,
    image_pixels: bool,
) -> Result<(), String> {
    if image_pixels && render != control::CaptureRender::Spans {
        return Err("--image-pixels applies to --render spans".to_string());
    }
    Ok(())
}

/// Session names, profile names, and action ids all accept `-`, so a bare `next()` silently eats
/// the following option: without this, `rozi sessions attach --read-only` hunts for a session
/// literally named `--read-only`, and `rozi --server --pick` starts a session server for one. A
/// lone `-` is still a legal value; a real path that begins with a dash can be written `./-name`.
pub(super) fn require_value(
    iter: &mut impl Iterator<Item = String>,
    missing: &str,
) -> std::result::Result<String, String> {
    match iter.next() {
        Some(value) if value.starts_with('-') && value != "-" => {
            Err(format!("{missing} (got the flag `{value}`)"))
        }
        Some(value) => Ok(value),
        None => Err(missing.to_string()),
    }
}

pub(super) fn parse_list_format(
    value: &str,
    command: &str,
) -> std::result::Result<ListFormat, String> {
    match value {
        "text" => Ok(ListFormat::Text),
        "json" => Ok(ListFormat::Json),
        other => Err(format!(
            "unknown {command} --format `{other}` (expected text or json)"
        )),
    }
}

/// Take `--scope` out of `list-panes`'s arguments: whether it asks for every attached session, and
/// the arguments left.
fn parse_list_scope(args: Vec<String>) -> std::result::Result<(bool, Vec<String>), String> {
    let mut attached = None;
    let mut rest = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg != "--scope" {
            rest.push(arg);
            continue;
        }
        let value = require_value(&mut iter, "--scope requires current or attached")?;
        let scope = match value.as_str() {
            "current" => false,
            "attached" => true,
            other => {
                return Err(format!(
                    "unknown list-panes scope `{other}` (allowed: current, attached)"
                ));
            }
        };
        if attached.replace(scope).is_some() {
            return Err("list-panes --scope specified more than once".to_string());
        }
    }
    Ok((attached.unwrap_or(false), rest))
}

pub(super) fn parse_output_format(
    iter: &mut impl Iterator<Item = String>,
    command: &str,
) -> std::result::Result<Option<ListFormat>, String> {
    let mut output_format = None;
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--format" => {
                let value = require_value(iter, "--format requires text or json")?;
                if output_format
                    .replace(parse_list_format(&value, command)?)
                    .is_some()
                {
                    return Err(format!("{command} --format specified more than once"));
                }
            }
            other => return Err(format!("unexpected argument `{other}` after {command}")),
        }
    }
    Ok(output_format)
}

/// The arguments of `invoke`: the command they make, and how to print its answer.
fn parse_invoke(
    iter: &mut impl Iterator<Item = String>,
) -> std::result::Result<(control::ControlCommand, Option<ListFormat>), String> {
    let action = require_value(iter, "invoke requires an action id")?;
    let mut args = None;
    let mut timeout_ms = None;
    let mut output_format = None;
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--format" => {
                let value = require_value(iter, "--format requires text or json")?;
                output_format = Some(parse_list_format(&value, "invoke")?);
            }
            "--args-json" => {
                let text = require_value(iter, "--args-json requires JSON")?;
                args = Some(parse_args_json(text)?);
            }
            "--timeout" => {
                let value = require_value(iter, "--timeout requires a duration")?;
                timeout_ms = Some(parse_duration_ms(&value, "--timeout")?);
            }
            other => return Err(format!("unexpected argument `{other}` after invoke")),
        }
    }
    let command = control::ControlCommand::Invoke {
        action,
        args: args.unwrap_or_else(|| serde_json::json!({})),
        timeout_ms,
    };
    Ok((command, output_format))
}

/// `-` reads standard input: a command line is too short for the largest arguments on some systems.
fn parse_args_json(text: String) -> std::result::Result<serde_json::Value, String> {
    let text = if text == "-" {
        std::io::read_to_string(std::io::stdin())
            .map_err(|error| format!("--args-json: {error}"))?
    } else {
        text
    };
    serde_json::from_str(&text).map_err(|error| format!("--args-json: {error}"))
}

/// Parse what `split` takes. `agents launch` takes the same, with an agent id for the command, so
/// both place a pane alike; `verb` names the one being parsed in its errors.
fn parse_new_pane(
    mut iter: impl Iterator<Item = String>,
    verb: &str,
    cli: &mut CliArgs,
) -> std::result::Result<(control::ControlCommand, Option<ListFormat>), String> {
    let mut command = None;
    let mut argv = None;
    let mut cwd = None;
    let mut title = None;
    let mut keep_open = false;
    let mut focus = false;
    let mut workspace = None;
    let mut size = None;
    let mut target = None;
    let mut split_ratio = None;
    let mut direction = None;
    let mut output_format = None;
    let mut passthrough = false;
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--" if !passthrough => passthrough = true,
            "--focus" if !passthrough => focus = true,
            "--target" if !passthrough && target.is_none() => {
                target = Some(parse_target(&mut iter, cli)?);
            }
            "--target" if !passthrough => {
                return Err(format!("{verb} --target specified more than once"));
            }
            "--split-ratio" if !passthrough && split_ratio.is_none() => {
                let message = &format!("{verb} --split-ratio requires a ratio such as 0.6");
                split_ratio = Some(
                    require_value(&mut iter, message)?
                        .parse::<f64>()
                        .ok()
                        .filter(|value| value.is_finite())
                        .ok_or_else(|| message.to_string())?,
                );
            }
            "--split-ratio" if !passthrough => {
                return Err(format!("{verb} --split-ratio specified more than once"));
            }
            "--direction" if !passthrough && direction.is_none() => {
                let message = &format!("{verb} --direction requires right or down");
                let value = require_value(&mut iter, message)?;
                direction = Some(
                    control::SplitDirection::parse(&value).ok_or_else(|| message.to_string())?,
                );
            }
            "--direction" if !passthrough => {
                return Err(format!("{verb} --direction specified more than once"));
            }
            "--format" if !passthrough && output_format.is_none() => {
                let value = require_value(&mut iter, "--format requires text or json")?;
                output_format = Some(parse_list_format(&value, verb)?);
            }
            "--format" if !passthrough => {
                return Err(format!("{verb} --format specified more than once"));
            }
            "--size" if !passthrough && size.is_none() => {
                let value = require_value(
                    &mut iter,
                    &format!("{verb} --size requires COLSxROWS, for example 100x220"),
                )?;
                size = Some(control::PaneSize::parse(&value)?);
            }
            "--size" if !passthrough => {
                return Err(format!("{verb} --size specified more than once"));
            }
            "--keep-open" if !passthrough => keep_open = true,
            "--argv" if !passthrough && command.is_none() => {
                let direct: Vec<String> = iter.by_ref().collect();
                crate::pane::launch::PaneLaunch::direct(direct.clone())?;
                argv = Some(direct);
                break;
            }
            "--argv" if !passthrough => {
                return Err(format!("{verb} accepts either COMMAND or --argv, not both"));
            }
            "--cwd" if !passthrough && cwd.is_none() => {
                cwd = Some(require_value(
                    &mut iter,
                    &format!("{verb} --cwd requires a directory"),
                )?);
            }
            "--cwd" if !passthrough => {
                return Err(format!("{verb} --cwd specified more than once"));
            }
            "--title" if !passthrough && title.is_none() => {
                title = Some(require_value(
                    &mut iter,
                    &format!("{verb} --title requires text"),
                )?);
            }
            "--title" if !passthrough => {
                return Err(format!("{verb} --title specified more than once"));
            }
            "--workspace" if !passthrough && workspace.is_none() => {
                let value = require_value(
                    &mut iter,
                    &format!("{verb} --workspace requires a workspace number"),
                )?;
                workspace = Some(
                    value
                        .parse()
                        .map_err(|_| format!("{verb} --workspace requires a workspace number"))?,
                );
            }
            "--workspace" if !passthrough => {
                return Err(format!("{verb} --workspace specified more than once"));
            }
            // A mistyped `--focu` must not become the command that gets run; `--` ends
            // flag parsing for the rare command that really does start with a dash.
            other if !passthrough && other.starts_with('-') && other != "-" => {
                return Err(format!("unexpected {verb} flag `{other}`"));
            }
            _ if command.is_none() => command = Some(arg),
            _ => {
                return Err(format!("unexpected argument `{arg}` after {verb}"));
            }
        }
    }
    let command = control::ControlCommand::NewPane {
        command,
        argv,
        local_cwd: None,
        cwd,
        title,
        keep_open,
        focus,
        workspace,
        size,
        target,
        split_ratio,
        direction,
    };
    Ok((command, output_format))
}

/// `agents launch <ID>` with `split`'s placement flags: the agent, and the pane to put it in.
fn parse_agent_launch(
    cli: &mut CliArgs,
    args: impl Iterator<Item = String>,
) -> std::result::Result<(String, control::ControlCommand, Option<ListFormat>), String> {
    const VERB: &str = "agents launch";
    let (mut pane, output_format) = parse_new_pane(args, VERB, cli)?;
    let control::ControlCommand::NewPane { command, argv, .. } = &mut pane else {
        unreachable!("parse_new_pane gives a new-pane");
    };
    if argv.is_some() {
        return Err(format!("unexpected {VERB} flag `--argv`"));
    }
    let agent = command
        .take()
        .ok_or("agents launch requires an agent id, from `rozi agents available`")?;
    Ok((agent, pane, output_format))
}

/// Decide which endpoint a control command talks to, rejecting launch-only options.
///
/// A control command never attaches anything, so the launch options are rejected rather than
/// ignored: accepting them silently would let a command answer from a rozi other than the one the
/// caller believed it had reached.
///
/// `--session <NAME>` is the one target that does apply. It selects the named session server
/// instead of a UI, for the commands a server can answer on its own; the rest say what they would
/// have needed a UI for, rather than reporting the session as unreachable.
///
/// `--remote <HOST>` qualifies that target rather than replacing it: with a session it names that
/// session on that host, and the same commands are served there. Without one there is nothing to
/// reach - a control command addresses a session server, and the far host's UI is not one.
pub(super) fn control_endpoint(
    cli: &CliArgs,
    socket: Option<PathBuf>,
    command: &control::ControlCommand,
) -> std::result::Result<ControlEndpoint, String> {
    let offender = if cli.config_path.is_some()
        && !matches!(command, control::ControlCommand::NewPane { .. })
    {
        Some("--config")
    } else {
        cli.launch_only_option()
    };
    if let Some(offender) = offender {
        return Err(format!("{offender} does not apply to control commands"));
    }
    if cli.here || cli.target_self {
        if cli.attach_session.is_some()
            || cli.remote.is_some()
            || cli.peer.is_some()
            || socket.is_some()
        {
            let option = if cli.target_self {
                "--target self"
            } else {
                "--here"
            };
            return Err(format!(
                "{option} cannot be combined with --session, --remote, --peer or --socket"
            ));
        }
        // A UI-only command goes to the UI showing the caller's session, when one does.
        if let Some(reason) = crate::session::server::session_control_unsupported(command)
            && !command.uses_ui_authority()
        {
            return Err(reason.to_string());
        }
        return Ok(if cli.target_self {
            ControlEndpoint::HereSelf
        } else {
            ControlEndpoint::Here
        });
    }
    if cli.remote.is_some() && cli.peer.is_some() {
        return Err("--peer and --remote cannot be combined".to_string());
    }
    let Some(session) = cli.attach_session.as_deref() else {
        if cli.remote.is_some() {
            return Err(
                "--remote needs --session <NAME>: a control command reaches a named session on that host, not its UI"
                    .to_string(),
            );
        }
        if cli.peer.is_some() {
            return Err(
                "--peer needs --session <NAME>: a control command reaches a named session on that peer"
                    .to_string(),
            );
        }
        return Ok(ControlEndpoint::Ui(socket));
    };
    if !cli.session_flag_target {
        return Err(format!(
            "`{session}` is a launch target; write `--session {session}` before a control command to reach that session"
        ));
    }
    if socket.is_some() {
        return Err("--socket and --session name two different endpoints".to_string());
    }
    if let Some(reason) = crate::session::server::session_control_unsupported(command) {
        return Err(reason.to_string());
    }
    Ok(match (cli.remote.clone(), cli.peer.clone()) {
        (Some(target), None) => ControlEndpoint::Remote {
            target,
            session: session.to_string(),
        },
        (None, Some(peer)) => ControlEndpoint::Peer {
            peer,
            session: session.to_string(),
        },
        (None, None) => ControlEndpoint::Session(session.to_string()),
        (Some(_), Some(_)) => unreachable!("checked above"),
    })
}

/// The endpoint for a control command that is always a bidirectional UI stream, such as `publish`
/// or `pick`.
///
/// Routing them through [`control_endpoint`] rather than a separate check keeps their refusal
/// wording identical to every other command's.
pub(super) fn ui_stream_socket(
    cli: &CliArgs,
    socket: Option<PathBuf>,
    command: &control::ControlCommand,
) -> std::result::Result<Option<PathBuf>, String> {
    match control_endpoint(cli, socket, command)? {
        ControlEndpoint::Ui(socket) => Ok(socket),
        // `session_control_unsupported` refuses these against a session, so this cannot be reached; spelled out rather than unwrapped so a later addition cannot slip past it.
        endpoint if endpoint.is_session() => {
            Err("this command needs a running rozi, not a session server".to_string())
        }
        _ => unreachable!("every endpoint is a UI or a session"),
    }
}

pub(super) fn reject_trailing_control_args(
    iter: &mut impl Iterator<Item = String>,
    command: &str,
) -> std::result::Result<(), String> {
    if let Some(extra) = iter.next() {
        Err(format!("unexpected argument `{extra}` after {command}"))
    } else {
        Ok(())
    }
}

/// Send what a pane with no UI to name says about itself to the session server the pane runs in.
///
/// Applies only to `agents report`/`release` and `status` with no `--target`, `--socket`, or
/// `--session`, from a
/// shared pane (`ROZI_PANE` and a non-empty `ROZI_SESSION_INSTANCE`) whose environment names no UI
/// (`ui_socket_in_env` false). The pane's own id becomes the explicit target: it is meaningful here
/// because the instance, which the server checks, proves which namespace it belongs to.
///
/// A shared pane's action commands and agent requests always go to its own server: deployed
/// actions and requests belong to the session, so they must not depend on a UI being attached, and
/// a request names its caller by the pane it comes from.
///
/// Anything else keeps its endpoint, including discovery of the only live UI when nothing names
/// one. A pane that does have `ROZI_SOCKET` keeps reporting through its UI.
pub(super) fn own_session_endpoint(
    endpoint: ControlEndpoint,
    request: &mut control::ControlRequest,
    ui_socket_in_env: bool,
) -> ControlEndpoint {
    let session_only = request.credential.as_deref().is_some_and(|token| {
        token.starts_with(crate::extension_runtime::SESSION_CREDENTIAL_PREFIX)
    }) || matches!(
        request.command,
        control::ControlCommand::Invoke { .. }
            | control::ControlCommand::InvocationList
            | control::ControlCommand::InvocationCancel { .. }
            | control::ControlCommand::ActionsList
            | control::ControlCommand::AgentAsk { .. }
            | control::ControlCommand::AgentReply { .. }
            | control::ControlCommand::AgentReplyLater { .. }
            | control::ControlCommand::AgentAwait { .. }
            | control::ControlCommand::AgentRequest { .. }
            | control::ControlCommand::AgentRequests { .. }
            | control::ControlCommand::AgentCancel { .. }
    );
    if endpoint == ControlEndpoint::Ui(None)
        && session_only
        && let Some(instance) = request.source_session.clone()
    {
        return ControlEndpoint::OwnSession(instance);
    }
    if endpoint != ControlEndpoint::Ui(None) || ui_socket_in_env {
        return endpoint;
    }
    let (Some(instance), Some(pane)) = (request.source_session.clone(), request.source_pane) else {
        return endpoint;
    };
    match &mut request.command {
        control::ControlCommand::AgentReport { target, .. }
        | control::ControlCommand::AgentRelease { target, .. }
        | control::ControlCommand::AgentSession { target, .. }
        | control::ControlCommand::SetStatus { target, .. }
            if target.is_none() =>
        {
            *target = Some(pane);
        }
        _ => return endpoint,
    }
    ControlEndpoint::OwnSession(instance)
}

pub(super) fn control_request(command: control::ControlCommand) -> control::ControlRequest {
    control::ControlRequest {
        command,
        source_pane: std::env::var("ROZI_PANE").ok().and_then(|v| v.parse().ok()),
        source_session: std::env::var(crate::session::protocol::SESSION_INSTANCE_ENV)
            .ok()
            .and_then(|v| crate::session::protocol::SessionInstanceId::from_env_value(&v)),
        extension: crate::config::provenance_from_process(),
        caller_context: None,
        credential: std::env::var(crate::state::CREDENTIAL_ENV)
            .ok()
            .filter(|credential| !credential.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_panes_takes_a_scope_in_any_order() {
        let command = |args: &[&str]| {
            let args = std::iter::once("list-panes")
                .chain(args.iter().copied())
                .map(String::from)
                .collect();
            match parse_cli_args(args) {
                Ok(ParsedCli::Control(control)) => Ok(control.request.command),
                Ok(_) => Err("not a control command".to_string()),
                Err(error) => Err(error),
            }
        };
        assert!(matches!(
            command(&["--scope", "attached", "--format", "json"]),
            Ok(control::ControlCommand::ListAttachedPanes)
        ));
        assert!(matches!(
            command(&["--format", "json", "--scope", "attached"]),
            Ok(control::ControlCommand::ListAttachedPanes)
        ));
        assert!(matches!(
            command(&["--scope", "current"]),
            Ok(control::ControlCommand::ListPanes)
        ));
        assert!(command(&["--scope", "everything"]).is_err());
        assert!(command(&["--scope"]).is_err());
        assert!(command(&["--scope", "attached", "--scope", "current"]).is_err());
    }

    #[test]
    fn here_agent_reports_pin_the_caller_while_named_sessions_require_targets() {
        for tail in [
            vec![
                "agents",
                "report",
                "--agent",
                "codex",
                "--integration",
                "test",
                "--state",
                "idle",
                "--seq",
                "1",
            ],
            vec!["agents", "release", "--integration", "test", "--seq", "2"],
        ] {
            for prefix in [
                vec!["--here"],
                vec!["--session", "dev"],
                vec!["--remote", "host", "--session", "dev"],
            ] {
                let result = parse_cli_args(
                    prefix
                        .iter()
                        .chain(tail.iter())
                        .map(|arg| (*arg).to_string())
                        .collect(),
                );
                assert_eq!(
                    result.is_ok(),
                    prefix == vec!["--here"],
                    "{prefix:?}: {result:?}"
                );
            }
        }
    }

    #[test]
    fn here_selects_only_session_control_and_context_describes_only_the_caller() {
        for args in [
            vec!["--here"],
            vec!["--here", "--session", "dev", "list-panes"],
            vec!["--here", "capture-ui"],
            vec!["--session", "dev", "context"],
        ] {
            assert!(parse_cli_args(args.into_iter().map(str::to_string).collect()).is_err());
        }
        // Revealing or focusing a pane needs the UI showing the caller's session, which `--here`
        // finds.
        for args in [
            vec!["--here", "pane", "reveal", "--target", "3"],
            vec!["--here", "focus", "3"],
        ] {
            let ParsedCli::Control(parsed) =
                parse_cli_args(args.into_iter().map(str::to_string).collect()).unwrap()
            else {
                panic!("expected control command")
            };
            assert_eq!(parsed.endpoint, ControlEndpoint::Here);
        }
        let ParsedCli::Control(context) =
            parse_cli_args(vec!["context".into(), "--format".into(), "json".into()]).unwrap()
        else {
            panic!("context command")
        };
        assert_eq!(context.endpoint, ControlEndpoint::CallerContext);
    }

    #[test]
    fn cli_help_and_version_are_early_exit_variants() {
        assert!(matches!(
            parse_cli_args(vec!["--help".into()]).expect("parses"),
            ParsedCli::Help { advanced: false }
        ));
        assert!(matches!(
            parse_cli_args(vec!["-V".into()]).expect("parses"),
            ParsedCli::Version
        ));
        assert!(matches!(
            parse_cli_args(vec!["api".into(), "describe".into()]).expect("parses"),
            ParsedCli::ApiDescribe
        ));
        assert!(matches!(
            parse_cli_args(vec!["api".into(), "schema".into()]).expect("parses"),
            ParsedCli::ApiSchema
        ));
        assert!(matches!(
            parse_cli_args(vec!["api".into(), "commands".into()]).expect("parses"),
            ParsedCli::ApiCommands
        ));
        assert!(matches!(
            parse_cli_args(vec!["api".into(), "command".into(), "invoke".into()]).expect("parses"),
            ParsedCli::ApiCommand(id) if id == "invoke"
        ));
        assert!(parse_cli_args(vec!["api".into(), "command".into()]).is_err());
        assert!(parse_cli_args(vec!["api".into(), "schema".into(), "extra".into()]).is_err());
        assert!(parse_cli_args(vec!["api".into()]).is_err());
        assert!(parse_cli_args(vec!["api".into(), "unknown".into()]).is_err());
        assert!(matches!(
            parse_cli_args(vec!["--release-notes".into()]).expect("parses"),
            ParsedCli::ReleaseNotes(None)
        ));
        for version in ["0.0.40", "v0.0.40"] {
            match parse_cli_args(vec!["--release-notes".into(), version.into()]).expect("parses") {
                ParsedCli::ReleaseNotes(Some(parsed)) => assert_eq!(parsed.to_string(), "0.0.40"),
                other => panic!("{version}: {other:?}"),
            }
        }
        assert!(parse_cli_args(vec!["--release-notes".into(), "extra".into()]).is_err());
        assert!(
            parse_cli_args(vec![
                "--release-notes".into(),
                "0.0.40".into(),
                "0.0.39".into()
            ])
            .is_err()
        );
        assert!(parse_cli_args(vec!["target".into(), "--release-notes".into()]).is_err());
    }

    #[test]
    fn cli_parses_managed_install_and_update_commands_strictly() {
        assert!(matches!(
            parse_cli_args(vec!["install".into()]).expect("parses"),
            ParsedCli::Install
        ));
        assert!(matches!(
            parse_cli_args(vec!["update".into()]).expect("parses"),
            ParsedCli::Update(UpdateCommand::Apply)
        ));
        assert!(matches!(
            parse_cli_args(vec!["update".into(), "--check".into()]).expect("parses"),
            ParsedCli::Update(UpdateCommand::Check)
        ));
        assert!(matches!(
            parse_cli_args(vec!["update".into(), "--rollback".into()]).expect("parses"),
            ParsedCli::Update(UpdateCommand::Rollback)
        ));
        assert!(parse_cli_args(vec!["install".into(), "extra".into()]).is_err());
        assert!(parse_cli_args(vec!["update".into(), "--check".into(), "extra".into()]).is_err());
        assert!(
            parse_cli_args(vec!["update".into(), "--rollback".into(), "--check".into()]).is_err()
        );
    }

    #[test]
    fn linked_cli_preserves_session_launch_and_never_resolves_a_foreign_number() {
        let parse =
            |args: &[&str]| parse_cli_args(args.iter().map(|arg| arg.to_string()).collect());
        let target = expect_run(parse(&["linked", "--read-only"]).unwrap());
        assert_eq!(target.attach_session.as_deref(), Some("linked"));
        assert!(parse(&["--session", "work", "linked", "add", "--target", "2"]).is_err());
        assert!(parse(&["--session", "work", "linked", "save", "watch"]).is_err());
        let reference = r#"{"session_instance":"other","pane_id":2,"generation":5,"launch":6}"#;
        let ParsedCli::Control(save) = parse(&[
            "--session",
            "work",
            "linked",
            "save",
            "watch",
            "--ref",
            reference,
        ])
        .unwrap() else {
            panic!("expected control request");
        };
        assert_eq!(
            serde_json::to_value(save.request.command).unwrap(),
            serde_json::json!({
                "cmd":"linked","operation":{"op":"save","name":"watch","links":[{"session_instance":"other","pane_id":2,"generation":5,"launch":6}]}
            })
        );
        assert!(parse(&["linked", "add", "--target", "2", "--ref", reference]).is_err());
    }

    #[test]
    fn cli_reserved_control_commands_do_not_parse_as_profiles() {
        let parsed = parse_cli_args(vec!["list-panes".into()]).expect("parses");
        assert!(matches!(parsed, ParsedCli::Control(_)));
        let ParsedCli::Control(metrics) =
            parse_cli_args(vec!["metrics".into()]).expect("metrics parses")
        else {
            panic!("expected metrics control command");
        };
        assert_eq!(metrics.request.command, control::ControlCommand::Metrics);

        let profile = expect_run(
            parse_cli_args(vec!["--session".into(), "list-panes".into()]).expect("parses"),
        );
        assert_eq!(profile.attach_session.as_deref(), Some("list-panes"));
        for reserved in ["sessions", "extensions"] {
            let target = expect_run(
                parse_cli_args(vec!["--session".into(), reserved.into()]).expect("parses"),
            );
            assert_eq!(target.attach_session.as_deref(), Some(reserved));
        }
    }

    #[test]
    fn session_agent_reports_require_an_explicit_pane_namespace() {
        let error = parse_cli_args(vec![
            "--session".into(),
            "dev".into(),
            "agents".into(),
            "report".into(),
            "--agent".into(),
            "claude".into(),
            "--integration".into(),
            "hook-a".into(),
            "--state".into(),
            "working".into(),
            "--seq".into(),
            "1".into(),
        ])
        .expect_err("session report without target must fail");
        assert!(error.contains("requires --target"), "{error}");

        let parsed = parse_cli_args(vec![
            "agents".into(),
            "release".into(),
            "--integration".into(),
            "hook-a".into(),
            "--seq".into(),
            "2".into(),
        ])
        .expect("UI report may resolve its source pane");
        let ParsedCli::Control(control) = parsed else {
            panic!("expected control command");
        };
        assert!(matches!(
            control.request.command,
            control::ControlCommand::AgentRelease { target: None, .. }
        ));
    }

    #[test]
    fn action_commands_parse_their_arguments_and_refuse_anything_else() {
        let args = |list: &[&str]| {
            list.iter()
                .map(|arg| (*arg).to_string())
                .collect::<Vec<_>>()
        };
        let invoked = |list: &[&str]| match parse_cli_args(args(list)).expect("parses") {
            ParsedCli::Control(control) => control.request.command,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            invoked(&[
                "invoke",
                "demo.run",
                "--args-json",
                "{\"a\":1}",
                "--timeout",
                "2s"
            ]),
            control::ControlCommand::Invoke {
                action: "demo.run".into(),
                args: serde_json::json!({"a": 1}),
                timeout_ms: Some(2000),
            }
        );
        assert_eq!(
            invoked(&["invoke", "demo.run"]),
            control::ControlCommand::Invoke {
                action: "demo.run".into(),
                args: serde_json::json!({}),
                timeout_ms: None,
            }
        );
        for list in [
            &["actions", "list", "--format", "json"][..],
            &["actions", "list", "--json"],
        ] {
            let ParsedCli::Control(control) = parse_cli_args(args(list)).expect("parses") else {
                panic!("{list:?}");
            };
            assert_eq!(
                control.request.command,
                control::ControlCommand::ActionsList
            );
            assert_eq!(control.output_format, Some(ListFormat::Json));
        }
        assert_eq!(
            invoked(&["invocation", "cancel", "abc"]),
            control::ControlCommand::InvocationCancel {
                invocation_id: "abc".into()
            }
        );
        for bad in [
            &["invoke"][..],
            &["invoke", "x", "--args-json", "{"],
            &["invoke", "x", "extra"],
            &["invoke", "x", "--format"],
            &["invocation"],
            &["invocation", "cancel"],
            &["invocation", "other"],
            &["actions"],
            &["actions", "other"],
        ] {
            assert!(parse_cli_args(args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_panes_action_commands_go_to_its_own_session_with_or_without_a_ui() {
        let instance = crate::session::protocol::SessionInstanceId::for_test("server-a");
        let commands = [
            control::ControlCommand::Invoke {
                action: "demo.run".into(),
                args: serde_json::json!({}),
                timeout_ms: None,
            },
            control::ControlCommand::InvocationList,
            control::ControlCommand::InvocationCancel {
                invocation_id: "abc".into(),
            },
            control::ControlCommand::ActionsList,
        ];
        for command in commands {
            let request = |source_session| control::ControlRequest {
                command: command.clone(),
                source_pane: Some(7),
                source_session,
                extension: None,
                caller_context: None,
                credential: None,
            };
            for ui_socket_in_env in [false, true] {
                assert_eq!(
                    own_session_endpoint(
                        ControlEndpoint::Ui(None),
                        &mut request(Some(instance.clone())),
                        ui_socket_in_env,
                    ),
                    ControlEndpoint::OwnSession(instance.clone())
                );
            }
            // Outside every session, or with a UI named on purpose, the UI answers.
            assert_eq!(
                own_session_endpoint(ControlEndpoint::Ui(None), &mut request(None), true),
                ControlEndpoint::Ui(None)
            );
            let named = ControlEndpoint::Ui(Some(PathBuf::from("/tmp/rozi.sock")));
            assert_eq!(
                own_session_endpoint(named.clone(), &mut request(Some(instance.clone())), true),
                named
            );
        }
    }

    /// A remote or restored pane has no `ROZI_SOCKET`, but its own server owns its agent state, so
    /// its reports go there - by instance, with the pane's own id as the explicit target. Anything
    /// that names an endpoint, or is not a report from a shared pane, stays where it was.
    #[test]
    fn a_report_from_a_pane_with_no_ui_goes_to_its_own_session_server() {
        let instance = crate::session::protocol::SessionInstanceId::for_test("server-a");
        let request = |command: control::ControlCommand, pane: Option<u32>, shared: bool| {
            control::ControlRequest {
                command,
                source_pane: pane,
                source_session: shared.then(|| instance.clone()),
                extension: None,
                caller_context: None,
                credential: None,
            }
        };
        let report = |target| control::ControlCommand::AgentReport {
            response: None,
            target,
            agent: "claude".into(),
            integration: "hook-a".into(),
            state: crate::session::protocol::AgentState::Working,
            reason: None,
            native_session: None,
            seq: 1,
            unless_quiet: None,
            ended: false,
        };
        let release = control::ControlCommand::AgentRelease {
            target: None,
            integration: "hook-a".into(),
            seq: 2,
        };

        let status = control::ControlCommand::SetStatus {
            target: None,
            status: Some("working".into()),
            reason: None,
        };

        for command in [report(None), release.clone(), status] {
            let mut routed = request(command, Some(7), true);
            assert_eq!(
                own_session_endpoint(ControlEndpoint::Ui(None), &mut routed, false),
                ControlEndpoint::OwnSession(instance.clone())
            );
            assert!(matches!(
                routed.command,
                control::ControlCommand::AgentReport {
                    target: Some(7),
                    ..
                } | control::ControlCommand::AgentRelease {
                    target: Some(7),
                    ..
                } | control::ControlCommand::SetStatus {
                    target: Some(7),
                    ..
                }
            ));
        }

        let unchanged = |endpoint: ControlEndpoint,
                         mut routed: control::ControlRequest,
                         ui_socket_in_env: bool| {
            let before = routed.clone();
            assert_eq!(
                own_session_endpoint(endpoint.clone(), &mut routed, ui_socket_in_env),
                endpoint
            );
            assert_eq!(routed, before);
        };
        // A pane that has a UI keeps reporting through it.
        unchanged(
            ControlEndpoint::Ui(None),
            request(report(None), Some(7), true),
            true,
        );
        unchanged(
            ControlEndpoint::Ui(Some(PathBuf::from("/tmp/rozi.sock"))),
            request(report(None), Some(7), true),
            false,
        );
        unchanged(
            ControlEndpoint::Session("dev".into()),
            request(report(Some(3)), Some(7), true),
            false,
        );
        // An explicit target is the caller's; a popup or scratch pane names no session.
        unchanged(
            ControlEndpoint::Ui(None),
            request(report(Some(3)), Some(7), true),
            false,
        );
        unchanged(
            ControlEndpoint::Ui(None),
            request(report(None), Some(7), false),
            false,
        );
        unchanged(
            ControlEndpoint::Ui(None),
            request(report(None), None, true),
            false,
        );
        unchanged(
            ControlEndpoint::Ui(None),
            request(control::ControlCommand::ListPanes, Some(7), true),
            false,
        );
    }

    #[test]
    fn layout_get_parses_a_workspace_and_format_and_refuses_what_it_cannot_answer() {
        let args = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let ParsedCli::Control(parsed) = parse_cli_args(args(&[
            "layout",
            "get",
            "--workspace",
            "3",
            "--format",
            "json",
        ]))
        .expect("parses") else {
            panic!("expected control command");
        };
        assert_eq!(
            parsed.request.command,
            control::ControlCommand::LayoutGet { workspace: Some(3) }
        );
        assert_eq!(parsed.output_format, Some(ListFormat::Json));

        let ParsedCli::Control(session) =
            parse_cli_args(args(&["--session", "dev", "layout", "get"])).expect("parses")
        else {
            panic!("expected control command");
        };
        assert!(
            session.endpoint.is_session(),
            "a session server answers layout get"
        );

        for refused in [
            &["layout"][..],
            &["layout", "set"],
            &["layout", "get", "--workspace", "0"],
            &["layout", "get", "--workspace", "10"],
            &["layout", "get", "--workspace", "2", "--workspace", "3"],
            &["layout", "get", "extra"],
        ] {
            assert!(
                parse_cli_args(args(refused)).is_err(),
                "{refused:?} should be refused"
            );
        }
    }

    #[test]
    fn layout_and_pane_writes_parse_absolute_targets_and_refuse_ambiguous_ones() {
        let args = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let command = |parts: &[&str]| match parse_cli_args(args(parts)) {
            Ok(ParsedCli::Control(parsed)) => parsed.request.command,
            other => panic!(
                "{parts:?} should parse as a control command, got {:?}",
                other.err()
            ),
        };

        assert_eq!(
            command(&[
                "layout",
                "set",
                "--workspace",
                "2",
                "Master",
                "--if-revision",
                "7"
            ]),
            control::ControlCommand::LayoutSet {
                workspace: 2,
                layout: Some(control::ControlLayoutKind::Master),
                master_ratio: None,
                tidy: false,
                if_revision: Some(7),
            }
        );
        assert_eq!(
            command(&[
                "pane",
                "set",
                "--target",
                "4",
                "--floating",
                "true",
                "--rect",
                "-2,3,40,12",
            ]),
            control::ControlCommand::PaneSet {
                target: 4,
                floating: Some(true),
                fullscreen: None,
                minimized: None,
                rect: Some(control::CellRect {
                    x: -2,
                    y: 3,
                    width: 40,
                    height: 12,
                }),
                rect_fraction: None,
                split_ratio: None,
                width_ratio: None,
                place: None,
                if_revision: None,
            }
        );
        let control::ControlCommand::PaneSet { rect_fraction, .. } = command(&[
            "pane",
            "set",
            "--target",
            "4",
            "--rect-fraction",
            "0.1, 0.2, 0.5, 0.25",
        ]) else {
            panic!("expected pane set");
        };
        assert_eq!(
            rect_fraction,
            Some(control::FractionRect {
                x: 0.1,
                y: 0.2,
                width: 0.5,
                height: 0.25,
            })
        );

        assert_eq!(
            command(&["pane", "move", "--target", "4", "--workspace", "3"]),
            control::ControlCommand::PaneMove {
                target: 4,
                workspace: 3,
                if_revision: None,
            }
        );
        assert_eq!(
            command(&[
                "pane",
                "swap",
                "--target",
                "4",
                "--with",
                "6",
                "--if-revision",
                "2"
            ]),
            control::ControlCommand::PaneSwap {
                target: 4,
                with: 6,
                if_revision: Some(2),
            }
        );
        assert_eq!(
            command(&["pane", "close", "--target", "4"]),
            control::ControlCommand::PaneClose {
                target: 4,
                if_revision: None,
            }
        );
        assert_eq!(
            command(&["pane", "reveal", "--target", "4"]),
            control::ControlCommand::PaneReveal { target: 4 }
        );

        assert_eq!(
            command(&["layout", "set", "--workspace", "1", "--master-ratio", "0.6"]),
            control::ControlCommand::LayoutSet {
                workspace: 1,
                layout: None,
                master_ratio: Some(0.6),
                tidy: false,
                if_revision: None,
            }
        );
        let control::ControlCommand::PaneSet {
            split_ratio,
            width_ratio,
            ..
        } = command(&["pane", "set", "--target", "4", "--split-ratio", "0.65"])
        else {
            panic!("expected pane set");
        };
        assert_eq!((split_ratio, width_ratio), (Some(0.65), None));

        let spatial = command(&["layout", "set", "--workspace", "2", "spatial", "--tidy"]);
        assert!(matches!(
            spatial,
            control::ControlCommand::LayoutSet {
                layout: Some(control::ControlLayoutKind::Spatial),
                tidy: true,
                ..
            }
        ));
        let placed = command(&["pane", "set", "--target", "4", "--place", "-100,-20,80,24"]);
        assert!(matches!(
            placed,
            control::ControlCommand::PaneSet {
                place: Some(crate::layout::spatial::Place {
                    x: -100,
                    y: -20,
                    cols: 80,
                    rows: 24
                }),
                ..
            }
        ));
        for command in [
            spatial,
            placed,
            command(&["layout", "set", "--workspace", "2", "--tidy"]),
        ] {
            assert_eq!(
                command.required_session_capability(),
                Some(crate::session::protocol::Capability::SpatialLayout)
            );
        }

        for refused in [
            &["pane", "set", "--target", "4", "--place", "1.5,2,80,24"][..],
            &["layout", "set", "--workspace", "2", "--tidy", "--tidy"],
            &["layout", "set", "--workspace", "1"][..],
            &[
                "layout",
                "set",
                "--workspace",
                "1",
                "--master-ratio",
                "wide",
            ],
            &["pane", "set", "--target", "4", "--split-ratio"],
            &["pane", "move", "--target", "4", "--split-ratio", "0.5"],
            &["pane", "move", "--target", "4"],
            &["pane", "swap", "--target", "4"],
            &["pane", "close"],
            &["pane", "close", "--target", "4", "--floating", "true"],
            &["pane", "reveal"],
            &["pane", "reveal", "--target", "4", "--if-revision", "2"],
            &["pane", "reveal", "--target", "4", "--width-ratio", "0.5"],
            &[
                "pane",
                "move",
                "--target",
                "4",
                "--workspace",
                "2",
                "--with",
                "5",
            ],
            &["layout", "set", "grid"],
            &["layout", "set", "--workspace", "1"],
            &["layout", "set", "--workspace", "1", "spiral"],
            &["layout", "get", "--if-revision", "3"],
            &["pane", "set", "--floating", "true"],
            &["pane", "set", "--target", "4", "--floating", "yes"],
            &["pane", "set", "--target", "4", "--rect", "1,2,3"],
            &["pane", "set", "--target", "4", "--rect", "1,2,3.5,4"],
            &[
                "pane",
                "set",
                "--target",
                "4",
                "--fullscreen",
                "true",
                "--fullscreen",
                "false",
            ],
            &["pane", "get", "--target", "4"],
        ] {
            assert!(
                parse_cli_args(args(refused)).is_err(),
                "{refused:?} should be refused"
            );
        }
    }

    #[test]
    fn cli_report_commands_accept_an_explicit_text_or_json_format() {
        for (command, format) in [
            ("list-panes", ListFormat::Text),
            ("metrics", ListFormat::Json),
        ] {
            let ParsedCli::Control(parsed) = parse_cli_args(vec![
                command.into(),
                "--format".into(),
                match format {
                    ListFormat::Text => "text",
                    ListFormat::Json => "json",
                }
                .into(),
            ])
            .expect("parses") else {
                panic!("expected control command");
            };
            assert_eq!(parsed.output_format, Some(format));
        }

        let ParsedCli::Control(capture) = parse_cli_args(vec![
            "capture-pane".into(),
            "--target".into(),
            "7".into(),
            "--format".into(),
            "text".into(),
        ])
        .expect("parses") else {
            panic!("expected capture command");
        };
        assert_eq!(capture.output_format, Some(ListFormat::Text));
        assert!(
            parse_cli_args(vec!["list-panes".into(), "--format".into(), "yaml".into()]).is_err()
        );
    }

    #[test]
    fn capture_pane_parses_render_and_output() {
        let parse = |args: &[&str]| {
            let mut argv = vec!["capture-pane".to_string()];
            argv.extend(args.iter().map(|arg| arg.to_string()));
            parse_cli_args(argv)
        };
        let Ok(ParsedCli::Control(capture)) = parse(&["--render", "png", "--output", "pane.png"])
        else {
            panic!("expected capture command");
        };
        assert_eq!(
            capture.request.command,
            control::ControlCommand::CapturePane {
                target: None,
                scrollback: None,
                render: control::CaptureRender::Png,
                scale: None,
                wait: None,
                image_pixels: false,
            }
        );
        assert_eq!(capture.output, Some(PathBuf::from("pane.png")));

        let Ok(ParsedCli::Control(ansi)) = parse(&["--render", "ansi"]) else {
            panic!("expected capture command");
        };
        assert!(matches!(
            ansi.request.command,
            control::ControlCommand::CapturePane {
                render: control::CaptureRender::Ansi,
                ..
            }
        ));
        assert_eq!(ansi.output, None);

        let unknown = parse(&["--render", "svg"]).expect_err("unknown render");
        assert!(unknown.contains("text, ansi, png, or spans"), "{unknown}");
        let both = parse(&["--output", "pane.txt", "--format", "json"])
            .expect_err("--output writes the capture, not a report");
        assert!(both.contains("--format"), "{both}");
        assert!(parse(&["--output"]).is_err());
    }

    #[test]
    fn a_session_target_routes_a_control_command_to_that_session_server() {
        let ParsedCli::Control(control) = parse_cli_args(vec![
            "--session".into(),
            "dev".into(),
            "capture-pane".into(),
            "--target".into(),
            "3".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert_eq!(
            control.endpoint,
            ControlEndpoint::Session("dev".to_string())
        );
        assert_eq!(
            control.request.command,
            control::ControlCommand::CapturePane {
                target: Some(3),
                scrollback: None,
                render: control::CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }
        );
    }

    /// `rozi dev` launches a UI, so one trailing word must not silently turn the same target into
    /// "talk to the session server instead". The error says how to ask for that.
    #[test]
    fn a_positional_launch_target_is_not_a_control_target() {
        let error = parse_cli_args(vec!["dev".into(), "list-panes".into()])
            .expect_err("a positional target must not route a control command");
        assert!(error.contains("--session dev"), "{error}");
    }

    #[test]
    fn a_command_that_needs_a_screen_is_refused_at_parse_time_with_its_reason() {
        for (args, marker) in [
            (
                vec!["--session", "dev", "focus", "3"],
                "focus is client-local",
            ),
            (
                vec!["--session", "dev", "run-action", "toggle-float"],
                "actions run inside a UI",
            ),
            (
                vec!["--session", "dev", "switch-workspace", "2"],
                "active workspace is client-local",
            ),
            (
                vec!["--session", "dev", "pick"],
                "pick opens a modal in a UI",
            ),
            (
                vec!["--session", "dev", "publish"],
                "publish runs inside the pane it publishes for",
            ),
        ] {
            let error = parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect())
                .expect_err("a UI-only command must not reach a session server");
            assert!(error.contains(marker), "{error}");
        }
    }

    #[test]
    fn a_socket_and_a_session_cannot_both_name_the_endpoint() {
        let error = parse_cli_args(vec![
            "--socket".into(),
            "/tmp/rozi.sock".into(),
            "--session".into(),
            "dev".into(),
            "list-panes".into(),
        ])
        .expect_err("two endpoints is a mistake, not a precedence question");
        assert!(error.contains("two different endpoints"), "{error}");
    }

    #[test]
    fn status_accepts_a_target_on_either_side_of_its_value() {
        let expected = control::ControlCommand::SetStatus {
            target: Some(3),
            status: Some("working".to_string()),
            reason: Some("building".to_string()),
        };
        for args in [
            vec!["status", "--target", "3", "working", "--reason", "building"],
            vec!["status", "working", "--target", "3", "--reason", "building"],
            vec!["status", "working", "--reason", "building", "--target", "3"],
        ] {
            let ParsedCli::Control(control) =
                parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect())
                    .expect("parses")
            else {
                panic!("expected control");
            };
            assert_eq!(control.request.command, expected);
        }
        let ParsedCli::Control(cleared) = parse_cli_args(vec![
            "status".into(),
            "--clear".into(),
            "--target".into(),
            "3".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert_eq!(
            cleared.request.command,
            control::ControlCommand::SetStatus {
                target: Some(3),
                status: None,
                reason: None,
            }
        );
        assert!(parse_cli_args(vec!["status".into()]).is_err());
        assert!(parse_cli_args(vec!["status".into(), "--clear".into(), "working".into()]).is_err());
        assert!(
            parse_cli_args(vec![
                "status".into(),
                "--clear".into(),
                "--reason".into(),
                "why".into()
            ])
            .is_err()
        );

        let ParsedCli::Control(set) = parse_cli_args(vec![
            "status".into(),
            "blocked".into(),
            "--reason".into(),
            "needs approval".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert_eq!(
            set.request.command,
            control::ControlCommand::SetStatus {
                target: None,
                status: Some("blocked".into()),
                reason: Some("needs approval".into()),
            }
        );

        let ParsedCli::Control(clear) =
            parse_cli_args(vec!["status".into(), "--clear".into()]).expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            clear.request.command,
            control::ControlCommand::SetStatus {
                target: None,
                status: None,
                reason: None,
            }
        );
        for args in [
            vec!["status", "blocked", "--clear"],
            vec!["status", "blocked", "--reason"],
            vec!["status", "blocked", "--reason", "one", "extra"],
            vec!["status", "blocked", "--reason", "one", "--reason", "two"],
        ] {
            assert!(
                parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect()).is_err(),
                "accepted malformed args: {args:?}"
            );
        }
    }

    #[test]
    fn pane_waits_parse_on_captures_and_sends() {
        let args = |argv: &[&str]| {
            parse_cli_args(argv.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
        };
        let wait = |text: Option<&str>, settle_ms, timeout_ms| {
            Some(control::PaneWait {
                text: text.map(str::to_string),
                settle_ms,
                timeout_ms,
            })
        };

        let Ok(ParsedCli::Control(capture)) = args(&[
            "capture-pane",
            "--wait-for",
            "--- PASS",
            "--settle",
            "300ms",
            "--timeout",
            "2m",
        ]) else {
            panic!("capture-pane waits should parse");
        };
        assert!(matches!(
            capture.request.command,
            control::ControlCommand::CapturePane { wait: w, .. }
                if w == wait(Some("--- PASS"), Some(300), 120_000)
        ));

        // The wait flags may follow the keys, as they read in a script; after `--` they are keys.
        let Ok(ParsedCli::Control(keys)) = args(&[
            "send-keys",
            "--target",
            "3",
            "cargo test",
            "Enter",
            "--wait-for",
            "test result",
            "--timeout",
            "30",
            "--capture",
            "text",
        ]) else {
            panic!("send-keys waits should parse");
        };
        assert_eq!(
            keys.request.command,
            control::ControlCommand::SendKeys {
                target: Some(3),
                keys: vec!["cargo test".to_string(), "Enter".to_string()],
                literal: false,
                wait: wait(Some("test result"), None, 30_000),
                capture: Some(control::CaptureRender::Text),
                scale: None,
            }
        );
        let Ok(ParsedCli::Control(literal)) = args(&["send-keys", "echo", "--", "--timeout", "5s"])
        else {
            panic!("keys after -- are keys");
        };
        assert!(matches!(
            literal.request.command,
            control::ControlCommand::SendKeys { ref keys, wait: None, .. }
                if keys == &["echo", "--timeout", "5s"]
        ));

        let Ok(ParsedCli::Control(text)) = args(&[
            "send-text",
            "--settle",
            "1s",
            "--timeout",
            "10s",
            "--",
            "--dash",
        ]) else {
            panic!("send-text waits should parse");
        };
        assert!(matches!(
            text.request.command,
            control::ControlCommand::SendText { ref text, wait: ref w, .. }
                if text == "--dash" && *w == wait(None, Some(1_000), 10_000)
        ));

        for (argv, expected) in [
            (&["capture-pane", "--wait-for", "x"][..], "need a --timeout"),
            (
                &["capture-pane", "--timeout", "5s"],
                "needs --wait-for or --settle",
            ),
            (
                &["capture-pane", "--wait-for", "x", "--timeout", "61m"],
                "timeout must be",
            ),
            (
                &["capture-pane", "--settle", "5s", "--timeout", "5s"],
                "less than",
            ),
            (&["send-text", "hi", "--capture", "text"], "--capture needs"),
            (&["send-keys", "Enter", "--timeout", "soon"], "duration"),
        ] {
            let error = args(argv).expect_err("refused");
            assert!(error.contains(expected), "{argv:?}: {error}");
        }
    }

    #[test]
    fn capture_scale_parses_for_png_captures_only() {
        let args = |argv: &[&str]| {
            parse_cli_args(argv.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
        };
        for command in ["capture-pane", "capture-ui"] {
            let Ok(ParsedCli::Control(parsed)) =
                args(&[command, "--render", "png", "--scale", "2"])
            else {
                panic!("{command} --scale should parse");
            };
            let scale = match parsed.request.command {
                control::ControlCommand::CapturePane { scale, .. }
                | control::ControlCommand::CaptureUi { scale, .. } => scale,
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(scale, Some(2));

            assert!(args(&[command, "--render", "png", "--scale", "4"]).is_err());
            assert!(args(&[command, "--render", "png", "--scale", "0"]).is_err());
            assert!(args(&[command, "--render", "png", "--scale"]).is_err());
            assert!(
                args(&[command, "--scale", "2"]).is_err(),
                "text has no pixels"
            );
            assert!(args(&[command, "--render", "ansi", "--scale", "2"]).is_err());
        }
    }

    #[test]
    fn spans_captures_parse_with_image_pixels_and_nothing_else_takes_them() {
        let args = |argv: &[&str]| {
            parse_cli_args(argv.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
        };
        for command in ["capture-pane", "capture-ui"] {
            for (argv, pixels) in [
                (&[command, "--render", "spans"][..], false),
                (&[command, "--image-pixels", "--render", "spans"][..], true),
            ] {
                let Ok(ParsedCli::Control(parsed)) = args(argv) else {
                    panic!("{argv:?} should parse");
                };
                let (render, image_pixels) = match parsed.request.command {
                    control::ControlCommand::CapturePane {
                        render,
                        image_pixels,
                        ..
                    }
                    | control::ControlCommand::CaptureUi {
                        render,
                        image_pixels,
                        ..
                    } => (render, image_pixels),
                    other => panic!("unexpected {other:?}"),
                };
                assert_eq!(
                    (render, image_pixels),
                    (control::CaptureRender::Spans, pixels)
                );
            }
            for refused in [
                &[command, "--image-pixels"][..],
                &[command, "--render", "png", "--image-pixels"],
                &[command, "--render", "spans", "--scale", "2"],
            ] {
                assert!(args(refused).is_err(), "{refused:?}");
            }
        }

        let send = ["send-keys", "Enter", "--settle", "1s", "--timeout", "5s"];
        let Ok(ParsedCli::Control(sent)) = args(&[&send[..], &["--capture", "spans"]].concat())
        else {
            panic!("a send captures spans");
        };
        assert!(matches!(
            sent.request.command,
            control::ControlCommand::SendKeys {
                capture: Some(control::CaptureRender::Spans),
                ..
            }
        ));
    }

    #[test]
    fn capture_ui_takes_the_capture_pane_output_options() {
        let args = |argv: &[&str]| {
            parse_cli_args(argv.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
        };
        let Ok(ParsedCli::Control(parsed)) =
            args(&["capture-ui", "--render", "png", "--output", "ui.png"])
        else {
            panic!("capture-ui should parse");
        };
        assert_eq!(
            parsed.request.command,
            control::ControlCommand::CaptureUi {
                render: control::CaptureRender::Png,
                scale: None,
                image_pixels: false,
            }
        );
        assert_eq!(parsed.output, Some(PathBuf::from("ui.png")));

        let Ok(ParsedCli::Control(parsed)) = args(&["capture-ui", "--format", "json"]) else {
            panic!("capture-ui --format should parse");
        };
        assert_eq!(parsed.output_format, Some(ListFormat::Json));

        assert!(args(&["capture-ui", "--output", "ui.png", "--format", "json"]).is_err());
        assert!(args(&["capture-ui", "--render", "svg"]).is_err());
        // Nothing to target: the capture is of the UI, not a pane.
        assert!(args(&["capture-ui", "--target", "3"]).is_err());
        // A session server draws nothing, so the CLI refuses before connecting.
        assert!(args(&["--session", "dev", "capture-ui"]).is_err());
    }

    #[test]
    fn cli_control_socket_flag_is_preserved() {
        let parsed = parse_cli_args(vec![
            "--socket".into(),
            "/tmp/rozi.sock".into(),
            "send-text".into(),
            "hi".into(),
        ])
        .expect("parses");
        let ParsedCli::Control(control) = parsed else {
            panic!("expected control");
        };
        assert_eq!(
            control.endpoint,
            ControlEndpoint::Ui(Some(PathBuf::from("/tmp/rozi.sock")))
        );
        assert!(matches!(
            control.request.command,
            control::ControlCommand::SendText { .. }
        ));

        assert!(parse_cli_args(vec!["--socket".into(), "/tmp/x".into()]).is_err());
        assert!(parse_cli_args(vec!["--socket".into(), "/tmp/x".into(), "dev".into()]).is_err());

        assert!(
            parse_cli_args(vec![
                "--socket".into(),
                "/tmp/a".into(),
                "--socket".into(),
                "/tmp/b".into(),
                "list-panes".into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn cli_parses_run_action_capture_pane_and_workspace_commands() {
        let ParsedCli::Control(run_action) =
            parse_cli_args(vec!["run-action".into(), "toggle-float".into()]).expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            run_action.request.command,
            control::ControlCommand::RunAction {
                action: "toggle-float".to_string()
            }
        );

        let ParsedCli::Control(capture) =
            parse_cli_args(vec!["capture-pane".into()]).expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            capture.request.command,
            control::ControlCommand::CapturePane {
                target: None,
                scrollback: None,
                render: control::CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }
        );

        let ParsedCli::Control(capture_target) =
            parse_cli_args(vec!["capture-pane".into(), "--target".into(), "7".into()])
                .expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            capture_target.request.command,
            control::ControlCommand::CapturePane {
                target: Some(7),
                scrollback: None,
                render: control::CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }
        );

        let ParsedCli::Control(capture_scrollback) = parse_cli_args(vec![
            "capture-pane".into(),
            "--scrollback".into(),
            "full".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert_eq!(
            capture_scrollback.request.command,
            control::ControlCommand::CapturePane {
                target: None,
                scrollback: Some(control::CaptureScrollback::Named(
                    control::CaptureScrollbackNamed::Full
                )),
                render: control::CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }
        );

        let ParsedCli::Control(capture_last) =
            parse_cli_args(vec!["capture-pane".into(), "--last-output".into()]).expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            capture_last.request.command,
            control::ControlCommand::CapturePane {
                target: None,
                scrollback: Some(control::CaptureScrollback::Named(
                    control::CaptureScrollbackNamed::LastOutput
                )),
                render: control::CaptureRender::Text,
                scale: None,
                wait: None,
                image_pixels: false,
            }
        );

        let ParsedCli::Control(send_keys) =
            parse_cli_args(vec!["send-keys".into(), "C-c".into(), "Enter".into()]).expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            send_keys.request.command,
            control::ControlCommand::SendKeys {
                target: None,
                keys: vec!["C-c".into(), "Enter".into()],
                literal: false,
                wait: None,
                capture: None,
                scale: None,
            }
        );

        // A script driving a pane it spawned has to address it: run from inside a pane, the
        // source-pane fallback would send the input back to the script's own pane.
        let ParsedCli::Control(targeted_text) = parse_cli_args(vec![
            "send-text".into(),
            "--target".into(),
            "3".into(),
            "ls".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert_eq!(
            targeted_text.request.command,
            control::ControlCommand::SendText {
                target: Some(3),
                text: "ls".into(),
                wait: None,
                capture: None,
                scale: None,
            }
        );

        let ParsedCli::Control(targeted_keys) = parse_cli_args(vec![
            "send-keys".into(),
            "--target".into(),
            "3".into(),
            "Enter".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert_eq!(
            targeted_keys.request.command,
            control::ControlCommand::SendKeys {
                target: Some(3),
                keys: vec!["Enter".into()],
                literal: false,
                wait: None,
                capture: None,
                scale: None,
            }
        );

        // `--target` is a flag only while it could still be one: past the first key it is text to
        // send, exactly as `-n` is after `--`.
        let ParsedCli::Control(literal_target) =
            parse_cli_args(vec!["send-keys".into(), "Enter".into(), "--target".into()])
                .expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            literal_target.request.command,
            control::ControlCommand::SendKeys {
                target: None,
                keys: vec!["Enter".into(), "--target".into()],
                literal: false,
                wait: None,
                capture: None,
                scale: None,
            }
        );
        // A script that spawns into the workspace someone is working in re-tiles their layout on
        // every pane; naming a workspace keeps it out of the way and keeps the geometry stable.
        let ParsedCli::Control(elsewhere) = parse_cli_args(vec![
            "split".into(),
            "--workspace".into(),
            "9".into(),
            "--argv".into(),
            "grok".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert_eq!(
            elsewhere.request.command,
            control::ControlCommand::NewPane {
                command: None,
                argv: Some(vec!["grok".into()]),
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: Some(9),
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            }
        );
        assert!(parse_cli_args(vec!["split".into(), "--workspace".into()]).is_err());
        assert!(
            parse_cli_args(vec!["split".into(), "--workspace".into(), "later".into()]).is_err()
        );

        let ParsedCli::Control(sized) = parse_cli_args(vec![
            "split".into(),
            "--size".into(),
            "100x220".into(),
            "--argv".into(),
            "grok".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert!(matches!(
            sized.request.command,
            control::ControlCommand::NewPane {
                size: Some(control::PaneSize {
                    cols: 100,
                    rows: 220
                }),
                ..
            }
        ));
        for bad in [
            "100", "100x", "x40", "0x40", "100x0", "1001x40", "-1x40", "ax40",
        ] {
            assert!(
                parse_cli_args(vec!["split".into(), "--size".into(), bad.into()]).is_err(),
                "--size {bad} should be refused"
            );
        }
        assert!(
            parse_cli_args(vec![
                "split".into(),
                "--size".into(),
                "80x24".into(),
                "--size".into(),
                "80x24".into(),
            ])
            .is_err()
        );

        // Order-independent, like every other control command's flags.
        let ParsedCli::Control(trailing_target) = parse_cli_args(vec![
            "send-text".into(),
            "hi".into(),
            "--target".into(),
            "3".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert_eq!(
            trailing_target.request.command,
            control::ControlCommand::SendText {
                target: Some(3),
                text: "hi".into(),
                wait: None,
                capture: None,
                scale: None,
            }
        );
        assert!(
            parse_cli_args(vec!["send-text".into(), "one".into(), "two".into()]).is_err(),
            "send-text takes one block of text, not several"
        );

        let ParsedCli::Control(send_keys_dash) = parse_cli_args(vec![
            "send-keys".into(),
            "--".into(),
            "-n".into(),
            "hello".into(),
        ])
        .expect("parses") else {
            panic!("expected control");
        };
        assert_eq!(
            send_keys_dash.request.command,
            control::ControlCommand::SendKeys {
                target: None,
                keys: vec!["-n".into(), "hello".into()],
                literal: false,
                wait: None,
                capture: None,
                scale: None,
            }
        );

        let ParsedCli::Control(switch) =
            parse_cli_args(vec!["switch-workspace".into(), "3".into()]).expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            switch.request.command,
            control::ControlCommand::SwitchWorkspace { index: 3 }
        );

        let ParsedCli::Control(move_to) =
            parse_cli_args(vec!["move-to-workspace".into(), "4".into()]).expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            move_to.request.command,
            control::ControlCommand::MoveToWorkspace { index: 4 }
        );

        assert!(parse_cli_args(vec!["run-action".into()]).is_err());
        assert!(parse_cli_args(vec!["switch-workspace".into(), "nope".into()]).is_err());
        assert!(parse_cli_args(vec!["capture-pane".into(), "--bogus".into()]).is_err());
    }

    #[test]
    fn cli_control_commands_reject_trailing_args() {
        assert!(parse_cli_args(vec!["focus".into(), "1".into(), "garbage".into()]).is_err());
        assert!(
            parse_cli_args(vec![
                "list-panes".into(),
                "--socket".into(),
                "/tmp/x".into()
            ])
            .is_err()
        );
        assert!(parse_cli_args(vec!["send-text".into(), "hi".into(), "extra".into()]).is_err());

        assert!(parse_cli_args(vec!["--nope".into()]).is_err());
    }

    #[test]
    fn cli_split_defaults_to_leaving_focus_put_and_takes_focus_in_either_order() {
        let split = |args: Vec<String>| {
            let ParsedCli::Control(control) = parse_cli_args(args).expect("parses") else {
                panic!("expected control");
            };
            control.request.command
        };
        let expected = |command: Option<&str>, focus: bool| control::ControlCommand::NewPane {
            command: command.map(str::to_string),
            argv: None,
            local_cwd: None,
            cwd: None,
            title: None,
            keep_open: false,
            focus,
            workspace: None,
            size: None,
            target: None,
            split_ratio: None,
            direction: None,
        };

        assert_eq!(
            split(vec!["split".into(), "cargo test".into()]),
            expected(Some("cargo test"), false)
        );
        assert_eq!(split(vec!["split".into()]), expected(None, false));
        assert_eq!(
            split(vec!["split".into(), "cargo test".into(), "--focus".into()]),
            expected(Some("cargo test"), true)
        );
        assert_eq!(
            split(vec!["split".into(), "--focus".into(), "cargo test".into()]),
            expected(Some("cargo test"), true)
        );
        assert_eq!(
            split(vec![
                "split".into(),
                "cargo test".into(),
                "--cwd".into(),
                "/repo with space".into(),
                "--title".into(),
                "tests".into(),
                "--keep-open".into(),
                "--focus".into(),
            ]),
            control::ControlCommand::NewPane {
                command: Some("cargo test".into()),
                argv: None,
                local_cwd: None,
                cwd: Some("/repo with space".into()),
                title: Some("tests".into()),
                keep_open: true,
                focus: true,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            }
        );
        assert_eq!(
            split(vec!["split".into(), "--focus".into()]),
            expected(None, true)
        );

        assert!(
            parse_cli_args(vec!["split".into(), "one".into(), "two".into()]).is_err(),
            "a second positional is still rejected"
        );
    }

    #[test]
    fn cli_split_preserves_structured_argv_without_parsing_child_flags() {
        let ParsedCli::Control(control) = parse_cli_args(vec![
            "split".into(),
            "--cwd".into(),
            "/repo with spaces".into(),
            "--focus".into(),
            "--argv".into(),
            "/opt/tool with spaces".into(),
            "--literal".into(),
            "semi; $HOME 'quoted'".into(),
        ])
        .expect("structured argv parses") else {
            panic!("expected control");
        };
        assert_eq!(
            control.request.command,
            control::ControlCommand::NewPane {
                command: None,
                argv: Some(vec![
                    "/opt/tool with spaces".into(),
                    "--literal".into(),
                    "semi; $HOME 'quoted'".into(),
                ]),
                local_cwd: None,
                cwd: Some("/repo with spaces".into()),
                title: None,
                keep_open: false,
                focus: true,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            }
        );
        assert!(parse_cli_args(vec!["split".into(), "--argv".into()]).is_err());
        assert!(
            parse_cli_args(vec![
                "split".into(),
                "shell command".into(),
                "--argv".into(),
                "tool".into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn cli_split_takes_its_placement_and_an_output_format() {
        let ParsedCli::Control(control) = parse_cli_args(
            [
                "split",
                "--target",
                "4",
                "--split-ratio",
                "0.3",
                "--direction",
                "down",
                "--format",
                "text",
                "--argv",
                "tool",
                "--target",
            ]
            .map(String::from)
            .to_vec(),
        )
        .expect("split with a placement parses") else {
            panic!("expected control");
        };
        let control::ControlCommand::NewPane {
            target,
            split_ratio,
            direction,
            argv,
            ..
        } = control.request.command
        else {
            panic!("expected new-pane");
        };
        assert_eq!((target, split_ratio), (Some(4), Some(0.3)));
        assert_eq!(direction, Some(control::SplitDirection::Down));
        assert_eq!(
            argv,
            Some(vec!["tool".to_string(), "--target".to_string()]),
            "flags after --argv belong to the program"
        );
        assert_eq!(control.output_format, Some(ListFormat::Text));

        for args in [
            &["split", "--target"][..],
            &["split", "--target", "four"],
            &["split", "--target", "4", "--target", "5"],
            &["split", "--split-ratio", "wide"],
            &["split", "--split-ratio", "NaN"],
            &["split", "--direction", "left"],
            &["split", "--direction", "down", "--direction", "right"],
            &["split", "--format", "yaml"],
        ] {
            assert!(
                parse_cli_args(args.iter().map(|arg| arg.to_string()).collect()).is_err(),
                "{args:?} is refused"
            );
        }
    }

    #[test]
    fn cli_parses_positional_and_namespaced_session_targets() {
        let attached = expect_run(parse_cli_args(vec!["dev".into()]).expect("parses"));
        assert_eq!(attached.attach_session.as_deref(), Some("dev"));
        assert_eq!(attached.session_command, SessionCommand::default());
        let attached = expect_run(
            parse_cli_args(vec![
                "sessions".into(),
                "attach".into(),
                "dev".into(),
                "--read-only".into(),
            ])
            .expect("parses"),
        );
        assert_eq!(attached.attach_session.as_deref(), Some("dev"));
        assert_eq!(
            attached.session_command,
            SessionCommand::Attach(crate::state::AttachAccess::ReadOnly)
        );
        let created = expect_run(
            parse_cli_args(vec![
                "sessions".into(),
                "new".into(),
                "work".into(),
                "--profile".into(),
                "rust-dev".into(),
            ])
            .expect("parses"),
        );
        assert_eq!(created.attach_session.as_deref(), Some("work"));
        assert_eq!(
            created.session_command,
            SessionCommand::New(NewSession {
                profile: Some("rust-dev".into()),
                ..NewSession::default()
            })
        );
        let session =
            expect_run(parse_cli_args(vec!["--session".into(), "dev".into()]).expect("parses"));
        assert_eq!(session.attach_session.as_deref(), Some("dev"));
        assert!(parse_cli_args(vec!["sessions".into(), "kill".into()]).is_err());
        assert!(
            parse_cli_args(vec![
                "sessions".into(),
                "kill".into(),
                "dev/../other".into()
            ])
            .is_err()
        );
        assert!(
            parse_cli_args(vec!["sessions".into(), "kill".into(), "dev\nnext".into()]).is_err()
        );
        assert!(parse_cli_args(vec!["sessions".into(), "attach".into()]).is_err());
        assert!(parse_cli_args(vec!["sessions".into(), "new".into()]).is_err());
        assert!(
            parse_cli_args(vec![
                "sessions".into(),
                "new".into(),
                "dev".into(),
                "--read-only".into(),
            ])
            .is_err()
        );
        // The top-level `--profile` and `--attach` flags were removed.
        assert!(parse_cli_args(vec!["--profile".into(), "dev".into()]).is_err());
        assert!(parse_cli_args(vec!["--attach".into(), "dev".into()]).is_err());
    }

    #[test]
    fn cli_read_only_requires_attach_target() {
        assert!(parse_cli_args(vec!["--read-only".into()]).is_err());
        let args =
            expect_run(parse_cli_args(vec!["dev".into(), "--read-only".into()]).expect("parses"));
        assert_eq!(args.attach_session.as_deref(), Some("dev"));
        assert!(args.read_only());
    }

    #[test]
    fn cli_parses_pick_flag() {
        let default = expect_run(parse_cli_args(vec![]).expect("parses"));
        assert!(!default.pick);
        let picked = expect_run(parse_cli_args(vec!["--pick".into()]).expect("parses"));
        assert!(picked.pick);
        // `--pick` composes with a profile positional.
        let with_profile =
            expect_run(parse_cli_args(vec!["--pick".into(), "dev".into()]).expect("parses"));
        assert!(with_profile.pick);
        assert_eq!(with_profile.attach_session.as_deref(), Some("dev"));
    }

    #[test]
    fn cli_parses_remote_and_rejects_server_combo() {
        let args = expect_run(
            parse_cli_args(vec!["--remote".into(), "workbox".into(), "dev".into()])
                .expect("parses"),
        );
        assert_eq!(args.remote.as_deref(), Some("workbox"));
        assert_eq!(args.attach_session.as_deref(), Some("dev"));

        let bare_remote = expect_run(parse_cli_args(vec!["--remote".into()]).expect("parses"));
        assert_eq!(bare_remote.remote.as_deref(), Some(""));

        let remote_then_session = expect_run(
            parse_cli_args(vec!["--remote".into(), "--session".into(), "dev".into()])
                .expect("parses"),
        );
        assert_eq!(remote_then_session.remote.as_deref(), Some(""));
        assert_eq!(remote_then_session.attach_session.as_deref(), Some("dev"));

        assert!(matches!(
            parse_cli_args(vec![
                "--remote-serve".into(),
                "dev".into(),
            ])
            .expect("parses"),
            ParsedCli::RemoteServe {
                name,
                autostart: true
            } if name == "dev"
        ));
        assert!(matches!(
            parse_cli_args(vec![
                "--remote-serve-existing".into(),
                "dev".into(),
            ])
            .expect("parses"),
            ParsedCli::RemoteServe {
                name,
                autostart: false
            } if name == "dev"
        ));

        assert!(
            parse_cli_args(vec![
                "--remote".into(),
                "workbox".into(),
                "--server".into(),
                "dev".into(),
            ])
            .is_err()
        );
        assert!(parse_cli_args(vec!["--remote".into(), "ssh://".into()]).is_err());
    }

    #[test]
    fn cli_rejects_a_flag_where_a_name_belongs() {
        // Every one of these used to consume the following flag as a literal name, so
        // `--server --pick` started a session server for a session called `--pick`.
        for args in [
            vec!["sessions", "attach", "--read-only"],
            vec!["sessions", "new", "--profile"],
            vec!["--session", "--pick"],
            vec!["--server", "--pick"],
            vec!["--session", "dev", "--fresh-server", "--pick"],
            vec!["--remote-serve", "--pick"],
            vec!["--remote-serve-existing", "--pick"],
            vec!["sessions", "kill", "--remote"],
            vec!["--profile", "--read-only"],
            vec!["--config", "--read-only"],
            vec!["--socket", "--read-only", "list-panes"],
            vec!["run-action", "--focus"],
            vec!["status", "blocked", "--reason", "--clear"],
            vec!["sessions", "list", "--format", "--remote"],
        ] {
            let parsed = parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect());
            assert!(parsed.is_err(), "accepted a flag as a value: {args:?}");
        }
        // A lone `-` is still an ordinary value.
        let dash = expect_run(
            parse_cli_args(vec![
                "sessions".into(),
                "new".into(),
                "x".into(),
                "--profile".into(),
                "-".into(),
            ])
            .expect("parses"),
        );
        assert!(matches!(
            dash.session_command,
            SessionCommand::New(NewSession { profile: Some(ref profile), .. }) if profile == "-"
        ));
    }

    /// Plain lines are the default so a shell pipeline needs no `jq` on either end; `--json` is
    /// the opt-in for callers that want groups, badges, or a live-updating row set.
    #[test]
    fn pick_defaults_to_plain_lines_and_takes_json_as_an_opt_in() {
        let plain = match parse_cli_args(vec!["pick".into(), "--title".into(), "Branch".into()])
            .expect("plain pick parses")
        {
            ParsedCli::Pick(pick) => pick,
            other => panic!("expected a pick command, got {other:?}"),
        };
        assert!(!plain.json);
        assert_eq!(plain.title.as_deref(), Some("Branch"));

        let json =
            match parse_cli_args(vec!["pick".into(), "--json".into()]).expect("json pick parses") {
                ParsedCli::Pick(pick) => pick,
                other => panic!("expected a pick command, got {other:?}"),
            };
        assert!(json.json);

        assert!(
            parse_cli_args(vec!["pick".into(), "--jsn".into()]).is_err(),
            "a mistyped flag must not be swallowed"
        );
    }

    #[test]
    fn prompt_requires_a_title_and_takes_its_fields_as_flags() {
        let prompt = match parse_cli_args(
            [
                "prompt",
                "--title",
                "Open URL",
                "--placeholder",
                "https://",
                "--value",
                "example.com",
                "--masked",
                "--json",
            ]
            .map(String::from)
            .to_vec(),
        )
        .expect("prompt parses")
        {
            ParsedCli::Prompt(prompt) => prompt,
            other => panic!("expected a prompt command, got {other:?}"),
        };
        assert_eq!(prompt.title, "Open URL");
        assert_eq!(prompt.placeholder.as_deref(), Some("https://"));
        assert_eq!(prompt.value.as_deref(), Some("example.com"));
        assert!(prompt.masked && prompt.json);

        assert!(
            parse_cli_args(vec!["prompt".into()]).is_err(),
            "a title is required"
        );
        assert!(
            parse_cli_args(vec![
                "prompt".into(),
                "-t".into(),
                "A".into(),
                "--mask".into()
            ])
            .is_err(),
            "a mistyped flag must not be swallowed"
        );
    }

    #[test]
    fn subscribe_accepts_an_optional_event_filter() {
        let ParsedCli::Subscribe(command) = parse_cli_args(vec![
            "subscribe".into(),
            "pane-exited".into(),
            "workspace-switched".into(),
        ])
        .expect("subscribe parses") else {
            panic!("expected subscribe");
        };
        assert_eq!(command.events, ["pane-exited", "workspace-switched"]);
        assert!(parse_cli_args(vec!["subscribe".into(), "--unknown".into()]).is_err());
    }

    #[test]
    fn subscribe_session_snapshot_and_after_args() {
        let ParsedCli::Subscribe(cmd) = parse_cli_args(vec![
            "--session".into(),
            "dev".into(),
            "subscribe".into(),
            "--snapshot".into(),
        ])
        .expect("subscribe --snapshot parses") else {
            panic!("expected subscribe");
        };
        assert!(cmd.snapshot);
        assert_eq!(cmd.after, None);

        let ParsedCli::Subscribe(cmd) = parse_cli_args(vec![
            "--session".into(),
            "dev".into(),
            "subscribe".into(),
            "--after".into(),
            "abc:42".into(),
        ])
        .expect("subscribe --after parses") else {
            panic!("expected subscribe");
        };
        assert!(!cmd.snapshot);
        assert_eq!(cmd.after.as_deref(), Some("abc:42"));

        // Mutual exclusivity
        assert!(
            parse_cli_args(vec![
                "--session".into(),
                "dev".into(),
                "subscribe".into(),
                "--snapshot".into(),
                "--after".into(),
                "abc:42".into(),
            ])
            .is_err()
        );

        // Requires session endpoint
        assert!(parse_cli_args(vec!["subscribe".into(), "--snapshot".into()]).is_err());
        assert!(
            parse_cli_args(vec!["subscribe".into(), "--after".into(), "abc:42".into(),]).is_err()
        );
    }

    /// `notify` is how a script reports an off-screen result, so its parsing has to survive
    /// messages that look like flags and reject a level it cannot honour.
    #[test]
    fn show_and_hide_command_name_one_command() {
        let visibility = |args: &[&str]| match parse_cli_args(
            args.iter().map(|arg| arg.to_string()).collect(),
        ) {
            Ok(ParsedCli::Control(control)) => match control.request.command {
                control::ControlCommand::CommandVisibility { command, visible } => {
                    Ok((command, visible))
                }
                other => panic!("wrong command: {other:?}"),
            },
            Ok(other) => panic!("wrong parse: {other:?}"),
            Err(error) => Err(error),
        };
        assert_eq!(
            visibility(&["show-command", "install-hooks"]),
            Ok(("install-hooks".to_string(), true))
        );
        assert_eq!(
            visibility(&["hide-command", "tools.install"]),
            Ok(("tools.install".to_string(), false))
        );
        assert!(visibility(&["show-command"]).is_err(), "an id is required");
        for verb in ["show-command", "hide-command"] {
            for args in [vec![verb, "--"], vec![verb, "--", "--"]] {
                assert_eq!(
                    visibility(&args),
                    Ok(("--".to_string(), verb == "show-command"))
                );
            }
        }
        assert!(
            visibility(&["hide-command", "a", "b"]).is_err(),
            "only one id"
        );
        // `-install` is a valid manifest command ID, so it is never read as a flag.
        assert_eq!(
            visibility(&["show-command", "-install"]),
            Ok(("-install".to_string(), true))
        );
        assert_eq!(
            visibility(&["hide-command", "--", "-install"]),
            Ok(("-install".to_string(), false))
        );
    }

    #[test]
    fn notify_parses_message_title_and_level() {
        let parsed = parse_cli_args(vec![
            "notify".into(),
            "deploy finished".into(),
            "--title".into(),
            "Deploy".into(),
            "--level".into(),
            "error".into(),
        ])
        .expect("notify parses");
        match parsed {
            ParsedCli::Control(control) => match control.request.command {
                control::ControlCommand::Notify {
                    message,
                    title,
                    level,
                } => {
                    assert_eq!(message, "deploy finished");
                    assert_eq!(title.as_deref(), Some("Deploy"));
                    assert_eq!(level, control::NotifyLevel::Error);
                }
                other => panic!("wrong command: {other:?}"),
            },
            other => panic!("wrong parse: {other:?}"),
        }

        assert!(
            parse_cli_args(vec!["notify".into()]).is_err(),
            "a message is required"
        );
        assert!(
            parse_cli_args(vec![
                "notify".into(),
                "x".into(),
                "--level".into(),
                "loud".into()
            ])
            .is_err(),
            "an unknown level must not be silently downgraded"
        );
        // `--` lets a message that starts with a dash through.
        let dashed = parse_cli_args(vec!["notify".into(), "--".into(), "-1 test failed".into()])
            .expect("dashed message parses");
        match dashed {
            ParsedCli::Control(control) => match control.request.command {
                control::ControlCommand::Notify { message, .. } => {
                    assert_eq!(message, "-1 test failed");
                }
                other => panic!("wrong command: {other:?}"),
            },
            other => panic!("wrong parse: {other:?}"),
        }
    }

    #[test]
    fn publish_declares_its_kind_and_name() {
        let parse =
            |args: &[&str]| parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect());
        let publish = |args: &[&str]| match parse(args) {
            Ok(ParsedCli::Publish(publish)) => publish.command,
            other => panic!("wrong parse: {other:?}"),
        };
        assert_eq!(
            publish(&["publish"]),
            control::ControlCommand::Publish {
                kind: crate::session::protocol::PublisherKind::Activity,
                name: None,
            }
        );
        assert_eq!(
            publish(&["publish", "--kind", "agent", "--name=sessions"]),
            control::ControlCommand::Publish {
                kind: crate::session::protocol::PublisherKind::Agent,
                name: Some("sessions".into()),
            }
        );
        assert_eq!(
            publish(&["publish", "--kind=activity"]),
            control::ControlCommand::Publish {
                kind: crate::session::protocol::PublisherKind::Activity,
                name: None,
            }
        );
        for args in [
            &["publish", "--kind", "robot"][..],
            &["publish", "--kind"],
            &["publish", "--name"],
            &["publish", "extra"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn cli_control_commands_reject_launch_only_flags() {
        for args in [
            vec!["--config", "/tmp/other.toml", "list-panes"],
            vec!["--read-only", "list-panes"],
            vec!["--follow", "list-panes"],
            vec!["--take-control", "list-panes"],
            vec!["--pick", "metrics"],
            // `--remote` qualifies a session target; on its own it names nothing a control command
            // can address, and answering from this machine instead would be the wrong host.
            vec!["--remote", "workbox", "list-panes"],
            vec!["--remote", "workbox", "publish"],
            vec!["--remote", "workbox", "capture-pane"],
            // A UI command has no session server to reach, here or anywhere.
            vec!["--remote", "workbox", "--session", "dev", "publish"],
            vec!["--remote", "workbox", "--session", "dev", "focus", "3"],
        ] {
            let parsed = parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect());
            assert!(parsed.is_err(), "silently ignored a launch flag: {args:?}");
        }
        assert!(
            parse_cli_args(vec![
                "--remote".into(),
                "workbox".into(),
                "list-panes".into()
            ])
            .expect_err("rejected")
            .contains("--session"),
            "the remote rejection should say what it was missing"
        );

        // `--peer` addresses a trusted peer's session, and is rejected without `--session`,
        // alongside `--remote` or `--here`, with an invalid identity, or on a bare launch.
        let ParsedCli::Control(peer_cmd) = parse_cli_args(
            [
                "--peer",
                "workstation",
                "--session",
                "backend",
                "agents",
                "ask",
                "--no-reply",
                "--target",
                "codex-1",
                "--",
                "Review it",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        )
        .expect("peer ask parses") else {
            panic!("expected control command");
        };
        assert_eq!(
            peer_cmd.endpoint,
            ControlEndpoint::Peer {
                peer: "workstation".into(),
                session: "backend".into(),
            }
        );
        assert!(matches!(
            parse_cli_args(vec!["--remote-peer-bridge".into(), "laptop".into()]).unwrap(),
            ParsedCli::RemotePeerBridge { ref peer } if peer == "laptop"
        ));
        for bad in [
            vec!["--peer", "workstation", "agents", "list"],
            vec![
                "--peer",
                "workstation",
                "--remote",
                "box",
                "--session",
                "dev",
                "agents",
                "list",
            ],
            vec!["--peer", "workstation", "--here", "agents", "list"],
            vec!["--peer", "../evil", "--session", "dev", "agents", "list"],
            vec![
                "--peer",
                "-oProxyCommand=x",
                "--session",
                "dev",
                "agents",
                "list",
            ],
            vec!["--peer", "workstation"],
            // Non-control namespaces must reject `--peer` explicitly rather than running locally.
            vec!["--peer", "workstation", "sessions", "kill", "dev"],
            vec!["--peer", "workstation", "sessions", "restart", "dev"],
            vec!["--peer", "workstation", "sessions", "upgrade", "dev"],
            vec!["--peer", "workstation", "sessions", "list"],
            vec!["--peer", "workstation", "sessions", "new", "dev"],
            vec!["--peer", "workstation", "sessions", "attach", "dev"],
            vec!["--peer", "workstation", "worktrees", "remove", "dev"],
            vec!["--peer", "workstation", "worktrees", "list"],
            vec!["--peer", "workstation", "extensions", "remove", "ext"],
            vec!["--peer", "workstation", "extensions", "list"],
            vec!["--peer", "workstation", "ports", "list"],
            vec!["--peer", "workstation", "context"],
            vec!["--peer", "workstation", "api", "describe"],
            vec!["--peer", "workstation", "install"],
            vec!["--peer", "workstation", "update", "--check"],
        ] {
            assert!(
                parse_cli_args(bad.iter().map(|s| (*s).to_string()).collect()).is_err(),
                "should reject {bad:?}"
            );
        }

        // The launch-only options stay rejected alongside a session target, so
        // `rozi --remote box --session dev list-panes` cannot look like it reached another host.
        // `--remote` is absent deliberately: with a session target it names which host that
        // session is on, which is a target, not a launch option.
        for args in [
            vec!["--config", "/tmp/c.toml", "--session", "dev", "list-panes"],
            vec!["--read-only", "--session", "dev", "list-panes"],
            vec!["--pick", "--session", "dev", "list-panes"],
        ] {
            let error = parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect())
                .expect_err("launch options do not apply to control commands");
            assert!(
                error.contains("does not apply to control commands"),
                "{error}"
            );
        }
    }

    /// The same command, the same endpoint kind, one hop away. What `--remote` changes is which
    /// machine's session answers - not which commands are allowed or how the answer is read.
    #[test]
    fn remote_plus_session_reaches_that_session_on_that_host() {
        let parsed = parse_cli_args(
            ["--remote", "workbox", "--session", "dev", "list-panes"]
                .iter()
                .map(|arg| (*arg).to_string())
                .collect(),
        )
        .expect("a remote session is a valid control target");

        let ParsedCli::Control(control) = parsed else {
            panic!("expected a control command");
        };
        assert_eq!(
            control.endpoint,
            ControlEndpoint::Remote {
                target: "workbox".to_string(),
                session: "dev".to_string(),
            }
        );
        assert!(control.endpoint.is_session());
    }

    /// Waits and prompts are server-owned, and a remote session server owns them just as much as a
    /// local one. Gating them on `Session` alone would have refused the whole point of forwarding.
    #[test]
    fn a_remote_session_may_be_waited_on_and_prompted() {
        for args in [
            vec![
                "--remote",
                "workbox",
                "--session",
                "dev",
                "agents",
                "wait",
                "--target",
                "3",
                "--until",
                "idle",
                "--timeout",
                "2m",
            ],
            vec![
                "--remote",
                "workbox",
                "--session",
                "dev",
                "agents",
                "prompt",
                "--target",
                "3",
                "run the tests",
            ],
        ] {
            assert!(
                parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect()).is_ok(),
                "refused {args:?}"
            );
        }
    }

    #[test]
    fn a_parse_error_points_at_the_namespace_help() {
        let hint = |list: &[&str]| {
            usage_hint(
                &list
                    .iter()
                    .map(|arg| (*arg).to_string())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            hint(&["--session", "dev", "agents", "get", "3"]),
            "Run `rozi agents --help` for usage."
        );
        assert_eq!(
            hint(&["skill", "bogus"]),
            "Run `rozi skill --help` for usage."
        );
        assert_eq!(hint(&["list-panes", "x"]), "Run `rozi --help` for usage.");
    }

    #[test]
    fn hidden_server_start_carries_only_a_valid_nonce() {
        let nonce = "0123456789abcdef0123456789abcdef";
        let parsed =
            parse_cli_args(vec!["--server-start".into(), "dev".into(), nonce.into()]).unwrap();
        let ParsedCli::Server {
            name,
            fresh,
            config_path,
            startup_nonce,
            resurrect,
            cwd: None,
        } = parsed
        else {
            panic!("expected server");
        };
        assert_eq!(name, "dev");
        assert!(!fresh);
        assert!(resurrect);
        assert!(config_path.is_none());
        assert_eq!(startup_nonce.as_deref(), Some(nonce));
        assert!(matches!(
            parse_cli_args(vec!["--fresh-server-start".into(), "dev".into(), nonce.into()]),
            Ok(ParsedCli::Server { fresh: true, startup_nonce: Some(carried), resurrect: true, .. })
                if carried == nonce
        ));
        assert!(matches!(
            parse_cli_args(vec![
                "--fresh-server-start".into(),
                "dev".into(),
                nonce.into(),
                "--no-resurrect".into(),
            ]),
            Ok(ParsedCli::Server {
                resurrect: false,
                ..
            })
        ));
        assert!(
            parse_cli_args(vec![
                "--server-start".into(),
                "dev".into(),
                "../not-a-nonce".into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn cli_carries_config_path_to_every_command_that_loads_config() {
        // `--config` used to be parsed and then dropped for everything but the UI, so a server or a
        // remote listing quietly read the developer's own config instead.
        let ParsedCli::Server { config_path, .. } = parse_cli_args(vec![
            "--config".into(),
            "/tmp/alt.toml".into(),
            "--session".into(),
            "dev".into(),
            "--server".into(),
        ])
        .expect("parses") else {
            panic!("expected server");
        };
        assert_eq!(config_path.as_deref(), Some("/tmp/alt.toml"));

        let ParsedCli::Sessions(SessionsCommand::List { config_path, .. }) = parse_cli_args(vec![
            "--config".into(),
            "/tmp/alt.toml".into(),
            "sessions".into(),
            "list".into(),
        ])
        .expect("parses") else {
            panic!("expected sessions list");
        };
        assert_eq!(config_path.as_deref(), Some("/tmp/alt.toml"));

        let ParsedCli::Sessions(SessionsCommand::Kill { config_path, .. }) = parse_cli_args(vec![
            "--config".into(),
            "/tmp/alt.toml".into(),
            "sessions".into(),
            "kill".into(),
            "dev".into(),
        ])
        .expect("parses") else {
            panic!("expected sessions kill");
        };
        assert_eq!(config_path.as_deref(), Some("/tmp/alt.toml"));
    }

    #[test]
    fn cli_server_modes_reject_read_only_instead_of_dropping_it() {
        assert!(
            parse_cli_args(vec![
                "--session".into(),
                "dev".into(),
                "--read-only".into(),
                "--server".into(),
            ])
            .is_err()
        );
        assert!(
            parse_cli_args(vec![
                "--session".into(),
                "dev".into(),
                "--read-only".into(),
                "--fresh-server".into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn cli_split_rejects_a_mistyped_flag_rather_than_running_it() {
        // `--focu` reaching the shell as the command is worse than an error.
        assert!(parse_cli_args(vec!["split".into(), "--focu".into()]).is_err());
        let ParsedCli::Control(dashed) =
            parse_cli_args(vec!["split".into(), "--".into(), "--odd-command".into()])
                .expect("parses")
        else {
            panic!("expected control");
        };
        assert_eq!(
            dashed.request.command,
            control::ControlCommand::NewPane {
                command: Some("--odd-command".into()),
                argv: None,
                local_cwd: None,
                cwd: None,
                title: None,
                keep_open: false,
                focus: false,
                workspace: None,
                size: None,
                target: None,
                split_ratio: None,
                direction: None,
            }
        );
    }

    #[test]
    fn global_help_ignores_namespace_names_used_as_option_values() {
        for flag in ["--session", "--profile", "--cwd", "--config", "--socket"] {
            for value in [
                "record",
                "agents",
                "sessions",
                "worktrees",
                "ports",
                "extensions",
                "skill",
            ] {
                let args = [flag, value, "--help"].map(str::to_string).to_vec();
                assert!(
                    matches!(
                        parse_cli_args(args),
                        Ok(ParsedCli::Help { advanced: false })
                    ),
                    "{flag} {value}"
                );
            }
        }
        assert!(matches!(
            parse_cli_args(
                ["--session", "record", "record", "--help"]
                    .map(str::to_string)
                    .to_vec()
            ),
            Ok(ParsedCli::RecordHelp)
        ));
        assert!(matches!(
            parse_cli_args(
                ["split", "--title", "record", "--help"]
                    .map(str::to_string)
                    .to_vec()
            ),
            Ok(ParsedCli::Help { .. })
        ));
    }

    #[test]
    fn global_help_wins_when_an_option_value_is_missing() {
        for args in [
            vec!["--session", "--help"],
            vec!["--profile", "--help"],
            vec!["--server-start", "dev", "--help"],
            vec!["--session", "dev", "--server", "--help"],
            vec!["--session", "-h"],
            vec!["--profile", "--help", "--advanced"],
        ] {
            let advanced = args.contains(&"--advanced");
            assert!(
                matches!(parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect()),
                Ok(ParsedCli::Help { advanced: actual }) if actual == advanced),
                "{args:?}"
            );
        }

        // Someone who has already got the line wrong is exactly who is asking for help.
        for args in [
            vec!["attach", "--help"],
            vec!["--nope", "--help"],
            vec!["--socket", "-h"],
        ] {
            assert!(
                matches!(
                    parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect()),
                    Ok(ParsedCli::Help { .. })
                ),
                "help did not win in {args:?}"
            );
        }
    }

    fn expect_run(parsed: ParsedCli) -> CliArgs {
        match parsed {
            ParsedCli::Run(args) => args,
            other => panic!("expected run args, got {other:?}"),
        }
    }
}
