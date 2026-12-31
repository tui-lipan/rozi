//! Probe and optionally install rozi on a remote host before attach.

use crate::platform::command::quote_posix_arg;
use base64::Engine as _;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;

use crate::config::{RemoteConfig, RemoteInstallPolicy};
use crate::platform::command::program_exists;
use crate::release_app::ROZI;
use crate::session::protocol::{MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION};
use relswap::Downloader;
use url::Url;

use super::{
    RemoteTarget, ResolvedRemote, validate_remote_executable_token, validate_remote_target,
};

const INSTALL_NAME: &str = "rozi";
const RELEASE_REPO: &str = "tui-lipan/rozi";

/// Output retained from each stream of a bounded ssh or scp invocation.
const SSH_CAPTURE_LIMIT: usize = 64 * 1024;

/// Wall-clock budget for one bounded `ssh` or `scp` invocation.
///
/// `ConnectTimeout` bounds only the TCP connection, so a connected ssh whose remote command hangs
/// would otherwise run forever. The budget covers connecting, authenticating, and running the
/// command. Where ssh may prompt, it also covers the user's answer: on a client without connection
/// multiplexing, every invocation can authenticate again, and typing a password must not count as
/// remote latency. A disabled `ConnectTimeout` still gets a finite budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SshDeadline {
    connect_timeout_secs: u64,
    interactive: bool,
}

impl SshDeadline {
    /// The budget for an ssh built from `config` with its own `ConnectTimeout`.
    pub(crate) fn for_config(config: &RemoteConfig) -> Self {
        Self::new(config, config.connection_timeout_secs)
    }

    /// The budget for an ssh built from `config` with an explicit `ConnectTimeout`.
    fn new(config: &RemoteConfig, connect_timeout_secs: u64) -> Self {
        Self::with_prompts(
            connect_timeout_secs,
            super::askpass::SshPrompts::interactive().allows_prompt(config.batch_mode),
        )
    }

    /// `interactive` is whether this ssh may prompt at all, `batch_mode` included.
    pub(crate) fn with_prompts(connect_timeout_secs: u64, interactive: bool) -> Self {
        Self {
            connect_timeout_secs,
            interactive,
        }
    }

    /// A session command, POSIX probe, or other short remote command.
    pub(crate) fn command(self) -> std::time::Duration {
        let connect = if self.connect_timeout_secs == 0 {
            15
        } else {
            self.connect_timeout_secs
        };
        let base = std::time::Duration::from_secs(connect.saturating_add(30));
        if self.interactive {
            base.saturating_add(super::askpass::INTERACTIVE_AUTH_ALLOWANCE)
        } else {
            base
        }
    }

    /// A remote PowerShell command. PowerShell loads the CLR and compiles the path helper before
    /// it does any work, so cold or contended Windows hosts get more execution time.
    fn powershell(self) -> std::time::Duration {
        self.command()
            .saturating_add(std::time::Duration::from_secs(90))
    }

    /// An upload, allowed 64 KiB/s on top of [`Self::command`], up to 30 minutes overall.
    fn transfer(self, payload_bytes: u64) -> std::time::Duration {
        self.command()
            .saturating_add(std::time::Duration::from_secs(
                payload_bytes.div_ceil(64 * 1024),
            ))
            .min(std::time::Duration::from_secs(30 * 60))
    }
}

/// Run one ssh or scp within `timeout`, capturing up to 64 KiB of each output stream.
pub(crate) fn run_ssh_command(
    command: &mut Command,
    input: Option<Box<dyn Read + Send>>,
    timeout: std::time::Duration,
) -> io::Result<crate::platform::command::CommandOutput> {
    run_ssh_command_capturing(command, input, timeout, SSH_CAPTURE_LIMIT)
}

/// Like [`run_ssh_command`], with an explicit per-stream capture limit.
pub(crate) fn run_ssh_command_capturing(
    command: &mut Command,
    input: Option<Box<dyn Read + Send>>,
    timeout: std::time::Duration,
    capture_limit: usize,
) -> io::Result<crate::platform::command::CommandOutput> {
    // An ssh told it may prompt, with no UI to ask through, asks on the terminal itself.
    let asks_on_terminal = super::askpass::SshPrompts::interactive()
        == super::askpass::SshPrompts::Terminal
        && command.get_args().any(|arg| arg == "BatchMode=no");
    // The isolated hung-ssh tests check the actual budget passed by each caller, then
    // exercise the same kill and reap path without waiting out the execution allowance.
    #[cfg(all(test, unix))]
    let timeout = match std::env::var("ROZI_SSH_CASE").as_deref() {
        Ok("hang" | "list_hang") => {
            assert_eq!(timeout, std::time::Duration::from_secs(31));
            std::time::Duration::from_secs(1)
        }
        _ => timeout,
    };
    let output = crate::platform::command::run_bounded_ssh_command(
        command,
        input,
        timeout,
        capture_limit,
        asks_on_terminal,
    )?;
    if output.timed_out {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "ssh command timed out",
        ));
    }
    Ok(output)
}

/// Result of probing a remote host for a usable rozi binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeResult {
    /// Compatible binary found at this remote path.
    Found {
        path: String,
        protocol_max: u32,
        protocol_min: u32,
    },
    /// No binary, or none whose protocol range overlaps ours.
    Missing { detail: String },
}

/// Decision after applying install policy to a probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallDecision {
    Use {
        path: String,
    },
    /// Install without asking (`install = "always"` on a TTY).
    Install,
    /// Ask on stdin before installing (`install = "prompt"` on a TTY).
    Ask,
    Fail {
        message: String,
    },
}

/// Fixed probe script run over ssh. Emits machine-readable lines; never trusts output as argv.
///
/// Used for POSIX remotes. Windows sshd uses the PowerShell counterpart below.
///
/// A `sh` that belongs to Git for Windows or Cygwin names its platform and stops: the PowerShell
/// probe is the one that finds a Windows binary.
const PROBE_SCRIPT: &str = r#"
set -e
platform=$(uname -s 2>/dev/null || echo unknown)
printf 'platform=%s\n' "$platform"
case "$platform" in
  MINGW*|MSYS*|CYGWIN*|Windows*) exit 0 ;;
esac
printf 'machine=%s\n' "$(uname -m 2>/dev/null || echo unknown)"
try_bin() {
  bin="$1"
  reported="${2:-}"
  if [ -x "$bin" ] || command -v "$bin" >/dev/null 2>&1; then
    resolved=$(command -v "$bin" 2>/dev/null || echo "$bin")
    if [ -x "$resolved" ]; then
      out=$("$resolved" --version 2>/dev/null || true)
      printf 'candidate=%s\n' "${reported:-$resolved}"
      # Flatten version output to a single line for the report, keep protocol_* keys separate.
      printf 'version_line=%s\n' "$(printf '%s' "$out" | tr '\n' ' ')"
      printf '%s\n' "$out" | while IFS= read -r line; do
        case "$line" in
          protocol_min=*) printf '%s\n' "$line" ;;
          protocol_max=*) printf '%s\n' "$line" ;;
        esac
      done
      if "$resolved" --help 2>/dev/null | grep -q -- '--remote'; then
        printf 'speaks_remote=1\n'
      else
        printf 'speaks_remote=0\n'
      fi
    fi
  fi
}
if [ -n "${ROZI_PROBE_BIN:-}" ]; then
  try_bin "$ROZI_PROBE_BIN"
fi
try_bin rozi
try_bin "$HOME/.local/bin/rozi"
try_bin "$HOME/.cargo/bin/rozi"
try_bin /opt/homebrew/bin/rozi
try_bin /usr/local/bin/rozi
try_bin /usr/bin/rozi
try_bin "$HOME/bin/rozi"
try_bin "$HOME/.nix-profile/bin/rozi"
if [ -n "${XDG_DATA_HOME:-}" ] && [ "${XDG_DATA_HOME#/}" != "$XDG_DATA_HOME" ]; then
  data_home="$XDG_DATA_HOME"
else
  data_home="$HOME/.local/share"
fi
managed_root="$data_home/rozi/remote"
printf 'home=%s\n' "$HOME"
printf 'managed_root=%s\n' "$managed_root"
for managed in "$managed_root/"*/rozi; do
  [ -e "$managed" ] || continue
  try_bin "$managed"
done
printf 'probe_done=1\n'
"#;

/// [`PROBE_SCRIPT`] for a host whose `binary_path` is configured, which only needs its shell family.
const FAMILY_PROBE_SCRIPT: &str =
    "printf 'platform=%s\\nprobe_done=1\\n' \"$(uname -s 2>/dev/null || echo unknown)\"\n";

/// PowerShell counterpart of [`FAMILY_PROBE_SCRIPT`].
const WINDOWS_FAMILY_PROBE_SCRIPT: &str = "if ([System.Environment]::OSVersion.Platform -eq [System.PlatformID]::Win32NT) { Write-Output 'platform=windows' }";

/// PowerShell counterpart of [`PROBE_SCRIPT`] for a Windows remote host. Emits the same fixed keys
/// the POSIX probe does; [`parse_probe_output`] handles both. Never treats binary output as code.
const WINDOWS_PROBE_SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
Add-Type -TypeDefinition @'
using System.Text;
using System.Runtime.InteropServices;
public static class RoziLongPathName {
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  public static extern uint GetLongPathName(string shortPath, StringBuilder longPath, uint bufferLength);
}
'@ -ErrorAction SilentlyContinue
function Get-RoziLongPath($path) {
  $buffer = New-Object System.Text.StringBuilder 32768
  $length = [RoziLongPathName]::GetLongPathName($path, $buffer, [uint32]$buffer.Capacity)
  if ($length -gt 0 -and $length -lt $buffer.Capacity) { return $buffer.ToString() }
  return $path
}
Write-Output "platform=windows"
$arch = $env:PROCESSOR_ARCHITECTURE
if (-not $arch) { $arch = 'unknown' }
Write-Output "machine=$arch"
function Try-Bin($bin, $reported = $null) {
  $resolved = $null
  if (Test-Path -LiteralPath $bin -PathType Leaf) {
    $resolved = (Resolve-Path -LiteralPath $bin).Path
  } else {
    $cmd = Get-Command $bin -ErrorAction SilentlyContinue
    if ($cmd) { $resolved = $cmd.Source }
  }
  if (-not $resolved) { return }
  $resolved = Get-RoziLongPath $resolved
  $out = & $resolved --version 2>$null
  if (-not $reported) { $reported = $resolved }
  Write-Output "candidate=$reported"
  $flat = ($out -join ' ')
  Write-Output "version_line=$flat"
  foreach ($line in $out) {
    if ($line -match '^protocol_min=') { Write-Output $line }
    if ($line -match '^protocol_max=') { Write-Output $line }
  }
  $help = & $resolved --help 2>$null
  if ($help -match '--remote') { Write-Output 'speaks_remote=1' } else { Write-Output 'speaks_remote=0' }
}
if ($env:ROZI_PROBE_BIN) { Try-Bin $env:ROZI_PROBE_BIN }
Try-Bin 'rozi.exe'
Try-Bin (Join-Path $env:USERPROFILE '.local\bin\rozi.exe')
Try-Bin (Join-Path $env:USERPROFILE '.cargo\bin\rozi.exe')
$dataHome = $env:LOCALAPPDATA
if (-not $dataHome) { $dataHome = Join-Path $env:USERPROFILE '.local\share' }
$legacyRoot = Join-Path $dataHome 'rozi\remote'
$managedRoot = Join-Path $legacyRoot 'versions'
Write-Output "home=$env:USERPROFILE"
Write-Output "managed_root=$managedRoot"
Get-ChildItem -LiteralPath $managedRoot, $legacyRoot -Directory | ForEach-Object {
  Try-Bin (Join-Path $_.FullName 'rozi.exe')
}
Write-Output "probe_done=1"
"#;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProbeReport {
    pub platform: String,
    pub machine: String,
    /// Shell family detected from the remote host, kept separate from the client OS.
    pub(crate) family: Option<RemoteFamily>,
    pub candidates: Vec<ProbeCandidate>,
    /// The remote user's home directory, so a path under it can be shown as `~`.
    pub(crate) home: Option<String>,
    /// Where managed installs live on this host, resolved by the remote shell: the directory an
    /// install would write to, rather than the expression that picks it.
    pub(crate) managed_root: Option<String>,
}

impl ProbeReport {
    pub(crate) fn remote_family(&self) -> RemoteFamily {
        self.family
            .unwrap_or_else(|| family_from_os(&normalize_os(&self.platform)))
    }

