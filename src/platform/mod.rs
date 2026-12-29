//! Explicit platform abstraction layer (cross-platform plan Phase 2).
//!
//! Higher-level modules should reach OS-specific behavior (paths, private-directory security,
//! process inspection, local IPC, server lifecycle control, notifications) through here instead
//! of referencing `std::os::unix`, `/proc`, `SO_PEERCRED`, XDG/AppData env vars, Unix permission
//! bits, named-pipe APIs, or Unix signal APIs directly. That migration is incremental: see each
//! submodule's doc comment for what has actually landed versus what is still a placeholder.
//!
//! Status (tracked against the cross-platform plan):
//! - [`paths`] - config/state/cache/data/runtime directory resolution (Phase 3), wired into
//!   `config::file`, `profiles`, `session::server::resurrect`, `session::server::panes`,
//!   `platform::shell_integration`, and `control::runtime_dir`.
//! - [`persist`] - atomic file replacement that follows a trailing symlink, used for `config.toml`
//!   and user-owned state files.
//! - [`fs_security`] - private-directory policy: Unix ownership/mode/symlink enforcement, Windows
//!   protected current-user-SID DACL plus reparse-point rejection (Phase 3/5). Re-exported from
//!   `relswap::fs::security` so session/control/IPC and the updater share one implementation. The
//!   Windows security descriptor is shared with the named-pipe backend, so an endpoint and the
//!   registry entry that advertises it carry the same ACL.
//! - [`user`] - current-user identity (Phase 10): `current_user_tag` (machine identity: uid on Unix,
//!   SID on Windows), `current_user_label` (`USER` vs `USERNAME`), and `hostname`.
//! - [`command`] - interactive-shell/command-runner resolution (Phase 4), wired into every
//!   pane/hook/workbar/`[keys] run` spawn path, plus Windows `PATH`/`PATHEXT` program lookup
//!   (Phase 10).
//! - [`environment`] - the safe client environment overlay for newly created local panes, and the
//!   host's current desktop for panes no local client speaks for (Linux with systemd only).
//! - [`clipboard`] - host clipboard conventions used by Rozi's default interaction policy.
//! - `errno` (Unix only) - the per-libc `errno` accessor the signal handlers in [`cursor`] and
//!   [`server_lifecycle`] need to save and restore it around their writes.
//! - [`ipc`] - transport-neutral `IpcEndpoint`/`IpcListener`/`IpcConnection`/`BoundEndpoint`/
//!   `EndpointRegistry` (Phase 5), wired into `control.rs`, `session/client.rs`,
//!   `session/discovery.rs`, `session/server/*`, `cli.rs`, and `ops/session.rs`. Unix-domain sockets
//!   on Linux/macOS; secured named pipes on Windows.
//! - [`server_lifecycle`] - background server spawn, hangup/console-control handling, protocol-first
//!   shutdown with a signal courtesy path, Windows Job Object orphan containment, and forced
//!   termination with `SIGKILL`/`TerminateProcess` escalation (Phase 5b).
//! - [`shell_integration`] - shipped per-shell integration scripts and their injection points
//!   (Phase 8): bash, zsh, fish, PowerShell, and cmd.
//! - [`process`] - the `ProcessInspector` trait plus per-OS `cwd`/`foreground_program` fallbacks
//!   (Phase 9), wired into `session::server`'s pane-runtime-state computation (Phase 6). Windows
//!   reads the pane's descendant process tree for agent identity only, plus agents a Git Bash pane
//!   started outside that tree, found by a per-spawn marker in their environment; it has no cwd
//!   or foreground job.
//! - [`ansi`] - whether plain stdout (help, not the TUI) can render SGR styling, including the
//!   Windows virtual-terminal switch a legacy console needs before it can.
//! - [`notifications`] - desktop notifications (Phase 10).
//! - [`sound`] - best-effort alert cue playback.
//! - [`open_file`] - launch a local file with the platform's default application, and
//!   [`runs_when_opened`], which says when that would run the file instead.
//! - [`install`] - thin rozi path/policy adapter over the `relswap` signed-release engine.
//! - [`install_source`] - which distribution channel produced the running binary, so an install
//!   `relswap` does not own can still be told how to update itself, and where each channel puts
//!   the build that replaces it.
//! - [`relaunch`] - replacing the client process with another rozi binary: `exec` on Unix, a waited
//!   child on Windows, and the file identity that notices a binary changing under its path.
//!
//! Every Windows code path in here type-checks under `cargo check --target x86_64-pc-windows-gnu`
//! and is exercised by Windows CI, but was **written without a Windows host in the authoring
//! workspace**; treat CI as the first real verification of any of it.

pub(crate) mod attachments;
pub(crate) mod desktop_drop;
pub(crate) mod desktop_identity;
pub(crate) mod desktop_instance;
pub mod fs_security;
pub mod install;
pub mod install_source;
pub mod paths;
pub mod persist;
pub mod user;

pub mod ansi;
pub mod clipboard;
pub mod command;
pub mod cursor;
pub mod elevation;
pub mod environment;
#[cfg(unix)]
pub(crate) mod errno;
pub(crate) mod extensions;
pub mod ipc;
pub mod login_environment;
#[cfg(unix)]
pub(crate) mod native_pane;
pub mod notifications;
pub mod process;
pub mod progress;
pub mod relaunch;
pub mod server_lifecycle;
pub mod shell_integration;
/// Host system-sleep guards; display sleep remains allowed.
pub mod sleep_inhibit;
pub mod sound;
pub mod ssh_server;

mod opener;
pub use opener::{open_file, reaches_network, runs_when_opened};

#[doc(hidden)]
pub mod media_fixture;