    fn install_plan(&self) -> InstallPlan {
        InstallPlan {
            downloads: normalize_os(&self.platform) != normalize_os(std::env::consts::OS)
                || normalize_arch(&self.machine) != normalize_arch(std::env::consts::ARCH),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeCandidate {
    pub path: String,
    pub speaks_remote: bool,
    pub version_line: String,
    pub protocol_min: Option<u32>,
    pub protocol_max: Option<u32>,
}

/// Parse fixed-key probe stdout into a report (pure; safe for unit tests).
pub fn parse_probe_output(stdout: &str) -> ProbeReport {
    let mut report = ProbeReport::default();
    let mut pending_path: Option<String> = None;
    let mut pending_version = String::new();
    let mut pending_remote = false;
    let mut pending_min: Option<u32> = None;
    let mut pending_max: Option<u32> = None;
    let flush = |report: &mut ProbeReport,
                 path: &mut Option<String>,
                 version: &mut String,
                 remote: &mut bool,
                 min: &mut Option<u32>,
                 max: &mut Option<u32>| {
        if let Some(path) = path.take() {
            report.candidates.push(ProbeCandidate {
                path,
                speaks_remote: *remote,
                version_line: std::mem::take(version),
                protocol_min: min.take(),
                protocol_max: max.take(),
            });
            *remote = false;
        }
    };
    for line in stdout.lines() {
        if let Some(value) = line.strip_prefix("platform=") {
            report.platform = value.to_string();
        } else if let Some(value) = line.strip_prefix("machine=") {
            report.machine = value.to_string();
        } else if let Some(value) = line.strip_prefix("home=") {
            report.home = Some(value.to_string()).filter(|home| !home.is_empty());
        } else if let Some(value) = line.strip_prefix("managed_root=") {
            report.managed_root = Some(value.to_string()).filter(|root| !root.is_empty());
        } else if let Some(value) = line.strip_prefix("candidate=") {
            flush(
                &mut report,
                &mut pending_path,
                &mut pending_version,
                &mut pending_remote,
                &mut pending_min,
                &mut pending_max,
            );
            pending_path = Some(value.to_string());
        } else if let Some(value) = line.strip_prefix("version_line=") {
            pending_version = value.to_string();
        } else if let Some(value) = line.strip_prefix("protocol_min=") {
            pending_min = value.trim().parse().ok();
        } else if let Some(value) = line.strip_prefix("protocol_max=") {
            pending_max = value.trim().parse().ok();
        } else if let Some(value) = line.strip_prefix("speaks_remote=") {
            pending_remote = value.trim() == "1";
        }
    }
    flush(
        &mut report,
        &mut pending_path,
        &mut pending_version,
        &mut pending_remote,
        &mut pending_min,
        &mut pending_max,
    );
    report.family = match normalize_os(&report.platform).as_str() {
        "windows" => Some(RemoteFamily::Windows),
        "linux" | "macos" | "freebsd" | "openbsd" | "netbsd" => Some(RemoteFamily::Posix),
        _ => None,
    };
    report
}

/// Choose the best compatible candidate. Requires an advertised protocol range that overlaps ours.
///
/// Among compatible candidates, the one running this client's exact version wins, then the newest
/// release, then any other (one whose version line does not parse). Ties keep probe order, so a
/// configured `ROZI_PROBE_BIN` and `PATH` come before the fixed install locations. The server a
/// proxy autostarts runs the proxy's own binary, so the exact version, when the host has it, is
/// also what new sessions run.
pub fn select_compatible(report: &ProbeReport) -> ProbeResult {
    let mut saw_remote = false;
    let mut saw_without_range = false;
    let mut best: Option<(CandidateRank, &ProbeCandidate, u32, u32)> = None;
    for candidate in &report.candidates {
        if !candidate.speaks_remote {
            continue;
        }
        saw_remote = true;
        let (Some(protocol_max), Some(protocol_min)) =
            (candidate.protocol_max, candidate.protocol_min)
        else {
            saw_without_range = true;
            continue;
        };
        if crate::session::protocol::negotiate_protocol(
            PROTOCOL_VERSION,
            MIN_SUPPORTED_PROTOCOL,
            protocol_max,
            protocol_min,
        )
        .is_err()
        {
            continue;
        }
        let rank = CandidateRank::of(candidate);
        if best.as_ref().is_none_or(|(held, ..)| rank > *held) {
            best = Some((rank, candidate, protocol_max, protocol_min));
        }
    }
    if let Some((_, candidate, protocol_max, protocol_min)) = best {
        return ProbeResult::Found {
            path: candidate.path.clone(),
            protocol_max,
            protocol_min,
        };
    }
    ProbeResult::Missing {
        detail: if report.candidates.is_empty() {
            "no rozi binary found on the remote host".to_string()
        } else if saw_without_range {
            // `saw_without_range` is only ever set inside a `speaks_remote` candidate, so it always
            // implies `saw_remote` — a `saw_without_range && !saw_remote` arm here would be dead.
            "remote rozi found but does not advertise a protocol range (upgrade it, or set binary_path / install)"
                .to_string()
        } else if saw_remote {
            "remote rozi protocol range does not overlap this client".to_string()
        } else {
            "remote rozi binaries are too old for --remote (need a build that speaks --remote-serve)"
                .to_string()
        },
    }
}

/// How strongly [`select_compatible`] prefers a compatible candidate; a greater rank wins.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CandidateRank {
    /// The version line does not name a release rozi can read.
    Unversioned,
    /// Another release, ordered by version.
    Release(semver::Version),
    /// This client's exact version.
    Exact,
}

impl CandidateRank {
    fn of(candidate: &ProbeCandidate) -> Self {
        match candidate_version(&candidate.version_line) {
            Some(version)
                if semver::Version::parse(env!("CARGO_PKG_VERSION")).ok()
                    == Some(version.clone()) =>
            {
                Self::Exact
            }
            Some(version) => Self::Release(version),
            None => Self::Unversioned,
        }
    }
}

/// The release a probed binary reports: the word after `rozi` that opens its `--version` output.
fn candidate_version(version_line: &str) -> Option<semver::Version> {
    let mut words = version_line.split_whitespace();
    (words.next()? == "rozi")
        .then(|| words.next())
        .flatten()
        .and_then(|word| semver::Version::parse(word).ok())
}

/// Apply install policy. `interactive` is false for non-TTY / CI — then we never mutate the host.
pub fn decide_install(
    probe: &ProbeResult,
    policy: RemoteInstallPolicy,
    interactive: bool,
) -> InstallDecision {
    match probe {
        ProbeResult::Found { path, .. } => InstallDecision::Use { path: path.clone() },
        ProbeResult::Missing { detail } => match policy {
            RemoteInstallPolicy::Never => InstallDecision::Fail {
                message: format!(
                    "{detail}; set [remote] install = \"prompt\" or install rozi on the remote host"
                ),
            },
            RemoteInstallPolicy::Always if interactive => InstallDecision::Install,
            RemoteInstallPolicy::Prompt if interactive => InstallDecision::Ask,
            RemoteInstallPolicy::Always | RemoteInstallPolicy::Prompt => InstallDecision::Fail {
                message: format!(
                    "{detail}; non-interactive --remote will not install on the remote host (run interactively or set binary_path / install = \"always\" on a TTY)"
                ),
            },
        },
    }
}

/// Run the probe over a short-lived ssh command. A shell-safe `binary_path` short-circuits with our
/// protocol range; unsafe configured tokens are rejected before any remote command is spawned.
pub fn probe_remote_report(
    target: &RemoteTarget,
    config: &RemoteConfig,
) -> Result<ProbeReport, String> {
    probe_remote_report_with_connect_timeout(target, config, config.connection_timeout_secs)
}

fn probe_remote_report_with_connect_timeout(
    target: &RemoteTarget,
    config: &RemoteConfig,
    connect_timeout_secs: u64,
) -> Result<ProbeReport, String> {
    validate_remote_target(target)?;
    let resolved = ResolvedRemote::resolve(target, config);
    if let Some(path) = &resolved.binary_path {
        validate_remote_executable_token(path)?;
    }
    if !program_exists("ssh") {
        return Err("ssh was not found on PATH (required for --remote)".to_string());
    }
    let probe =
        |posix, windows| run_host_probe(&resolved, config, connect_timeout_secs, posix, windows);
    if let Some(path) = &resolved.binary_path {
        let family = probe(FAMILY_PROBE_SCRIPT, WINDOWS_FAMILY_PROBE_SCRIPT)?.remote_family();
        return Ok(configured_binary_path_report(
            path.clone(),
            family,
            normalize_os(std::env::consts::OS),
            local_uname_machine(),
        ));
    }
    probe(PROBE_SCRIPT, WINDOWS_PROBE_SCRIPT)
}

fn configured_binary_path_report(
    path: String,
    family: RemoteFamily,
    client_platform: String,
    client_machine: String,
) -> ProbeReport {
    ProbeReport {
        // `binary_path` skips OS/architecture discovery. These fields remain client-derived for
        // diagnostics, so the remote shell family must be carried independently.
        platform: if family == RemoteFamily::Windows {
            "windows".to_string()
        } else {
            client_platform
        },
        machine: client_machine,
        family: Some(family),
        candidates: vec![ProbeCandidate {
            path,
            speaks_remote: true,
            version_line: String::new(),
            protocol_min: Some(MIN_SUPPORTED_PROTOCOL),
            protocol_max: Some(PROTOCOL_VERSION),
        }],
        home: None,
        managed_root: None,
    }
}

/// Remote sshd default-shell family, chosen up front so the probe/install scripts target the right
/// interpreter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum RemoteFamily {
    Posix,
    Windows,
}

/// Run `posix` with the host's `sh`, or `windows` with its PowerShell when the host is Windows.
///
/// Each interpreter is named explicitly, so the login shell never matters: not the one a POSIX user
/// picked, nor whether OpenSSH for Windows starts cmd.exe or PowerShell. `sh` goes first, so a POSIX
/// host answers everything in a single command; on Windows it is normally unknown and fails at once.
/// Output is parsed with fixed keys and never treated as argv.
fn run_host_probe(
    resolved: &ResolvedRemote,
    config: &RemoteConfig,
    connect_timeout_secs: u64,
    posix: &str,
    windows: &str,
) -> Result<ProbeReport, String> {
    let deadline = SshDeadline::new(config, connect_timeout_secs);
    let run = |argv: &[&str], input, timeout| {
        run_probe_command(resolved, config, connect_timeout_secs, argv, input, timeout)
    };
    let posix_failure = match run(&["sh", "-s"], Some(posix), deadline.command()) {
        Ok(stdout) => {
            let mut report = parse_probe_output(&stdout);
            let finished = stdout.lines().any(|line| line.trim() == "probe_done=1");
            if finished && report.remote_family() == RemoteFamily::Posix {
                report.family = Some(RemoteFamily::Posix);
                return Ok(report);
            }
            None
        }
        // ssh itself failed or timed out: PowerShell would only wait out the same timeout again.
        Err(error) if error.ssh_failed => return Err(error.message),
        Err(error) => Some(error.message),
    };
    // PowerShell's `-Command -` truncates a multi-line script read from stdin (only the first
    // statements run) over OpenSSH-for-Windows; `-EncodedCommand` runs the whole thing and needs no
    // stdin.
    let encoded = encode_powershell_command(windows);
    let argv = [
        "powershell",
        "-NoProfile",
        "-NonInteractive",
        "-EncodedCommand",
        &encoded,
    ];
    let powershell =
        run(&argv, None, deadline.powershell()).map(|stdout| parse_probe_output(&stdout));
    match powershell {
        Ok(report) if report.family == Some(RemoteFamily::Windows) => Ok(report),
        Err(error) if error.ssh_failed => Err(error.message),
        _ => Err(posix_failure.unwrap_or_else(|| {
            format!(
                "remote shell probe of {} found neither PowerShell nor a POSIX shell",
                resolved.host
            )
        })),
    }
}

struct ProbeError {
    message: String,
    /// ssh is at fault rather than the probed command: it exited 255 (connect, auth, host key), or
    /// never came back.
    ssh_failed: bool,
}

/// Run a remote `argv` over ssh, with `input` as its stdin, and return its stdout.
fn run_probe_command(
    resolved: &ResolvedRemote,
    config: &RemoteConfig,
    connect_timeout_secs: u64,
    argv: &[&str],
    input: Option<&str>,
    timeout: std::time::Duration,
) -> Result<String, ProbeError> {
    let mut command = ssh_base_command_with_connect_timeout(resolved, config, connect_timeout_secs);
    append_ssh_destination(&mut command, resolved);
    command.args(argv);
    let input = input.map(|script| {
        Box::new(io::Cursor::new(script.as_bytes().to_vec())) as Box<dyn Read + Send>
    });
    let output = run_ssh_command(&mut command, input, timeout).map_err(|err| ProbeError {
        message: format!("failed to probe {}: {err}", resolved.host),
        ssh_failed: true,
    })?;
    if output.status != Some(0) {
        return Err(ProbeError {
            message: format!(
                "probe of {} failed: {}",
                resolved.host,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            ssh_failed: output.status == Some(crate::platform::command::SSH_FAILURE_STATUS),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Shell startup entry point. Non-interactive invocations never install implicitly.
pub fn ensure_remote_binary(
    target: &RemoteTarget,
    config: &RemoteConfig,
    interactive: bool,
) -> Result<String, String> {
    ensure_with_confirmation(target, config, interactive, |report, ask| {
        if !ask {
            return Ok(Some(InstallReport::unseen(report)));
        }
        let host = ResolvedRemote::resolve(target, config).ssh_destination();
        let destination = install_destination(report);
        let mut stderr = io::stderr().lock();
        write!(
            stderr,
            "rozi: install compatible Rozi on {host} at {destination}? [y/N] "
        )
        .map_err(|error| error.to_string())?;
        stderr.flush().map_err(|error| error.to_string())?;
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .map_err(|error| error.to_string())?;
        let accepted = matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        Ok(accepted.then(|| InstallReport::unseen(report)))
    })
}

/// One thing done to install rozi on a host, in the order they happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallStep {
    Download,
    Copy,
    Check,
}

/// Which steps an install takes, known before it is agreed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstallPlan {
    /// The host runs another platform, so this machine's own rozi will not do.
    pub downloads: bool,
}

impl InstallPlan {
    pub fn steps(self) -> impl Iterator<Item = InstallStep> {
        self.downloads
            .then_some(InstallStep::Download)
            .into_iter()
            .chain([InstallStep::Copy, InstallStep::Check])
    }
}

/// Tells the dialog an install was accepted in how far it has got.
#[derive(Clone)]
struct InstallReport {
    asked: super::askpass::Asked,
    plan: InstallPlan,
}

impl InstallReport {
    /// For an install that no dialog shows.
    fn unseen(report: &ProbeReport) -> Self {
        Self {
            asked: super::askpass::Asked::unasked(),
            plan: report.install_plan(),
        }
    }

    fn reached(&self, step: InstallStep) {
        self.asked
            .advanced(self.plan.steps().position(|taken| taken == step));
    }

    fn meter(&self) -> TransferMeter {
        TransferMeter {
            asked: self.asked.clone(),
            told: std::sync::Mutex::new(None),
        }
    }
}

/// Reports the bytes of one transfer, no more often than a bar can show.
struct TransferMeter {
    asked: super::askpass::Asked,
    told: std::sync::Mutex<Option<std::time::Instant>>,
}

const TRANSFER_REPORT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

impl relswap::ProgressObserver for TransferMeter {
    fn advance(&self, done: u64, total: Option<u64>) {
        let Some(total) = total.filter(|_| crate::platform::progress::worth_drawing(total)) else {
            return;
        };
        let mut told = self
            .told
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if done < total && told.is_some_and(|told| told.elapsed() < TRANSFER_REPORT_INTERVAL) {
            return;
        }
        *told = Some(std::time::Instant::now());
        self.asked.progressed(done, total);
    }
}

/// A file on its way to a host. What was read of it is what ssh has taken, which runs ahead of
/// what arrived by no more than ssh buffers.
struct MeteredFile {
    file: std::fs::File,
    meter: TransferMeter,
    done: u64,
    total: u64,
}

impl Read for MeteredFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read(buffer)?;
        self.done += read as u64;
        relswap::ProgressObserver::advance(&self.meter, self.done, Some(self.total));
        Ok(read)
    }
}

/// Explicit TUI connections may install; background discovery uses the read-only resolver.
pub(crate) fn ensure_remote_binary_in_ui(
    target: &RemoteTarget,
    config: &RemoteConfig,
    probe_epoch: Option<u64>,
) -> Result<String, String> {
    let mut installing = None;
    let result = ensure_with_confirmation(target, config, true, |report, ask| {
        let accepted = if ask {
            let host = ResolvedRemote::resolve(target, config).ssh_destination();
            let plan = report.install_plan();
            let asked = super::askpass::confirm_install(
                format!(
                    "Host: {host}\nDestination: {}\nVersion: {}",
                    install_destination(report),
                    env!("CARGO_PKG_VERSION")
                ),
                probe_epoch,
                plan,
            )?;
            asked.accepted().then_some(InstallReport { asked, plan })
        } else {
            Some(InstallReport::unseen(report))
        };
        // The copy that follows can take a while on a slow link; the host says so meanwhile.
        if accepted.is_some() {
            installing.clone_from(&accepted);
            super::askpass::report_install(target, true);
        }
        Ok(accepted)
    });
    if let Some(report) = installing {
        super::askpass::report_install(target, false);
        let outcome = result.as_ref().map(|_| ()).map_err(Clone::clone);
        report.asked.installed(target, probe_epoch, outcome);
    }
    result
}

/// Where an install onto this host would write, as the confirmation shows it: the directory the
/// remote shell resolved, with the home directory folded to `~`. A probe that did not report one
/// falls back to the expression the installer evaluates.
fn install_destination(report: &ProbeReport) -> String {
    let version = env!("CARGO_PKG_VERSION");
    let family = report.remote_family();
    let Some(root) = report.managed_root.as_deref() else {
        return match family {
            RemoteFamily::Windows => {
                format!(r"%LOCALAPPDATA%\rozi\remote\versions\{version}\rozi.exe")
            }
            RemoteFamily::Posix => format!(
                "${{XDG_DATA_HOME:-$HOME/.local/share}}/rozi/remote/{version}/{INSTALL_NAME}"
            ),
        };
    };
    let path = match family {
        RemoteFamily::Windows => format!(r"{}\{version}\rozi.exe", root.trim_end_matches('\\')),
        RemoteFamily::Posix => format!("{}/{version}/{INSTALL_NAME}", root.trim_end_matches('/')),
    };
    match report.home.as_deref() {
        Some(home) => fold_home(&path, home, family),
        None => path,
    }
}

/// `path` with a leading `home` written as `~`. Windows paths compare case-insensitively, as the
/// filesystem does; a root home is left alone, since every path is under it.
fn fold_home(path: &str, home: &str, family: RemoteFamily) -> String {
    let separator = match family {
        RemoteFamily::Windows => '\\',
        RemoteFamily::Posix => '/',
    };
    let home = home.trim_end_matches(separator);
    if home.is_empty() || !path.is_char_boundary(home.len()) {
        return path.to_string();
    }
    let (head, rest) = path.split_at(home.len());
    let same = match family {
        RemoteFamily::Windows => head.eq_ignore_ascii_case(home),
        RemoteFamily::Posix => head == home,
    };
    if same && rest.starts_with(separator) {
        format!("~{rest}")
    } else {
        path.to_string()
    }
}

fn ensure_with_confirmation(
    target: &RemoteTarget,
    config: &RemoteConfig,
    interactive: bool,
    confirm: impl FnOnce(&ProbeReport, bool) -> Result<Option<InstallReport>, String>,
) -> Result<String, String> {
    if let Ok(path) = std::env::var("ROZI_REMOTE_BINARY") {
        let local = Path::new(&path);
        if !local.is_file() {
            return Err(format!("ROZI_REMOTE_BINARY={path} is not a regular file"));
        }
        let report = probe_remote_report(target, config)?;
        verify_override_targets_remote(local, &report)?;
        let family = report.remote_family();
        let unseen = InstallReport::unseen(&report);
        let path = install_bytes(target, config, local, &[], family, &unseen)?;
        return verify_installed(target, config, path);
    }
    if let Some(path) = super::binary::cached(target, config) {
        return Ok(path.path);
    }
    let report = probe_remote_report(target, config)?;
    let decision = decide_install(&select_compatible(&report), config.install, interactive);
    let ask = match decision {
        InstallDecision::Use { path } => {
            let family = report.remote_family();
            return super::binary::remember_probed(target, config, path, family)
                .map(|binary| binary.path);
        }
        InstallDecision::Fail { message } => return Err(message),
        InstallDecision::Install => false,
        InstallDecision::Ask => true,
    };
    let Some(progress) = confirm(&report, ask)? else {
        return Err(format!(
            "remote installation cancelled for {}",
            target.display_label()
        ));
    };
    let path = install_for_platforms(target, config, &report, &progress).map_err(|error| {
        if error.starts_with("remote install") {
            error
        } else {
            format!("remote install failed: {error}")
        }
    })?;
    progress.reached(InstallStep::Check);
    verify_installed(target, config, path)
}

fn verify_installed(
    target: &RemoteTarget,
    config: &RemoteConfig,
    path: String,
) -> Result<String, String> {
    super::binary::invalidate(target, config);
    let report = probe_remote_report(target, config)?;
    let family = report.remote_family();
    let candidates = report
        .candidates
        .iter()
        .map(|candidate| candidate.path.clone())
        .collect::<Vec<_>>();
    let installed = ProbeReport {
        candidates: report
            .candidates
            .into_iter()
            .filter(|candidate| same_remote_path(&candidate.path, &path, family))
            .collect(),
        ..report
    };
    match select_compatible(&installed) {
        ProbeResult::Found { path, .. } => {
            super::binary::remember_probed(target, config, path, family).map(|binary| binary.path)
        }
        ProbeResult::Missing { detail } => Err(format!(
            "installed Rozi at {path:?} could not be verified on the remote host: {detail}; probe candidates: {candidates:?}"
        )),
    }
}

fn same_remote_path(left: &str, right: &str, family: RemoteFamily) -> bool {
    match family {
        RemoteFamily::Posix => left == right,
        RemoteFamily::Windows => left
            .replace('/', "\\")
            .eq_ignore_ascii_case(&right.replace('/', "\\")),
    }
}

fn install_for_platforms(
    target: &RemoteTarget,
    config: &RemoteConfig,
    report: &ProbeReport,
    progress: &InstallReport,
) -> Result<String, String> {
    let remote_os = normalize_os(&report.platform);
    let remote_arch = normalize_arch(&report.machine);

    if remote_os == "unknown" || remote_arch == "unknown" {
        return Err(
            "remote probe did not report platform/machine; cannot choose an install artifact"
                .to_string(),
        );
    }

    let family = family_from_os(&remote_os);
    if !report.install_plan().downloads {
        let local = crate::platform::paths::rozi_executable()
            .map_err(|err| format!("cannot locate local rozi for install: {err}"))?;
        let companions = if family == RemoteFamily::Windows {
            windows_companions_beside(&local)?
        } else {
            Vec::new()
        };
        return install_bytes(target, config, &local, &companions, family, progress);
    }

    let triple = rustc_target(&remote_os, &remote_arch).ok_or_else(|| {
        format!(
            "no release artifact mapping for remote platform {remote_os}/{remote_arch}; set binary_path or ROZI_REMOTE_BINARY"
        )
    })?;
    let version = env!("CARGO_PKG_VERSION");
    let (_download_dir, local_artifact) =
        download_release_binary(triple, version, progress.meter())?;
    let companions = if family == RemoteFamily::Windows {
        windows_companions_beside(&local_artifact)?
    } else {
        Vec::new()
    };
    install_bytes(
        target,
        config,
        &local_artifact,
        &companions,
        family,
        progress,
    )
}

pub(crate) fn family_from_os(os: &str) -> RemoteFamily {
    if os == "windows" {
        RemoteFamily::Windows
    } else {
        RemoteFamily::Posix
    }
}

/// Stream `local` onto the remote and return the installed path.
///
/// The payload is staged and executed before it is moved into Rozi's private, versioned runtime
/// directory. The returned path is the resolved path reported by the remote host.
fn install_bytes(
    target: &RemoteTarget,
    config: &RemoteConfig,
    local: &Path,
    companions: &[PathBuf],
    family: RemoteFamily,
    progress: &InstallReport,
) -> Result<String, String> {
    progress.reached(InstallStep::Copy);
    if !local.is_file() {
        return Err(format!(
            "refusing to install non-regular file {}",
            local.display()
        ));
    }
    let resolved = ResolvedRemote::resolve(target, config);
    if !program_exists("ssh") {
        return Err("ssh was not found on PATH (required for --remote install)".to_string());
    }
    match family {
        RemoteFamily::Posix => install_bytes_posix(&resolved, config, local, progress),
        RemoteFamily::Windows => {
            install_bytes_windows(&resolved, config, local, companions, progress)
        }
    }
}

/// How the reasons begin for which a copy that arrived was turned down.
const COPY_UNUSABLE: &str = "the copied rozi";

/// Stream the binary onto a POSIX remote, validate it in place, then atomically activate it.
fn install_bytes_posix(
    resolved: &ResolvedRemote,
    config: &RemoteConfig,
    local: &Path,
    progress: &InstallReport,
) -> Result<String, String> {
    let version = env!("CARGO_PKG_VERSION");
    let script = format!(
        r#"set -e
if [ -n "${{XDG_DATA_HOME:-}}" ] && [ "${{XDG_DATA_HOME#/}}" != "$XDG_DATA_HOME" ]; then
  data_home="$XDG_DATA_HOME"
else
  data_home="$HOME/.local/share"
fi
dir="$data_home/rozi/remote/{version}"
final="$dir/{INSTALL_NAME}"
mkdir -p "$dir"
if [ -L "$final" ] || {{ [ -e "$final" ] && [ ! -f "$final" ]; }}; then
  printf '%s is not a regular file\n' "$final" >&2
  exit 1
fi
tmp=$(mktemp "$dir/.rozi.install.XXXXXX")
trap 'rm -f "$tmp"' EXIT HUP INT TERM
cat > "$tmp"
chmod 755 "$tmp"
out=$("$tmp" --version 2>/dev/null) || {{ printf '{COPY_UNUSABLE} does not run on the host\n' >&2; exit 1; }}
protocol_min=$(printf '%s\n' "$out" | sed -n 's/^protocol_min=//p' | sed -n '1p')
protocol_max=$(printf '%s\n' "$out" | sed -n 's/^protocol_max=//p' | sed -n '1p')
case "$protocol_min:$protocol_max" in *[!0-9:]*|:|*:|:*)
  printf '{COPY_UNUSABLE} does not say which protocols it speaks\n' >&2
  exit 1
esac
if [ "$protocol_max" -lt {MIN_SUPPORTED_PROTOCOL} ] || [ "$protocol_min" -gt {PROTOCOL_VERSION} ]; then
  printf '{COPY_UNUSABLE} speaks protocols %s to %s, which this one does not\n' "$protocol_min" "$protocol_max" >&2
  exit 1
fi
if ! "$tmp" --help 2>/dev/null | grep -q -- '--remote'; then
  printf '{COPY_UNUSABLE} does not support remote connections\n' >&2
  exit 1
fi
mv -f "$tmp" "$final"
printf 'installed=%s\n' "$final"
"#
    );
    let mut command = ssh_base_command(resolved, config);
    append_ssh_destination(&mut command, resolved);
    // OpenSSH joins argv with spaces before the remote shell parses it.
    command.arg("sh").arg("-c").arg(quote_posix_arg(&script));
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let file = std::fs::File::open(local)
        .map_err(|err| format!("cannot read {}: {err}", local.display()))?;
    let payload_bytes = file
        .metadata()
        .map_err(|err| format!("cannot stat {}: {err}", local.display()))?
        .len();
    let upload = MeteredFile {
        file,
        meter: progress.meter(),
        done: 0,
        total: payload_bytes,
    };
    let output = run_ssh_command(
        &mut command,
        Some(Box::new(upload)),
        SshDeadline::for_config(config).transfer(payload_bytes),
    )
    .map_err(|err| format!("remote install failed: {err}"))?;
    if output.status != Some(0) {
        let reason = String::from_utf8_lossy(&output.stderr);
        if reason.contains(COPY_UNUSABLE) {
            progress.reached(InstallStep::Check);
        }
        return Err(format!("remote install failed: {}", reason.trim()));
    }
    parse_installed_path(&String::from_utf8_lossy(&output.stdout))
}

/// Install onto a Windows remote in two steps: `scp` the bundle to a temporary directory (SFTP
/// has real flow control), then a small no-stdin `powershell -EncodedCommand` that moves it into
/// Rozi's private managed-runtime directory.
///
/// Streaming the binary through a command's stdin — as the POSIX path does — deadlocks on
/// OpenSSH-for-Windows once the data exceeds the channel's stdin buffer (a real ~11 MB binary hangs
/// hard). `scp` sidesteps that entirely.
fn install_bytes_windows(
    resolved: &ResolvedRemote,
    config: &RemoteConfig,
    local: &Path,
    companions: &[PathBuf],
    progress: &InstallReport,
) -> Result<String, String> {
    if !program_exists("scp") {
        return Err("scp was not found on PATH (required to install onto a Windows remote)".into());
    }
    let temp_name = windows_temp_name();
    let staging = tempfile::tempdir().map_err(|err| format!("stage Windows upload: {err}"))?;
    let upload = staging.path().join(&temp_name);
    std::fs::create_dir(&upload).map_err(|err| format!("stage Windows upload: {err}"))?;
    let mut hashes = Vec::new();
    let mut payload_bytes = 0;
    for (name, path) in std::iter::once(("rozi.exe", local)).chain(companions.iter().map(|path| {
        (
            path.file_name()
                .and_then(|name| name.to_str())
                .expect("validated companion name"),
            path.as_path(),
        )
    })) {
        let mut input = relswap::fs::executable::open_regular_file_secure(path)
            .map_err(|err| format!("open Windows upload {}: {err}", path.display()))?;
        let staged = upload.join(name);
        let mut output =
            std::fs::File::create(&staged).map_err(|err| format!("stage {name}: {err}"))?;
        payload_bytes +=
            std::io::copy(&mut input, &mut output).map_err(|err| format!("stage {name}: {err}"))?;
        let hash = relswap::sha256_file(&staged).map_err(|err| format!("hash {name}: {err}"))?;
        hashes.push(format!("'{name}'='{hash}'"));
    }
    const INSTALL_SCRIPT: &str = include_str!("install_windows.ps1");
    std::fs::write(upload.join("install.ps1"), INSTALL_SCRIPT)
        .map_err(|err| format!("stage Windows installer: {err}"))?;
    let script_hash = relswap::sha256_bytes(INSTALL_SCRIPT.as_bytes());

    let mut scp = scp_base_command(resolved, config);
    scp.arg("-r").arg(&upload);
    scp.arg(format!("{}:.", resolved.ssh_destination()));
    scp.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let scp_out = run_ssh_command(
        &mut scp,
        None,
        SshDeadline::for_config(config).transfer(payload_bytes),
    )
    .map_err(|err| format!("failed to run scp to {}: {err}", resolved.host))?;
    if scp_out.status != Some(0) {
        return Err(format!(
            "scp upload to {} failed: {}",
            resolved.host,
            String::from_utf8_lossy(&scp_out.stderr).trim()
        ));
    }

    let version = env!("CARGO_PKG_VERSION");
    let hashes = hashes.join(";");
    progress.reached(InstallStep::Check);
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$installer = Join-Path $env:USERPROFILE '{temp_name}\install.ps1'
$bytes = [IO.File]::ReadAllBytes($installer)
$hash = [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($bytes)).Replace('-', '')
if ($hash -ne '{script_hash}') {{ throw 'Windows upload installer SHA-256 mismatch' }}
& ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString($bytes))) '{temp_name}' '{version}' {MIN_SUPPORTED_PROTOCOL} {PROTOCOL_VERSION} @{{{hashes}}}
"#
    );
    let mut command = ssh_base_command(resolved, config);
    append_ssh_destination(&mut command, resolved);
    command
        .arg("powershell")
        .arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-EncodedCommand")
        .arg(encode_powershell_command(&script));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Finalization stages, verifies, and moves the binary in PowerShell, which needs the same
    // cold-start allowance as the probes.
    let output = run_ssh_command(
        &mut command,
        None,
        SshDeadline::for_config(config).powershell(),
    )
    .map_err(|err| format!("remote install finalize failed: {err}"))?;
    if output.status != Some(0) {
        return Err(format!(
            "remote install finalize failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    parse_installed_path(&String::from_utf8_lossy(&output.stdout))
}

fn parse_installed_path(stdout: &str) -> Result<String, String> {
    for line in stdout.lines() {
        if let Some(path) = line.strip_prefix("installed=") {
            return Ok(path.trim().to_string());
        }
    }
    Err("remote install succeeded but did not report installed= path".to_string())
}

fn random_hex_token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("operating-system randomness unavailable");
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(token, "{byte:02x}").expect("writing to a String cannot fail");
    }
    token
}

fn windows_temp_name() -> String {
    format!("rozi.install.{}", random_hex_token())
}

fn windows_companions_beside(payload: &Path) -> Result<Vec<PathBuf>, String> {
    let companions = ROZI
        .windows_companions
        .iter()
        .map(|name| payload.with_file_name(name))
        .filter(|path| path.exists())
        .collect::<Vec<_>>();
    if !companions.is_empty() && companions.len() != ROZI.windows_companions.len() {
        return Err("Windows upload has an incomplete ConPTY bundle".to_string());
    }
    Ok(companions)
}

/// `scp` argv mirroring [`ssh_base_command`]'s connection options (scp uses `-P` for the port, not
/// `-p`). `ssh_args` are passed through — they are `-o key=value` pairs scp also accepts.
fn scp_base_command(resolved: &ResolvedRemote, config: &RemoteConfig) -> Command {
    let mut command = Command::new("scp");
    super::askpass::configure(&mut command);
    // Same control socket as ssh: an upload rides the connection the probe already authenticated.
    apply_multiplexing(&mut command);
    configure_batch_mode(&mut command, config);
    if config.connection_timeout_secs > 0 {
        command
            .arg("-o")
            .arg(format!("ConnectTimeout={}", config.connection_timeout_secs));
    }
    if let Some(port) = resolved.port {
        command.arg("-P").arg(port.to_string());
    }
    if let Some(identity) = &resolved.identity_file {
        command.arg("-i").arg(crate::config::expand_path(identity));
    }
    for arg in &resolved.ssh_args {
        command.arg(arg);
    }
    command
}

/// Encode a PowerShell script for `powershell -EncodedCommand`: UTF-16LE bytes, then standard
/// base64. This is quoting-proof, which matters when the outer transport is cmd.exe over ssh.
fn encode_powershell_command(script: &str) -> String {
    let mut utf16 = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(&utf16)
}

fn download_release_binary(
    triple: &str,
    version: &str,
    meter: TransferMeter,
) -> Result<(tempfile::TempDir, PathBuf), String> {
    let downloader = relswap::UreqDownloader::with_progress(std::sync::Arc::new(meter));
    download_release_binary_with(&downloader, triple, version)
}

fn download_release_binary_with(
    downloader: &impl Downloader,
    triple: &str,
    version: &str,
) -> Result<(tempfile::TempDir, PathBuf), String> {
    let base = std::env::var("ROZI_RELEASE_BASE_URL").unwrap_or_else(|_| {
        format!("https://github.com/{RELEASE_REPO}/releases/download/v{version}")
    });
    download_release_binary_from_base_with(downloader, triple, version, &base)
}

fn download_release_binary_from_base_with(
    downloader: &impl Downloader,
    triple: &str,
    version: &str,
    base: &str,
) -> Result<(tempfile::TempDir, PathBuf), String> {
    let mut release_base =
        Url::parse(base).map_err(|error| format!("invalid ROZI_RELEASE_BASE_URL: {error}"))?;
    if release_base.scheme() != "https" {
        return Err(format!(
            "release downloads require HTTPS, got {}",
            release_base.scheme()
        ));
    }
    if release_base.query().is_some() || release_base.fragment().is_some() {
        return Err("release base URL must not contain a query or fragment".to_string());
    }
    if !release_base.path().ends_with('/') {
        release_base.set_path(&format!("{}/", release_base.path()));
    }
    let version = semver::Version::parse(version)
        .map_err(|error| format!("invalid client release version: {error}"))?;
    let target = relswap::Target::from_str(triple).map_err(|error| error.to_string())?;

    let manifest_url = release_base
        .join(&ROZI.metadata_filename())
        .map_err(|error| format!("invalid release manifest URL: {error}"))?;
    let signature_url = release_base
        .join(&ROZI.signature_filename())
        .map_err(|error| format!("invalid release signature URL: {error}"))?;
    let manifest = downloader
        .fetch(&manifest_url, relswap::MAX_METADATA_SIZE)
        .map_err(|error| format!("download signed release manifest: {error}"))?;
    let signature = downloader
        .fetch(&signature_url, relswap::MAX_METADATA_SIZE)
        .map_err(|error| format!("download release signatures: {error}"))?;
    relswap::verify_manifest(&ROZI, &manifest.bytes, &signature.bytes)
        .map_err(|error| format!("authenticate release manifest: {error}"))?;
    let manifest = relswap::ReleaseManifest::from_bytes(&ROZI, &manifest.bytes)
        .map_err(|error| format!("read signed release manifest: {error}"))?;
    manifest
        .ensure_not_expired(chrono::Utc::now())
        .map_err(|error| format!("accept signed release manifest: {error}"))?;
    if manifest.version != version {
        return Err(format!(
            "signed release manifest describes {}, expected {version}",
            manifest.version
        ));
    }
    let asset = manifest
        .asset_for(&ROZI, target)
        .map_err(|error| format!("select release target {triple}: {error}"))?;
    let archive_url = release_base
        .join(asset.archive())
        .map_err(|error| format!("invalid release archive URL: {error}"))?;
    let archive = downloader
        .fetch(&archive_url, relswap::MAX_ARCHIVE_SIZE as usize)
        .map_err(|error| format!("download release archive: {error}"))?;
    let extracted = relswap::inspect_archive(&ROZI, &archive.bytes, asset.asset)
        .map_err(|error| format!("authenticate release archive: {error}"))?;

    let download_dir = tempfile::Builder::new()
        .prefix("rozi-remote-install-")
        .tempdir()
        .map_err(|error| format!("temp dir: {error}"))?;
    let tmp = download_dir.path();
    let bin_name = if target.is_windows() {
        "rozi.exe"
    } else {
        "rozi"
    };
    let binary = tmp.join(bin_name);
    std::fs::write(&binary, extracted.payload.data)
        .map_err(|error| format!("write authenticated release payload: {error}"))?;
    for companion in &extracted.companions {
        std::fs::write(tmp.join(companion.basename()), &companion.data)
            .map_err(|error| format!("write authenticated release companion: {error}"))?;
    }
    Ok((download_dir, binary))
}

/// `BatchMode` for one ssh or scp: prompts only where this process has someone to answer them
/// (see [`super::askpass::SshPrompts`]) and `config` is not [`RemoteConfig::unattended`].
fn configure_batch_mode(command: &mut Command, config: &RemoteConfig) {
    let prompts = super::askpass::SshPrompts::interactive().allows_prompt(config.batch_mode);
    command.arg("-o").arg(if prompts {
        "BatchMode=no"
    } else {
        "BatchMode=yes"
    });
}

/// Whether `ssh` should multiplex over Rozi's shared `ControlMaster` socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SshMultiplexing {
    Shared,
    Disabled,
}

/// Common ssh argv for probe, install, attach, list, and kill, including the UI askpass redirect.
pub(crate) fn ssh_base_command(resolved: &ResolvedRemote, config: &RemoteConfig) -> Command {
    ssh_base_command_with_connect_timeout(resolved, config, config.connection_timeout_secs)
}

/// Like [`ssh_base_command`], but with an explicit `ConnectTimeout` so a reconnect attempt can
/// spend only the remaining deadline rather than the configured default.
pub(crate) fn ssh_base_command_with_connect_timeout(
    resolved: &ResolvedRemote,
    config: &RemoteConfig,
    connection_timeout_secs: u64,
) -> Command {
    ssh_base_command_with(
        resolved,
        config,
        connection_timeout_secs,
        SshMultiplexing::Shared,
    )
}

/// Build the base `ssh` command with explicit timeout and multiplexing policy.
pub(crate) fn ssh_base_command_with(
    resolved: &ResolvedRemote,
    config: &RemoteConfig,
    connection_timeout_secs: u64,
    multiplexing: SshMultiplexing,
) -> Command {
    let mut command = Command::new("ssh");
    command.arg("-T");
    super::askpass::configure(&mut command);
    match multiplexing {
        SshMultiplexing::Shared => {
            // Rozi only runs commands over this connection. Forwards the user's ssh configuration
            // opens for a login would be requested again by each command, and with
            // `ExitOnForwardFailure` a port another ssh already holds refuses the connection.
            // Forwards named in this host's own `ssh_args` were meant for rozi and stay.
            if !requests_forwards(&resolved.ssh_args) {
                command.arg("-o").arg("ClearAllForwardings=yes");
            }
            apply_multiplexing(&mut command);
        }
        SshMultiplexing::Disabled => {
            // Explicit CLI options override any `ControlMaster` in the user's `~/.ssh/config` so
            // independently owned forwards never attach to a shared multiplex master.
            command
                .arg("-o")
                .arg("ControlMaster=no")
                .arg("-o")
                .arg("ControlPath=none");
        }
    }
    // ssh refuses to run a command for a host whose configuration already names one.
    command.arg("-o").arg("RemoteCommand=none");
    // On every invocation, not just the attach: with multiplexing the *first* connection to a host
    // becomes the master that all the others ride on, and a client's keepalive settings are ignored
    // in favour of the master's. Setting them only on the attach would leave a session whose
    // liveness depends on a master the probe opened without any.
    command
        .arg("-o")
        .arg(format!(
            "ServerAliveInterval={}",
            config.server_alive_interval_secs
        ))
        .arg("-o")
        .arg(format!(
            "ServerAliveCountMax={}",
            config.server_alive_count_max
        ));
    configure_batch_mode(&mut command, config);
    if connection_timeout_secs > 0 {
        command
            .arg("-o")
            .arg(format!("ConnectTimeout={connection_timeout_secs}"));
    }
    if let Some(port) = resolved.port {
        command.arg("-p").arg(port.to_string());
    }
    if let Some(identity) = &resolved.identity_file {
        command.arg("-i").arg(crate::config::expand_path(identity));
    }
    for arg in &resolved.ssh_args {
        command.arg(arg);
    }
    command
}

/// Whether `[remote.hosts.*] ssh_args` ask for a port forward of their own.
fn requests_forwards(ssh_args: &[String]) -> bool {
    ssh_args.iter().any(|arg| {
        ["-L", "-R", "-D"].iter().any(|flag| arg.starts_with(flag)) || {
            let option = arg
                .trim_start_matches("-o")
                .trim_start()
                .to_ascii_lowercase();
            ["localforward", "remoteforward", "dynamicforward"]
                .iter()
                .any(|name| option.starts_with(name))
        }
    })
}

/// How long a shared connection outlives the command that opened it. Long enough to carry a probe
/// straight into the attach that follows it, short enough that quitting rozi leaves nothing behind
/// worth noticing.
///
/// Unix only, like the multiplexing it configures: OpenSSH for Windows has none.
#[cfg(unix)]
const CONTROL_PERSIST_SECS: u32 = 60;

/// Share one authenticated connection across every ssh a single remote operation runs.
///
/// Opening a host is not one ssh. It is a shell-family probe, a capability probe, a re-probe before
/// the attach, and the attach — each its own connection, each its own authentication. On a host
/// with a key or an agent that is invisible; on one that asks for a password it means typing the
/// password four times to open a session, and it is the difference between a remote host being
/// usable and being a chore.
///
/// `ControlMaster=auto` makes the first connection the master and every later one a client riding
/// on it, so the password is asked once. It also removes several seconds of handshake from every
/// subsequent invocation.
///
/// Unix only: OpenSSH for Windows has no connection multiplexing, so a Windows client authenticates
/// per invocation exactly as before. The socket lives in the runtime directory, which is already
/// private to this user; without one - or without room in it for the socket - multiplexing is
/// simply skipped.
#[cfg(not(unix))]
fn apply_multiplexing(_command: &mut Command) {}

#[cfg(unix)]
fn apply_multiplexing(command: &mut Command) {
    let Ok(dir) = crate::control::runtime_dir() else {
        return;
    };
    let Some(control_path) = multiplexing_control_path(&dir) else {
        return;
    };
    command
        .arg("-o")
        .arg("ControlMaster=auto")
        .arg("-o")
        .arg(format!("ControlPath={control_path}"))
        .arg("-o")
        .arg(format!("ControlPersist={CONTROL_PERSIST_SECS}"));
}

/// The `ControlPath` to multiplex through in `dir`, or `None` when `dir` cannot hold the socket.
///
/// `%C` is a hash of user/host/port/proxy, so one master per distinct destination, and a path short
/// enough for the socket-name limit however long the destination is. What ssh binds is still longer
/// than what it is handed: `%C` expands to 40 hex characters, and the socket is created under a
/// temporary `.<16 random>` suffix first.
///
/// A path that does not fit is not a multiplexing problem. ssh exits, and it is the *attach* that
/// fails - a convenience feature taking the whole connection down with it, which is what a 48-byte
/// macOS `TMPDIR` used to do. Returning `None` degrades to one authentication per invocation, the
/// same as a Windows client and the same as having no runtime directory at all.
#[cfg(unix)]
fn multiplexing_control_path(dir: &Path) -> Option<String> {
    /// `%C`, as OpenSSH expands it: SHA-1 of the destination tuple, in hex.
    const EXPANDED_HASH_LEN: usize = 40;
    /// The `.XXXXXXXXXXXXXXXX` OpenSSH binds under before renaming the socket into place.
    const TEMPORARY_SUFFIX_LEN: usize = 17;

    let control_path = dir.join("ssh-%C").to_str()?.to_string();
    let bound_len = control_path.len() - "%C".len() + EXPANDED_HASH_LEN + TEMPORARY_SUFFIX_LEN;
    (bound_len <= crate::platform::ipc::MAX_ENDPOINT_PATH_LEN).then_some(control_path)
}

/// Append the OpenSSH end-of-options marker and destination. OpenSSH expects the destination before
/// the remote command; putting `--` after the destination makes it part of that command instead.
pub(crate) fn append_ssh_destination(command: &mut Command, resolved: &ResolvedRemote) {
    command.arg("--").arg(resolved.ssh_destination());
}

/// Append one Rozi invocation using quoting for the detected remote shell family. Windows
/// invocation goes through encoded PowerShell so it works with either cmd.exe or PowerShell as
/// sshd's configured default shell.
pub(crate) fn append_remote_rozi_command(
    command: &mut Command,
    binary: &str,
    args: &[&str],
    family: RemoteFamily,
) {
    match family {
        RemoteFamily::Posix => {
            command.arg(quote_posix_arg(binary));
            for arg in args {
                command.arg(quote_posix_arg(arg));
            }
        }
        RemoteFamily::Windows => {
            let mut words = vec![binary];
            words.extend_from_slice(args);
            let script = format!(
                "$words = @({}); $exe = $words[0]; $remoteArgs = @($words | Select-Object -Skip 1); & $exe @remoteArgs; exit $LASTEXITCODE",
                words
                    .iter()
                    .map(|word| powershell_literal(word))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            command
                .arg("powershell")
                .arg("-NoProfile")
                .arg("-NonInteractive")
                .arg("-EncodedCommand")
                .arg(encode_powershell_command(&script));
        }
    }
}

fn powershell_literal(word: &str) -> String {
    format!("'{}'", word.replace('\'', "''"))
}

/// Fail if the `ROZI_REMOTE_BINARY` override is a binary built for a different OS/arch than the
/// remote host. Best-effort: an unrecognized executable format or an unknown remote platform is not
/// treated as a mismatch, so this only blocks a confirmed wrong-target upload.
fn verify_override_targets_remote(local: &Path, report: &ProbeReport) -> Result<(), String> {
    let remote_os = normalize_os(&report.platform);
    let remote_arch = normalize_arch(&report.machine);
    if remote_os == "unknown" || remote_arch == "unknown" {
        return Ok(());
    }
    let Some((bin_os, bin_arch)) = detect_binary_target(local) else {
        return Ok(());
    };
    if bin_os != remote_os || bin_arch != remote_arch {
        return Err(format!(
            "ROZI_REMOTE_BINARY={} targets {bin_os}/{bin_arch}, but the remote host is {remote_os}/{remote_arch}; provide a binary built for the remote platform",
            local.display()
        ));
    }
    Ok(())
}

/// Sniff an executable's target `(os, arch)` from its header, normalized to the same vocabulary as
/// [`normalize_os`]/[`normalize_arch`]. Returns `None` for a format we do not recognize.
fn detect_binary_target(path: &Path) -> Option<(String, String)> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 64];
    let read = file.read(&mut head).ok()?;
    let head = &head[..read];
    binary_target_from_header(head, path)
}

fn binary_target_from_header(head: &[u8], path: &Path) -> Option<(String, String)> {
    // ELF: 0x7f 'E' 'L' 'F', e_machine at offset 18 (little-endian when EI_DATA == 1).
    if head.len() >= 20 && head[..4] == [0x7f, b'E', b'L', b'F'] {
        let machine = u16::from_le_bytes([head[18], head[19]]);
        let arch = match machine {
            0x3e => "x86_64",
            0xb7 => "aarch64",
            _ => return None,
        };
        return Some((elf_os(head, path)?, arch.to_string()));
    }
    // Mach-O (macOS): 64-bit magic FEEDFACF (either endianness), cputype in the next 4 bytes.
    if head.len() >= 8
        && (head[..4] == [0xcf, 0xfa, 0xed, 0xfe] || head[..4] == [0xfe, 0xed, 0xfa, 0xcf])
    {
        let cputype = if head[..4] == [0xcf, 0xfa, 0xed, 0xfe] {
            u32::from_le_bytes([head[4], head[5], head[6], head[7]])
        } else {
            u32::from_be_bytes([head[4], head[5], head[6], head[7]])
        };
        let arch = match cputype {
            0x0100_0007 => "x86_64",
            0x0100_000c => "aarch64",
            _ => return None,
        };
        return Some(("macos".to_string(), arch.to_string()));
    }
    // PE (Windows): "MZ", a 4-byte PE-header offset at 0x3c, then "PE\0\0" + a 2-byte machine field.
    if head.len() >= 2 && head[..2] == *b"MZ" {
        return pe_target_from_file(path);
    }
    None
}

/// The operating system an ELF executable targets, or `None` when the file does not say.
///
/// ELF has a byte for this, `e_ident[EI_OSABI]`, and it is very nearly useless: Linux, NetBSD and
/// FreeBSD toolchains all routinely leave it `ELFOSABI_NONE`. Reading every ELF as Linux because
/// of that is what refused a NetBSD-built rozi as a wrong-target upload (issue #3), the same
/// "Linux, or else" shape as the `__errno` bug that opened it.
///
/// So take the byte when it is set, and otherwise ask the vendor note each system stamps into a
/// `PT_NOTE` segment. A file that answers neither way is `None`, which leaves the upload alone:
/// this check exists to block a *confirmed* mismatch, and an unreadable file confirms nothing.
fn elf_os(head: &[u8], path: &Path) -> Option<String> {
    const ELFOSABI_NONE: u8 = 0;
    const ELFOSABI_NETBSD: u8 = 2;
    const ELFOSABI_GNU: u8 = 3;
    const ELFOSABI_SOLARIS: u8 = 6;
    const ELFOSABI_FREEBSD: u8 = 9;
    const ELFOSABI_OPENBSD: u8 = 12;

    let os = match *head.get(7)? {
        ELFOSABI_NETBSD => "netbsd",
        ELFOSABI_GNU => "linux",
        ELFOSABI_SOLARIS => "solaris",
        ELFOSABI_FREEBSD => "freebsd",
        ELFOSABI_OPENBSD => "openbsd",
        ELFOSABI_NONE => return elf_os_from_notes(head, path),
        _ => return None,
    };
    Some(os.to_string())
}

/// Walk the `PT_NOTE` segments of `path` and return the OS the first recognised vendor note names.
fn elf_os_from_notes(head: &[u8], path: &Path) -> Option<String> {
    /// One note segment big enough to hold the identifying notes and small enough that a corrupt
    /// or hostile `p_filesz` cannot ask us to buffer the machine.
    const MAX_NOTE_BYTES: u64 = 64 * 1024;
    const PT_NOTE: u32 = 4;

    let sixty_four = match *head.get(4)? {
        1 => false,
        2 => true,
        _ => return None,
    };
    let little = match *head.get(5)? {
        1 => true,
        2 => false,
        _ => return None,
    };

    let read_u16 = |b: &[u8]| -> u16 {
        let raw = [b[0], b[1]];
        if little {
            u16::from_le_bytes(raw)
        } else {
            u16::from_be_bytes(raw)
        }
    };

    let (phoff_at, phentsize_at, phnum_at) = if sixty_four {
        (32, 54, 56)
    } else {
        (28, 42, 44)
    };
    let phoff = read_elf_addr(head.get(phoff_at..)?, sixty_four, little)?;
    let phentsize = read_u16(head.get(phentsize_at..phentsize_at + 2)?) as u64;
    let phnum = read_u16(head.get(phnum_at..phnum_at + 2)?) as u64;
    if phentsize == 0 {
        return None;
    }

    let mut file = std::fs::File::open(path).ok()?;
    for index in 0..phnum {
        let mut entry = vec![0u8; phentsize as usize];
        seek_read(
            &mut file,
            phoff.checked_add(index.checked_mul(phentsize)?)?,
            &mut entry,
        )
        .ok()?;
        let p_type = read_elf_u32(entry.get(0..4)?, little);
        if p_type != PT_NOTE {
            continue;
        }
        let (offset_at, filesz_at) = if sixty_four { (8, 32) } else { (4, 16) };
        let offset = read_elf_addr(entry.get(offset_at..)?, sixty_four, little)?;
        let size = read_elf_addr(entry.get(filesz_at..)?, sixty_four, little)?;
        if size == 0 || size > MAX_NOTE_BYTES {
            continue;
        }
        let mut notes = vec![0u8; size as usize];
        if seek_read(&mut file, offset, &mut notes).is_err() {
            continue;
        }
        if let Some(os) = os_from_note_segment(&notes, little) {
            return Some(os.to_string());
        }
    }
    None
}

/// The OS named by the first recognised note in one `PT_NOTE` segment.
///
/// Each note is `namesz`, `descsz`, `type`, then the name and descriptor, both padded to four
/// bytes. Only the name is needed here: every system stamps its own.
fn os_from_note_segment(notes: &[u8], little: bool) -> Option<&'static str> {
    let align = |n: usize| n.div_ceil(4) * 4;
    let mut at = 0usize;
    while at + 12 <= notes.len() {
        let namesz = read_elf_u32(notes.get(at..at + 4)?, little) as usize;
        let descsz = read_elf_u32(notes.get(at + 4..at + 8)?, little) as usize;
        let name_at = at + 12;
        let name = notes.get(name_at..name_at.checked_add(namesz)?)?;
        let name = std::str::from_utf8(name).ok()?.trim_end_matches('\0');
        if let Some(os) = os_from_note_name(name) {
            return Some(os);
        }
        at = name_at
            .checked_add(align(namesz))?
            .checked_add(align(descsz))?;
    }
    None
}

/// The OS a note vendor name identifies. `GNU` is Linux in practice: the note is the GNU ABI tag,
/// and the toolchains that emit it on another kernel also set `EI_OSABI`, which is read first.
fn os_from_note_name(name: &str) -> Option<&'static str> {
    match name {
        "NetBSD" => Some("netbsd"),
        "OpenBSD" => Some("openbsd"),
        "FreeBSD" => Some("freebsd"),
        "DragonFly" => Some("dragonfly"),
        "Android" | "GNU" => Some("linux"),
        _ => None,
    }
}

fn read_elf_u32(bytes: &[u8], little: bool) -> u32 {
    let raw = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if little {
        u32::from_le_bytes(raw)
    } else {
        u32::from_be_bytes(raw)
    }
}

/// A `u32` or `u64` offset, depending on the ELF class, widened to `u64`.
fn read_elf_addr(bytes: &[u8], sixty_four: bool, little: bool) -> Option<u64> {
    if sixty_four {
        let raw: [u8; 8] = bytes.get(0..8)?.try_into().ok()?;
        Some(if little {
            u64::from_le_bytes(raw)
        } else {
            u64::from_be_bytes(raw)
        })
    } else {
        Some(read_elf_u32(bytes.get(0..4)?, little) as u64)
    }
}

fn seek_read(file: &mut std::fs::File, at: u64, into: &mut [u8]) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(into)
}

fn pe_target_from_file(path: &Path) -> Option<(String, String)> {
    use std::io::{Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let mut at_3c = [0u8; 4];
    file.seek(SeekFrom::Start(0x3c)).ok()?;
    file.read_exact(&mut at_3c).ok()?;
    let pe_offset = u32::from_le_bytes(at_3c) as u64;
    let mut sig_and_machine = [0u8; 6];
    file.seek(SeekFrom::Start(pe_offset)).ok()?;
    file.read_exact(&mut sig_and_machine).ok()?;
    if sig_and_machine[..4] != [b'P', b'E', 0, 0] {
        return None;
    }
    let machine = u16::from_le_bytes([sig_and_machine[4], sig_and_machine[5]]);
    let arch = match machine {
        0x8664 => "x86_64",
        0xaa64 => "aarch64",
        _ => return None,
    };
    Some(("windows".to_string(), arch.to_string()))
}

pub(crate) fn normalize_os(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    // MSYS/MinGW/Cygwin `uname -s` carries a version suffix (`MINGW64_NT-10.0-22631`,
    // `MSYS_NT-…`, `CYGWIN_NT-…`), and the PowerShell probe reports `windows` directly, so match on
    // the family prefix rather than an exact string.
    if lower.starts_with("mingw")
        || lower.starts_with("msys")
        || lower.starts_with("cygwin")
        || lower.starts_with("windows")
    {
        return "windows".into();
    }
    match lower.as_str() {
        "linux" => "linux".into(),
        "darwin" | "macos" => "macos".into(),
        other => other.to_string(),
    }
}

fn normalize_arch(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => "x86_64".into(),
        "aarch64" | "arm64" => "aarch64".into(),
        other => other.to_string(),
    }
}

fn rustc_target(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc"),
        _ => None,
    }
}

fn local_uname_machine() -> String {
    normalize_arch(std::env::consts::ARCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_commands_allow_cold_start_without_extending_session_commands() {
        use std::time::Duration;
        let unattended = |secs| SshDeadline::with_prompts(secs, false);
        assert_eq!(unattended(0).powershell(), Duration::from_secs(135));
        assert_eq!(unattended(1).powershell(), Duration::from_secs(121));
        assert_eq!(unattended(15).powershell(), Duration::from_secs(135));
        assert_eq!(unattended(1).command(), Duration::from_secs(31));
        assert_eq!(unattended(15).command(), Duration::from_secs(45));
    }

    #[test]
    fn ssh_that_may_prompt_gets_the_interactive_auth_allowance() {
        use super::super::askpass::INTERACTIVE_AUTH_ALLOWANCE;
        use std::time::Duration;
        let interactive = SshDeadline::with_prompts(15, true);
        assert_eq!(
            interactive.command(),
            Duration::from_secs(45) + INTERACTIVE_AUTH_ALLOWANCE
        );
        assert_eq!(
            interactive.powershell(),
            Duration::from_secs(135) + INTERACTIVE_AUTH_ALLOWANCE
        );
        assert_eq!(
            interactive.transfer(64 * 1024),
            Duration::from_secs(46) + INTERACTIVE_AUTH_ALLOWANCE
        );
        // Explicit and unattended batch mode refuse prompts, so they keep the short budget.
        let mut batch = RemoteConfig {
            batch_mode: true,
            ..RemoteConfig::default()
        };
        assert_eq!(
            SshDeadline::for_config(&batch).command(),
            Duration::from_secs(45)
        );
        batch = RemoteConfig::default().unattended();
        assert_eq!(
            SshDeadline::for_config(&batch).command(),
            Duration::from_secs(45)
        );
    }

    #[test]
    fn ssh_transfer_budget_scales_with_payload_and_stays_bounded() {
        use std::time::Duration;
        for (connect_secs, payload_bytes, expected_secs) in [
            (0, 0, 45),
            (15, 1, 46),
            (15, 64 * 1024, 46),
            (15, 64 * 1024 + 1, 47),
            (15, 30 * 1024 * 1024, 525),
            (1, 30 * 1024 * 1024, 511),
            (15, u64::MAX, 1800),
            (u64::MAX, u64::MAX, 1800),
        ] {
            for interactive in [false, true] {
                let deadline = SshDeadline::with_prompts(connect_secs, interactive);
                let expected = Duration::from_secs(expected_secs);
                let expected = if interactive && expected_secs < 1800 {
                    expected + super::super::askpass::INTERACTIVE_AUTH_ALLOWANCE
                } else {
                    expected
                };
                assert_eq!(
                    deadline.transfer(payload_bytes),
                    expected,
                    "connect={connect_secs}, bytes={payload_bytes}, interactive={interactive}"
                );
            }
        }
        // Probes and session commands use the short budget regardless of payload.
        assert_eq!(
            SshDeadline::with_prompts(0, false).command(),
            Duration::from_secs(45)
        );
    }

    #[test]
    fn configured_binary_path_preserves_detected_remote_family() {
        let windows_client_posix_remote = configured_binary_path_report(
            "/opt/rozi/bin/rozi".into(),
            RemoteFamily::Posix,
            "windows".into(),
            "x86_64".into(),
        );
        assert_eq!(
            windows_client_posix_remote.remote_family(),
            RemoteFamily::Posix
        );

        let posix_client_windows_remote = configured_binary_path_report(
            r"C:\Program Files\Rozi\rozi.exe".into(),
            RemoteFamily::Windows,
            "linux".into(),
            "x86_64".into(),
        );
        assert_eq!(
            posix_client_windows_remote.remote_family(),
            RemoteFamily::Windows
        );
    }

    #[test]
    fn installed_path_comparison_follows_remote_path_rules() {
        assert!(same_remote_path(
            r"C:\Users\Runner\AppData\Rozi.exe",
            r"c:/users/runner/appdata/rozi.exe",
            RemoteFamily::Windows
        ));
        assert!(!same_remote_path(
            r"C:\Users\Runner\rozi.exe",
            r"C:\Users\Other\rozi.exe",
            RemoteFamily::Windows
        ));
        assert!(!same_remote_path(
            "/home/u/rozi",
            "/home/U/rozi",
            RemoteFamily::Posix
        ));
    }

    #[test]
    fn remote_invocation_uses_the_known_shell_family_not_path_syntax() {
        let mut windows = Command::new("ssh");
        append_remote_rozi_command(
            &mut windows,
            "rozi.exe",
            &["--remote-serve", "dev"],
            RemoteFamily::Windows,
        );
        let windows_args: Vec<_> = windows
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        let encoded = windows_args.last().unwrap();
        let script = decode_powershell_command(encoded);
        assert!(windows_args[0].eq_ignore_ascii_case("powershell"));
        assert!(script.contains("'rozi.exe'"));

        let mut windows_spaced = Command::new("ssh");
        append_remote_rozi_command(
            &mut windows_spaced,
            r"C:\Program Files\Rozi\rozi.exe",
            &["--remote-serve", "dev"],
            RemoteFamily::Windows,
        );
        let args: Vec<_> = windows_spaced
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        assert!(
            decode_powershell_command(args.last().unwrap())
                .contains(r"'C:\Program Files\Rozi\rozi.exe'")
        );

        let mut windows_unicode = Command::new("ssh");
        append_remote_rozi_command(
            &mut windows_unicode,
            "C:\\Users\\Łukasz\\Adam's Rozi\\rozi.exe",
            &["--remote-serve", "dev"],
            RemoteFamily::Windows,
        );
        let args: Vec<_> = windows_unicode
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        assert!(decode_powershell_command(args.last().unwrap()).contains("Adam''s Rozi"));

        let mut posix = Command::new("ssh");
        append_remote_rozi_command(
            &mut posix,
            "/some path/rozi",
            &["--remote-serve", "dev"],
            RemoteFamily::Posix,
        );
        let args: Vec<_> = posix.get_args().map(|arg| arg.to_string_lossy()).collect();
        assert_eq!(args, ["'/some path/rozi'", "'--remote-serve'", "'dev'"]);
    }

    /// The confirmation names the directory the remote shell resolved, not the expression that
    /// picks it, and reads a path under home the way the user would type it.
    #[test]
    fn install_destination_shows_the_resolved_directory_under_home_as_tilde() {
        let version = env!("CARGO_PKG_VERSION");
        let posix = parse_probe_output(
            "platform=Linux\nmachine=x86_64\nhome=/home/dev\n\
             managed_root=/home/dev/.local/share/rozi/remote\nprobe_done=1\n",
        );
        assert_eq!(
            install_destination(&posix),
            format!("~/.local/share/rozi/remote/{version}/rozi")
        );

        let xdg = parse_probe_output(
            "platform=Linux\nhome=/home/dev\nmanaged_root=/data/dev/rozi/remote\n",
        );
        assert_eq!(
            install_destination(&xdg),
            format!("/data/dev/rozi/remote/{version}/rozi")
        );

        // A sibling that merely shares the prefix is not under home.
        let sibling =
            parse_probe_output("platform=Linux\nhome=/home/dev\nmanaged_root=/home/devops/rozi\n");
        assert_eq!(
            install_destination(&sibling),
            format!("/home/devops/rozi/{version}/rozi")
        );

        let windows = parse_probe_output(
            "platform=windows\nhome=C:\\Users\\Dev\n\
             managed_root=c:\\users\\dev\\AppData\\Local\\rozi\\remote\\versions\n",
        );
        assert_eq!(
            install_destination(&windows),
            format!(r"~\AppData\Local\rozi\remote\versions\{version}\rozi.exe")
        );

        // A probe that reported nothing falls back to the installer's own expression.
        let silent = parse_probe_output("platform=Linux\nmachine=x86_64\n");
        assert_eq!(
            install_destination(&silent),
            format!("${{XDG_DATA_HOME:-$HOME/.local/share}}/rozi/remote/{version}/rozi")
        );
    }

    #[test]
    fn parse_probe_collects_candidates_and_protocol_range() {
        let report = parse_probe_output(
            "\
platform=Linux
machine=x86_64
candidate=/home/u/.local/bin/rozi
version_line=rozi 0.1.0 protocol_min=12 protocol_max=12
protocol_min=12
protocol_max=12
speaks_remote=1
candidate=/usr/bin/rozi
version_line=rozi 0.0.1
speaks_remote=0
probe_done=1
",
        );
        assert_eq!(report.platform, "Linux");
        assert_eq!(report.candidates.len(), 2);
        assert!(report.candidates[0].speaks_remote);
        assert_eq!(report.candidates[0].protocol_min, Some(12));
        assert_eq!(report.candidates[0].protocol_max, Some(12));
        assert!(!report.candidates[1].speaks_remote);
    }

    #[test]
    fn select_requires_overlapping_protocol_range() {
        let report = parse_probe_output(&format!(
            "\
candidate=/old
speaks_remote=1
candidate=/new
speaks_remote=1
protocol_min={MIN_SUPPORTED_PROTOCOL}
protocol_max={PROTOCOL_VERSION}
"
        ));
        match select_compatible(&report) {
            ProbeResult::Found { path, .. } => assert_eq!(path, "/new"),
            other => panic!("expected found, got {other:?}"),
        }
    }

    /// One candidate block as the POSIX probe prints it: the flattened `--version` output, its
    /// protocol keys, then whether `--help` mentions `--remote`.
    fn probed(path: &str, version: &str, range: (u32, u32)) -> String {
        let (min, max) = range;
        format!(
            "candidate={path}\n\
             version_line=rozi {version} extension_api=1 protocol_min={min} protocol_max={max} \n\
             protocol_min={min}\n\
             protocol_max={max}\n\
             speaks_remote=1\n"
        )
    }

    fn selected(blocks: &[String]) -> String {
        let stdout = format!(
            "platform=Linux\nmachine=x86_64\n{}home=/home/u\nmanaged_root=/home/u/.local/share/rozi/remote\nprobe_done=1\n",
            blocks.concat()
        );
        match select_compatible(&parse_probe_output(&stdout)) {
            ProbeResult::Found { path, .. } => path,
            other => panic!("expected a compatible candidate, got {other:?}"),
        }
    }

    const OURS: (u32, u32) = (MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION);
    const BEYOND: (u32, u32) = (PROTOCOL_VERSION + 1, PROTOCOL_VERSION + 1);

    #[test]
    fn select_prefers_this_exact_version_over_newer_and_earlier_candidates() {
        let exact = env!("CARGO_PKG_VERSION");
        let path = selected(&[
            probed("/usr/local/bin/rozi", "999.0.0", OURS),
            probed("/home/u/.cargo/bin/rozi", "0.0.1", OURS),
            probed("/home/u/bin/rozi", "local-build", OURS),
            probed(
                &format!("/home/u/.local/share/rozi/remote/{exact}/rozi"),
                exact,
                OURS,
            ),
        ]);
        assert_eq!(
            path,
            format!("/home/u/.local/share/rozi/remote/{exact}/rozi")
        );
    }

    #[test]
    fn select_falls_back_to_the_newest_compatible_release() {
        let path = selected(&[
            probed("/usr/bin/rozi", "0.0.1", OURS),
            probed("/home/u/bin/rozi", "local-build", OURS),
            probed("/home/u/.cargo/bin/rozi", "999.2.0", BEYOND),
            probed("/home/u/.local/bin/rozi", "999.1.0", OURS),
            probed("/opt/homebrew/bin/rozi", "999.0.0", OURS),
        ]);
        assert_eq!(
            path, "/home/u/.local/bin/rozi",
            "skips the incompatible 999.2.0"
        );
    }

    #[test]
    fn select_takes_any_compatible_candidate_when_none_names_a_release() {
        let path = selected(&[
            probed("/usr/bin/rozi", "999.0.0", BEYOND),
            probed("/home/u/bin/rozi", "local-build", OURS),
            probed("/home/u/.cargo/bin/rozi", "", OURS),
        ]);
        assert_eq!(path, "/home/u/bin/rozi");
    }

    /// The same release on `PATH` and in a fixed location is one install found twice; the probe's
    /// first answer is the one the user's shell would run.
    #[test]
    fn select_keeps_probe_order_between_equal_candidates() {
        let path = selected(&[
            probed("/usr/local/bin/rozi", "999.0.0", OURS),
            probed("/home/u/.local/bin/rozi", "999.0.0", OURS),
        ]);
        assert_eq!(path, "/usr/local/bin/rozi");
    }

    #[test]
    fn candidate_version_reads_the_release_from_the_version_line() {
        assert_eq!(
            candidate_version("rozi 0.0.43 nightly_commit=abc extension_api=1 protocol_min=51"),
            Some(semver::Version::new(0, 0, 43))
        );
        assert_eq!(candidate_version("rozi"), None);
        assert_eq!(candidate_version("rozi dev"), None);
        assert_eq!(candidate_version("other 1.0.0"), None);
        assert_eq!(candidate_version(""), None);
    }

    #[test]
    fn select_rejects_disjoint_protocol_range() {
        // A candidate that speaks the remote protocol but declares no range cannot be trusted.
        let report = parse_probe_output(
            "\
candidate=/new
speaks_remote=1
",
        );
        assert!(matches!(
            select_compatible(&report),
            ProbeResult::Missing { .. }
        ));

        // One past our ceiling: disjoint whatever this build's version happens to be.
        let beyond = crate::session::protocol::PROTOCOL_VERSION + 1;
        let report = parse_probe_output(&format!(
            "\
candidate=/skew
speaks_remote=1
protocol_min={beyond}
protocol_max={beyond}
"
        ));
        assert!(matches!(
            select_compatible(&report),
            ProbeResult::Missing { .. }
        ));
    }

    #[test]
    fn prompt_policy_asks_when_interactive_never_auto_installs() {
        let missing = ProbeResult::Missing {
            detail: "no rozi".into(),
        };
        assert!(matches!(
            decide_install(&missing, RemoteInstallPolicy::Prompt, false),
            InstallDecision::Fail { .. }
        ));
        assert!(matches!(
            decide_install(&missing, RemoteInstallPolicy::Always, false),
            InstallDecision::Fail { .. }
        ));
        assert!(matches!(
            decide_install(&missing, RemoteInstallPolicy::Never, true),
            InstallDecision::Fail { .. }
        ));
        assert!(matches!(
            decide_install(&missing, RemoteInstallPolicy::Prompt, true),
            InstallDecision::Ask
        ));
        assert!(matches!(
            decide_install(&missing, RemoteInstallPolicy::Always, true),
            InstallDecision::Install
        ));
    }

    #[test]
    fn detects_executable_target_from_headers() {
        // ELF x86_64: magic, EI_OSABI at offset 7, then e_machine 0x3e at offset 18.
        let mut elf = vec![0u8; 20];
        elf[..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        elf[5] = 1; // EI_DATA = little-endian
        elf[7] = 3; // ELFOSABI_GNU
        elf[18] = 0x3e;
        elf[19] = 0x00;
        assert_eq!(
            binary_target_from_header(&elf, Path::new("/x")),
            Some(("linux".into(), "x86_64".into()))
        );

        // ELF aarch64: e_machine 0xb7.
        let mut arm = elf.clone();
        arm[18] = 0xb7;
        assert_eq!(
            binary_target_from_header(&arm, Path::new("/x")),
            Some(("linux".into(), "aarch64".into()))
        );

        // The same header with NetBSD's EI_OSABI is NetBSD, not Linux. Reading this one as Linux
        // is what refused a NetBSD-built rozi as a wrong-target upload (issue #3).
        let mut netbsd = elf.clone();
        netbsd[7] = 2; // ELFOSABI_NETBSD
        assert_eq!(
            binary_target_from_header(&netbsd, Path::new("/x")),
            Some(("netbsd".into(), "x86_64".into()))
        );

        // ELFOSABI_NONE with no notes to read names no OS at all, rather than guessing one.
        let mut bare = elf.clone();
        bare[7] = 0;
        assert_eq!(binary_target_from_header(&bare, Path::new("/x")), None);

        // Mach-O 64-bit little-endian, cputype x86_64 (0x01000007).
        let mut macho = vec![0u8; 8];
        macho[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        macho[4..8].copy_from_slice(&0x0100_0007u32.to_le_bytes());
        assert_eq!(
            binary_target_from_header(&macho, Path::new("/x")),
            Some(("macos".into(), "x86_64".into()))
        );

        // Unrecognized formats are `None` (best-effort: never block on what we cannot read).
        assert_eq!(
            binary_target_from_header(b"not an exe", Path::new("/x")),
            None
        );
    }

    /// Build a minimal little-endian ELF64 carrying one `PT_NOTE` segment with `vendor`'s note.
    fn elf_with_note(vendor: &str) -> Vec<u8> {
        const EHDR: usize = 64;
        const PHDR: usize = 56;

        let mut name: Vec<u8> = vendor.as_bytes().to_vec();
        name.push(0);
        let namesz = name.len();
        while !name.len().is_multiple_of(4) {
            name.push(0);
        }
        let mut notes = Vec::new();
        notes.extend_from_slice(&(namesz as u32).to_le_bytes());
        notes.extend_from_slice(&4u32.to_le_bytes()); // descsz
        notes.extend_from_slice(&1u32.to_le_bytes()); // type
        notes.extend_from_slice(&name);
        notes.extend_from_slice(&0u32.to_le_bytes()); // descriptor

        let mut elf = vec![0u8; EHDR + PHDR];
        elf[..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        elf[4] = 2; // ELFCLASS64
        elf[5] = 1; // little-endian
        elf[7] = 0; // ELFOSABI_NONE, so only the note identifies the system
        elf[18] = 0x3e; // x86_64
        elf[32..40].copy_from_slice(&(EHDR as u64).to_le_bytes()); // e_phoff
        elf[54..56].copy_from_slice(&(PHDR as u16).to_le_bytes()); // e_phentsize
        elf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

        let ph = EHDR;
        elf[ph..ph + 4].copy_from_slice(&4u32.to_le_bytes()); // PT_NOTE
        elf[ph + 8..ph + 16].copy_from_slice(&((EHDR + PHDR) as u64).to_le_bytes()); // p_offset
        elf[ph + 32..ph + 40].copy_from_slice(&(notes.len() as u64).to_le_bytes()); // p_filesz
        elf.extend_from_slice(&notes);
        elf
    }

    /// Every Unix leaves `EI_OSABI` as `ELFOSABI_NONE`, so the vendor note is what actually
    /// separates them. This is the case a real NetBSD binary hits.
    #[test]
    fn a_vendor_note_names_the_system_when_the_osabi_byte_does_not() {
        let dir = std::env::temp_dir().join(format!("rozi-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        for (vendor, expected) in [
            ("NetBSD", "netbsd"),
            ("GNU", "linux"),
            ("FreeBSD", "freebsd"),
        ] {
            let path = dir.join(vendor);
            std::fs::write(&path, elf_with_note(vendor)).unwrap();
            let head = std::fs::read(&path).unwrap();
            assert_eq!(
                binary_target_from_header(&head[..64], &path),
                Some((expected.to_string(), "x86_64".to_string())),
                "{vendor}"
            );
        }

        // A note segment naming nobody we know leaves the OS unidentified.
        let unknown = dir.join("unknown");
        std::fs::write(&unknown, elf_with_note("Weird")).unwrap();
        let head = std::fs::read(&unknown).unwrap();
        assert_eq!(binary_target_from_header(&head[..64], &unknown), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A NetBSD host must accept a NetBSD binary. This is the pkgsrc case from issue #3.
    #[test]
    fn a_netbsd_binary_is_not_refused_by_a_netbsd_host() {
        let dir = std::env::temp_dir().join(format!("rozi-netbsd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let bin = dir.join("rozi");
        std::fs::write(&bin, elf_with_note("NetBSD")).unwrap();
        let netbsd = ProbeReport {
            platform: "NetBSD".into(),
            machine: "x86_64".into(),
            family: None,
            candidates: Vec::new(),
            ..ProbeReport::default()
        };
        verify_override_targets_remote(&bin, &netbsd).expect("a NetBSD binary installs on NetBSD");

        let linux = ProbeReport {
            platform: "Linux".into(),
            machine: "x86_64".into(),
            family: None,
            candidates: Vec::new(),
            ..ProbeReport::default()
        };
        assert!(verify_override_targets_remote(&bin, &linux).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn override_check_blocks_only_a_confirmed_mismatch() {
        let dir = std::env::temp_dir().join(format!("rozi-override-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // A minimal ELF x86_64 header on disk.
        let bin = dir.join("fake-rozi");
        let mut elf = vec![0u8; 20];
        elf[..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        elf[5] = 1;
        elf[7] = 3; // ELFOSABI_GNU, so the fixture says Linux rather than merely being an ELF.
        elf[18] = 0x3e;
        std::fs::write(&bin, &elf).unwrap();

        let linux = ProbeReport {
            platform: "Linux".into(),
            machine: "x86_64".into(),
            family: None,
            candidates: Vec::new(),
            ..ProbeReport::default()
        };
        verify_override_targets_remote(&bin, &linux).expect("matching target installs");

        let windows = ProbeReport {
            platform: "windows".into(),
            machine: "x86_64".into(),
            family: None,
            candidates: Vec::new(),
            ..ProbeReport::default()
        };
        assert!(verify_override_targets_remote(&bin, &windows).is_err());

        // Unknown remote platform never blocks.
        let unknown = ProbeReport {
            platform: "unknown".into(),
            machine: "unknown".into(),
            family: None,
            candidates: Vec::new(),
            ..ProbeReport::default()
        };
        verify_override_targets_remote(&bin, &unknown).expect("unknown platform does not block");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encoded_powershell_padding_and_unicode() {
        for (script, encoded) in [
            ("", ""),
            ("a", "YQA="),
            ("ab", "YQBiAA=="),
            ("abc", "YQBiAGMA"),
        ] {
            assert_eq!(encode_powershell_command(script), encoded);
        }
        for script in [
            "Write-Output 'zażółć 🦀'",
            WINDOWS_PROBE_SCRIPT,
            WINDOWS_FAMILY_PROBE_SCRIPT,
        ] {
            assert_eq!(
                decode_powershell_command(&encode_powershell_command(script)),
                script
            );
        }
    }

    #[test]
    fn powershell_family_probe_checks_the_runtime_os() {
        let encoded = encode_powershell_command(WINDOWS_FAMILY_PROBE_SCRIPT);
        assert_eq!(
            decode_powershell_command(&encoded),
            "if ([System.Environment]::OSVersion.Platform -eq [System.PlatformID]::Win32NT) { Write-Output 'platform=windows' }"
        );
    }

    fn decode_powershell_command(encoded: &str) -> String {
        let decoded_bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let units: Vec<u16> = decoded_bytes
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn normalize_os_matches_the_windows_uname_families() {
        // MSYS/MinGW/Cygwin `uname -s` all carry a version suffix; the PowerShell probe says
        // `windows` outright. All fold to the same artifact family.
        assert_eq!(normalize_os("MINGW64_NT-10.0-22631"), "windows");
        assert_eq!(normalize_os("MSYS_NT-10.0"), "windows");
        assert_eq!(normalize_os("CYGWIN_NT-10.0-19045"), "windows");
        assert_eq!(normalize_os("windows"), "windows");
        assert_eq!(normalize_os("Linux"), "linux");
        assert_eq!(normalize_os("Darwin"), "macos");
        assert_eq!(normalize_os("plan9"), "plan9");
    }

    #[test]
    fn rustc_target_mapping_covers_release_matrix() {
        assert_eq!(
            rustc_target("linux", "x86_64"),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(
            rustc_target("macos", "aarch64"),
            Some("aarch64-apple-darwin")
        );
        assert_eq!(
            rustc_target("windows", "x86_64"),
            Some("x86_64-pc-windows-msvc")
        );
        assert!(rustc_target("plan9", "x86_64").is_none());
    }

    #[test]
    fn cross_platform_download_rejects_an_unsigned_manifest() {
        struct UnsignedDownloader;

        impl Downloader for UnsignedDownloader {
            fn fetch(
                &self,
                url: &Url,
                _max_bytes: usize,
            ) -> relswap::ReleaseResult<relswap::DownloadResponse> {
                Ok(relswap::DownloadResponse::new(
                    url.clone(),
                    url.clone(),
                    Vec::new(),
                    b"{}".to_vec(),
                ))
            }
        }

        let error = download_release_binary_from_base_with(
            &UnsignedDownloader,
            "x86_64-unknown-linux-gnu",
            env!("CARGO_PKG_VERSION"),
            "https://mirror.example/releases/v0/",
        )
        .unwrap_err();
        assert!(error.contains("authenticate release manifest"), "{error}");
    }

    #[test]
    fn windows_upload_names_are_random_shell_safe_directories() {
        let first = windows_temp_name();
        let second = windows_temp_name();
        assert_eq!(first.len(), "rozi.install.".len() + 32);
        assert!(first.starts_with("rozi.install."));
        assert!(
            first["rozi.install.".len()..][..32]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        );
        assert_ne!(first, second);
    }

    /// Opening a host is four ssh invocations — two probes, a re-probe, the attach — and without a
    /// shared connection that is four authentications, which on a password host means typing the
    /// password four times. The options that collapse them have to be on *every* invocation: the
    /// one that arrives first becomes the master, and it is not always the same one.
    /// Multiplexing is a convenience. Handing ssh a `ControlPath` it cannot bind is not a lost
    /// convenience but a failed *attach*, so a runtime directory with no room for the socket drops
    /// the option instead - which is what a 48-byte macOS `TMPDIR` used to turn into a dead remote.
    #[cfg(unix)]
    #[test]
    fn a_runtime_directory_too_small_for_the_socket_drops_multiplexing() {
        assert_eq!(
            multiplexing_control_path(Path::new("/run/user/1000/rozi")),
            Some("/run/user/1000/rozi/ssh-%C".to_string())
        );
        assert_eq!(
            multiplexing_control_path(Path::new(
                "/var/folders/df/djsxfhc17x95674wsm_g8s980000gn/T/rozi-501"
            )),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn every_invocation_offers_to_share_one_authenticated_connection() {
        let resolved = ResolvedRemote {
            alias: Some("workbox".into()),
            host: "workbox".into(),
            user: None,
            port: None,
            identity_file: None,
            ssh_args: Vec::new(),
            binary_path: None,
        };
        let config = RemoteConfig::default();
        let args: Vec<String> = ssh_base_command(&resolved, &config)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        assert!(args.iter().any(|arg| arg == "ControlMaster=auto"));
        assert!(
            args.iter()
                .any(|arg| arg.starts_with("ControlPath=") && arg.contains("ssh-%C")),
            "one master per destination, named by ssh's own destination hash: {args:?}"
        );
        assert!(args.iter().any(|arg| arg.starts_with("ControlPersist=")));
        // Keepalive belongs here rather than on the attach alone: a client riding a master defers
        // to the master's settings, and the master is whichever invocation connected first.
        assert!(
            args.iter()
                .any(|arg| arg.starts_with("ServerAliveInterval=")),
            "the master carries the keepalive: {args:?}"
        );
        assert!(
            args.iter()
                .any(|arg| arg.starts_with("ServerAliveCountMax="))
        );
    }

    #[test]
    fn a_login_only_ssh_configuration_does_not_refuse_rozi_commands() {
        let mut resolved = ResolvedRemote {
            alias: Some("workbox".into()),
            host: "workbox".into(),
            user: None,
            port: None,
            identity_file: None,
            ssh_args: Vec::new(),
            binary_path: None,
        };
        let has = |resolved: &ResolvedRemote, multiplexing, option: &str| {
            ssh_base_command_with(resolved, &RemoteConfig::default(), 5, multiplexing)
                .get_args()
                .any(|arg| arg == option)
        };
        const CLEAR: &str = "ClearAllForwardings=yes";
        assert!(has(
            &resolved,
            SshMultiplexing::Shared,
            "RemoteCommand=none"
        ));
        assert!(has(&resolved, SshMultiplexing::Shared, CLEAR));
        // ssh clears forwards named on the command line too, and a tunnel is nothing but one.
        assert!(!has(&resolved, SshMultiplexing::Disabled, CLEAR));
        for args in [
            vec!["-L", "8080:localhost:80"],
            vec!["-R9000:localhost:9000"],
            vec!["-o", "RemoteForward=/run/agent.sock /run/agent.sock"],
        ] {
            resolved.ssh_args = args.into_iter().map(String::from).collect();
            assert!(!has(&resolved, SshMultiplexing::Shared, CLEAR));
        }
        resolved.ssh_args = vec!["-J".into(), "bastion".into()];
        assert!(has(&resolved, SshMultiplexing::Shared, CLEAR));
    }

    /// `[remote] batch_mode` is the one switch deciding whether ssh may prompt, so it has to reach
    /// the argv — and reach it identically for every remote invocation.
    #[test]
    fn batch_mode_config_drives_the_ssh_argv() {
        let resolved = ResolvedRemote {
            alias: Some("workbox".into()),
            host: "workbox".into(),
            user: None,
            port: None,
            identity_file: None,
            ssh_args: Vec::new(),
            binary_path: None,
        };
        let args = |config: &RemoteConfig| -> Vec<String> {
            ssh_base_command(&resolved, config)
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };

        let mut config = RemoteConfig::default();
        assert!(!config.batch_mode, "interactive prompts must default on");
        config.batch_mode = true;
        assert!(
            args(&config).iter().any(|arg| arg == "BatchMode=yes"),
            "explicit batch mode must refuse interactive ssh prompts"
        );

        assert!(
            args(&RemoteConfig::default().unattended())
                .iter()
                .any(|arg| arg == "BatchMode=yes"),
            "an unattended ssh must refuse prompts"
        );

        config.batch_mode = false;
        let expected = if super::super::askpass::SshPrompts::interactive().allows_prompt(false) {
            "BatchMode=no"
        } else {
            "BatchMode=yes"
        };
        assert!(
            args(&config).iter().any(|arg| arg == expected),
            "batch_mode = false must follow who can answer here"
        );
        // Everything else is unaffected by the switch.
        assert!(args(&config).iter().any(|arg| arg == "-T"));
        assert!(
            args(&config)
                .iter()
                .any(|arg| arg.starts_with("ConnectTimeout="))
        );
    }

    #[test]
    fn ssh_remote_command_argv_places_destination_before_remote_command() {
        let resolved = ResolvedRemote {
            alias: Some("workbox".into()),
            host: "workbox".into(),
            user: Some("me".into()),
            port: None,
            identity_file: None,
            ssh_args: Vec::new(),
            binary_path: None,
        };
        let mut command = ssh_base_command(&resolved, &RemoteConfig::default());
        append_ssh_destination(&mut command, &resolved);
        command.args(["/usr/local/bin/rozi", "--remote-serve", "dev"]);
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let marker = args.iter().position(|arg| arg == "--").expect("-- marker");
        assert_eq!(args[marker + 1], "me@workbox");
        assert_eq!(args[marker + 2], "/usr/local/bin/rozi");
        assert_eq!(args[marker + 3], "--remote-serve");
        assert_eq!(args[marker + 4], "dev");
    }

    /// The scp used by the Windows install must carry the same connection options as ssh, but with
    /// scp's uppercase `-P` for the port (a lowercase `-p` would be silently misread).
    #[test]
    fn scp_base_command_mirrors_ssh_options_with_uppercase_port() {
        let resolved = ResolvedRemote {
            alias: Some("winbox".into()),
            host: "winbox".into(),
            user: Some("me".into()),
            port: Some(2222),
            identity_file: Some("/keys/id".into()),
            ssh_args: vec!["-o".into(), "UserKnownHostsFile=/tmp/kh".into()],
            binary_path: None,
        };
        let config = RemoteConfig {
            batch_mode: true,
            ..RemoteConfig::default()
        };
        let args: Vec<String> = scp_base_command(&resolved, &config)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        assert!(args.iter().any(|arg| arg == "BatchMode=yes"));
        // scp's port flag is uppercase; the lowercase ssh form must not appear.
        let port_pos = args.iter().position(|arg| arg == "-P").expect("-P present");
        assert_eq!(args[port_pos + 1], "2222");
        assert!(!args.iter().any(|arg| arg == "-p"));
        assert!(args.iter().any(|arg| arg == "-i"));
        assert!(args.iter().any(|arg| arg == "UserKnownHostsFile=/tmp/kh"));
    }

    #[test]
    fn reconnect_budget_can_tighten_ssh_connect_timeout() {
        let resolved = ResolvedRemote {
            alias: Some("workbox".into()),
            host: "workbox".into(),
            user: None,
            port: None,
            identity_file: None,
            ssh_args: Vec::new(),
            binary_path: None,
        };
        let config = RemoteConfig::default();
        let args = |secs: u64| -> Vec<String> {
            ssh_base_command_with_connect_timeout(&resolved, &config, secs)
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        assert!(
            args(5).iter().any(|arg| arg == "ConnectTimeout=5"),
            "remaining reconnect budget must reach ssh argv"
        );
        assert!(
            args(config.connection_timeout_secs)
                .iter()
                .any(|arg| arg == "ConnectTimeout=15")
        );
    }
}
