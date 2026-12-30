use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tui_lipan::FloatRect;

use crate::layout::model::WORKSPACE_COUNT;
use crate::layout::tiling::DwindleTree;
use crate::layout::tiling::append_tiled_window;
use crate::layout::tree_ser::{SerializedTree, from_dwindle, to_dwindle};
use crate::pane::id::PaneId;
use crate::state::{Pane, State, Workspace};

pub fn load_profile(path: &Path) -> Result<Profile, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("Could not read profile {}: {err}", path.display()))?;
    Profile::from_toml_str(&text)
        .map_err(|err| format!("Could not parse profile {}: {err}", path.display()))
}

pub fn save_profile(path: &Path, profile: &Profile) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|err| {
            format!(
                "Could not create profile directory {}: {err}",
                parent.display()
            )
        })?;
    }

    let text = profile
        .to_toml_string()
        .map_err(|err| format!("Could not serialize profile {}: {err}", path.display()))?;

    std::fs::write(path, text)
        .map_err(|err| format!("Could not write profile {}: {err}", path.display()))
}

/// Resolve the session-autosave file path: the configured override, else
/// `$XDG_STATE_HOME/rozi/session.toml` (falling back to `~/.local/state/…`).
pub fn session_path(config: &crate::config::Config) -> Option<PathBuf> {
    if let Some(path) = &config.session.path {
        return Some(path.clone());
    }
    // No usable state-directory source at all: autosave silently does nothing rather than falling
    // back to a cwd-relative `.local/state`.
    crate::platform::paths::state_dir_if_available(
        &crate::platform::paths::PlatformEnv::from_process(),
    )
    .map(|dir| dir.join("session.toml"))
}

/// Write the live layout to the session file when `[session] autosave` is enabled. Called
/// synchronously just before quit, so failures are reported once the terminal is restored (toasts
/// won't render, and stderr still belongs to the TUI).
pub fn persist_session_if_enabled(state: &State) {
    if !state.config.session.autosave {
        return;
    }
    persist_session_to_disk(state);
}

/// Always write the live layout on detach from local mode so leaving the client is recoverable.
pub fn persist_session_on_detach(state: &State) {
    persist_session_to_disk(state);
}

fn persist_session_to_disk(state: &State) {
    let Some(path) = session_path(&state.config) else {
        return;
    };
    let profile = profile_from_state(state);
    // A path the user named is theirs to place, and gets an ordinary write. The default lives in
    // rozi's own state directory, where the snapshot is written private — it records the layout,
    // every pane's working directory, and the commands they were launched with, none of which has
    // any reason to be world-readable.
    let result = if state.config.session.path.is_some() {
        save_profile(&path, &profile)
    } else {
        save_session_snapshot(&path, &profile)
    };
    if let Err(err) = result {
        crate::app::exit_report::defer(format!("session autosave failed: {err}"));
    }
}

/// Write the autosave into rozi's own state directory: `0700` directory, `0600` file, replaced
/// atomically.
///
/// The rename matters as much as the mode. This runs at quit, so a write interrupted in place would
/// leave a truncated snapshot as the thing the next launch restores from; renaming a finished file
/// over the old one means the previous layout survives anything short of a completed write. It also
/// repairs a snapshot left world-readable by an older rozi, since the replacement carries the new
/// file's mode rather than the old one's.
fn save_session_snapshot(path: &Path, profile: &Profile) -> Result<(), String> {
    let env = crate::platform::paths::PlatformEnv::from_process();
    let directory = crate::platform::paths::private_state_dir(&env).map_err(|err| {
        format!(
            "Could not prepare the state directory {}: {err}",
            crate::platform::paths::state_dir(&env).display()
        )
    })?;
    write_session_snapshot(&directory, path, profile)
}

/// The write itself, given a directory already established as private. Split out so the file mode
/// and the replacement can be tested without reaching for the process environment.
fn write_session_snapshot(directory: &Path, path: &Path, profile: &Profile) -> Result<(), String> {
    let text = profile
        .to_toml_string()
        .map_err(|err| format!("Could not serialize the session snapshot: {err}"))?;
    // Unique per process: `write_private_file` refuses to truncate an existing path, so a temporary
    // left behind by a killed rozi must not be the name this one tries to reuse.
    let temporary = directory.join(format!(".session.{}.toml", std::process::id()));
    let _ = std::fs::remove_file(&temporary);
    crate::platform::fs_security::write_private_file(&temporary, text.as_bytes()).map_err(
        |err| {
            format!(
                "Could not write the session snapshot {}: {err}",
                temporary.display()
            )
        },
    )?;
    std::fs::rename(&temporary, path).map_err(|err| {
        let _ = std::fs::remove_file(&temporary);
        format!(
            "Could not replace the session snapshot {}: {err}",
            path.display()
        )
    })
}

pub fn profile_from_state(state: &State) -> Profile {
    Profile {
        version: 1,
        active_workspace: state.current().active_workspace,
        workspaces: state
            .current()
            .workspaces
            .iter()
            .enumerate()
            .filter(|(_, workspace)| {
                workspace
                    .panes
                    .iter()
                    .any(|pane| !pane.closing && pane.linked.is_none())
            })
            .map(|(index, workspace)| workspace_profile_from_state(index, workspace))
            .collect(),
    }
}

pub fn restore_state_from_profile(
    config: crate::config::Config,
    theme: tui_lipan::Theme,
    profile: Profile,
) -> State {
    // A profile only ever seeds the *attachment* (the window-manager layout); everything else on
    // `State` is the same as a fresh launch, so build one and drop the profile's attachment in.
    match attachment_from_profile(&config, profile) {
        Some(attachment) => {
            let mut state = State::new(config, theme);
            state.attachment = attachment;
            state
        }
        None => State::new(config, theme),
    }
}

/// A profile chosen to seed a session, loaded ahead of time.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoadedProfile {
    pub name: String,
    pub path: PathBuf,
    pub profile: Profile,
}

/// `[worktrees] profile`, loaded. `Ok(None)` when none is configured.
///
/// `remote` says the session lives on another host. A profile is a file on this machine, and a pane
/// directory it names outside the repository is a directory on this machine too: rebasing cannot
/// carry it to the host, and spawning there would land in whatever happens to share the path. Such
/// a profile is refused for a remote worktree, so the session starts as one shell in its checkout.
pub(crate) fn load_worktree_profile(
    config: &crate::config::Config,
    checkouts: &[String],
    remote: bool,
) -> Result<Option<LoadedProfile>, String> {
    let Some(name) = config.worktrees.profile.as_deref() else {
        return Ok(None);
    };
    let path = crate::config::profile_path_for_name(name);
    let profile = load_profile(&path)
        .map_err(|err| format!("Worktree profile `{name}` failed to load: {err}"))?;
    if remote && let Some(outside) = first_directory_outside(&profile, checkouts) {
        return Err(format!(
            "Worktree profile `{name}` skipped: {outside} is outside the repository, and this \
             session runs on another host"
        ));
    }
    Ok(Some(LoadedProfile {
        name: name.to_string(),
        path,
        profile,
    }))
}

/// The first pane directory in `profile` that no checkout contains, as the pane would get it.
fn first_directory_outside(profile: &Profile, checkouts: &[String]) -> Option<String> {
    profile
        .workspaces
        .iter()
        .flat_map(|workspace| &workspace.panes)
        .filter_map(|pane| pane.cwd.as_ref())
        .map(|cwd| {
            crate::config::expand_path(cwd)
                .to_string_lossy()
                .into_owned()
        })
        .find(|cwd| innermost_checkout_rest(cwd, checkouts).is_none())
}

/// The attachment and intent a new session for the checkout at `path` starts from.
///
/// Without a profile it is one shell in the checkout. A profile is rebased onto the checkout with
/// [`rebase_onto_worktree`], so its panes stay inside this worktree rather than returning to the
/// checkout the profile was saved in. `checkouts` lists the repository's worktrees on the session
/// host.
pub(crate) fn worktree_session_seed(
    config: &crate::config::Config,
    path: &str,
    checkouts: &[String],
    profile: Option<LoadedProfile>,
) -> (crate::state::Attachment, crate::state::AttachIntent) {
    let seeded = profile.and_then(|loaded| {
        let attachment = attachment_from_profile(config, loaded.profile)?;
        Some((attachment, (loaded.name, loaded.path)))
    });
    let (attachment, profile) = match seeded {
        Some((mut attachment, profile)) => {
            rebase_onto_worktree(&mut attachment, checkouts, path);
            (attachment, Some(profile))
        }
        None => {
            let mut attachment = crate::state::fresh_default_attachment(config);
            attachment.workspaces[0].panes[0].identity.cwd = Some(path.to_string());
            (attachment, None)
        }
    };
    (
        attachment,
        crate::state::AttachIntent::WorktreeSeed {
            path: path.to_string(),
            profile,
        },
    )
}

/// Point a seeded attachment's panes at the checkout `target`.
///
/// A pane directory inside any of the repository's `checkouts` moves to the same place inside
/// `target`, so `/repo/frontend` becomes `/repo-worktrees/feat/frontend`. A directory outside the
/// repository stays where it is, and a pane without one starts at `target`.
///
/// These are session-host paths, which may follow another operating system's rules, so they are
/// compared as text split on either separator rather than through this machine's path handling.
pub(crate) fn rebase_onto_worktree(
    attachment: &mut crate::state::Attachment,
    checkouts: &[String],
    target: &str,
) {
    for pane in attachment
        .workspaces
        .iter_mut()
        .flat_map(|workspace| workspace.panes.iter_mut())
    {
        let rebased = match pane.identity.cwd.as_deref() {
            None => target.to_string(),
            Some(cwd) => {
                rebase_host_path(cwd, checkouts, target).unwrap_or_else(|| cwd.to_string())
            }
        };
        pane.identity.cwd = Some(rebased);
    }
}

/// A session-host path parsed for comparison, lexically: this machine's path rules may not be the
/// host's, and the directories need not exist here.
#[derive(Debug, PartialEq, Eq)]
struct HostPath<'a> {
    /// `/`, a drive such as `C:`, or a UNC share such as `\\server\share`.
    root: String,
    /// Components below the root, with `.` and `..` already resolved.
    parts: Vec<&'a str>,
    /// Windows rules: names compare without regard to case.
    windows: bool,
}

impl<'a> HostPath<'a> {
    /// The root decides which rules apply. A drive (`C:\`) or UNC share (`\\server\share`,
    /// or `//server/share` as Git on Windows spells it) is Windows: either slash separates, and
    /// names compare without regard to case. A `/` root is Unix: only `/` separates, so a
    /// backslash is part of a name, and names are case-sensitive.
    ///
    /// `None` for a path whose place in a repository cannot be known: a relative one, a Windows
    /// path rooted at the current drive (`\repo`, `C:repo`), or one whose `..` climbs above
    /// its root.
    fn parse(path: &'a str) -> Option<Self> {
        let bytes = path.as_bytes();
        let windows_separator = |byte: u8| byte == b'/' || byte == b'\\';
        const WINDOWS: &[char] = &['/', '\\'];
        const UNIX: &[char] = &['/'];
        let (root, rest, windows) =
            if bytes.len() >= 2 && windows_separator(bytes[0]) && windows_separator(bytes[1]) {
                // UNC: the server and share are part of the root.
                let mut pieces = path[2..].splitn(3, WINDOWS);
                let server = pieces.next().filter(|piece| !piece.is_empty())?;
                let share = pieces.next().filter(|piece| !piece.is_empty())?;
                (
                    format!("\\\\{server}\\{share}"),
                    pieces.next().unwrap_or(""),
                    true,
                )
            } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                if bytes.len() > 2 && !windows_separator(bytes[2]) {
                    return None;
                }
                (path[..2].to_string(), &path[2..], true)
            } else if bytes.first() == Some(&b'/') {
                ("/".to_string(), path, false)
            } else {
                return None;
            };
        let mut parts = Vec::new();
        for part in rest.split(if windows { WINDOWS } else { UNIX }) {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                part => parts.push(part),
            }
        }
        Some(Self {
            root,
            parts,
            windows,
        })
    }

    /// The components of `self` below `ancestor`, or `None` when `ancestor` does not contain it.
    fn below(&self, ancestor: &HostPath) -> Option<&[&'a str]> {
        let ignore_case = self.windows || ancestor.windows;
        let same = |a: &str, b: &str| {
            if ignore_case {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        (same(&self.root, &ancestor.root)
            && ancestor.parts.len() <= self.parts.len()
            && ancestor
                .parts
                .iter()
                .zip(&self.parts)
                .all(|(a, b)| same(a, b)))
        .then(|| &self.parts[ancestor.parts.len()..])
    }
}

/// The components of `cwd` below the innermost checkout containing it, or `None` when no checkout
/// contains it, including when `cwd` is relative or climbs out through `..`.
fn innermost_checkout_rest<'a>(cwd: &'a str, checkouts: &[String]) -> Option<Vec<&'a str>> {
    let cwd = HostPath::parse(cwd)?;
    checkouts
        .iter()
        .filter_map(|checkout| HostPath::parse(checkout))
        // A checkout at a bare root would contain everything on the host.
        .filter(|checkout| !checkout.parts.is_empty())
        .filter_map(|checkout| {
            cwd.below(&checkout)
                .map(|rest| (checkout.parts.len(), rest.to_vec()))
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, rest)| rest)
}

/// `cwd` moved from the innermost checkout containing it into `target`, or `None` when no checkout
/// contains it.
fn rebase_host_path(cwd: &str, checkouts: &[String], target: &str) -> Option<String> {
    let rest = innermost_checkout_rest(cwd, checkouts)?;
    let separator = if target.contains('\\') && !target.contains('/') {
        '\\'
    } else {
        '/'
    };
    let mut rebased = target.trim_end_matches(['/', '\\']).to_string();
    if rebased.is_empty() {
        rebased.push(separator);
    }
    for part in rest {
        if !rebased.ends_with(separator) {
            rebased.push(separator);
        }
        rebased.push_str(part);
    }
    Some(rebased)
}

/// The seed a session starts from when the user named no recipe for it, paired with the attach
/// intent that records where it came from: the configured `[profile] default` when one is set and
/// loads, otherwise a single shell.
///
/// Startup resolves the same default separately (see `AppRoot::create_state`). Every *other*
/// path that opens a blank session goes through here, which is what makes `[profile] default` mean
/// "every session I did not otherwise specify" rather than "only the first one this process
/// opened".
///
/// A default that is missing or unreadable falls back to a blank session instead of refusing to
/// open one: startup already reported the failure, and the session the user asked for should still
/// appear.
pub(crate) fn default_session_seed(
    config: &crate::config::Config,
) -> (crate::state::Attachment, crate::state::AttachIntent) {
    let blank = || {
        (
            crate::state::fresh_default_attachment(config),
            crate::state::AttachIntent::Plain,
        )
    };
    let Some(name) = config.profile.default.as_deref() else {
        return blank();
    };
    let path = crate::config::profile_path_for_name(name);
    let Ok(profile) = load_profile(&path) else {
        return blank();
    };
    match attachment_from_profile(config, profile) {
        Some(attachment) => (
            attachment,
            crate::state::AttachIntent::ProfileSeed {
                profile: name.to_string(),
                path,
            },
        ),
        None => blank(),
    }
}

/// Build the window-manager attachment a profile describes: its workspaces, panes (as identities,
/// not yet PTY-backed), tile trees, focus, and active workspace. Returns `None` when the profile has
/// no panes, so the caller falls back to a fresh default attachment. The panes are spawned on the
/// session server once the attach completes (see `spawn_state_panes_on_session`).
pub(crate) fn attachment_from_profile(
    config: &crate::config::Config,
    profile: Profile,
) -> Option<crate::state::Attachment> {
    if profile
        .workspaces
        .iter()
        .all(|workspace| workspace.panes.is_empty())
    {
        return None;
    }

    let scrollback = config.scrollback;
    let mut workspaces: Vec<Workspace> = (0..WORKSPACE_COUNT).map(Workspace::new).collect();
    // Workspaces the profile does not name inherit the configured default; the ones it does name
    // overwrite `layout_kind` from the saved profile below.
    for workspace in &mut workspaces {
        workspace.layout_kind = config.layout.default;
    }
    let mut next_pane_id = 1;

    for workspace_profile in profile.workspaces {
        if workspace_profile.index >= WORKSPACE_COUNT {
            continue;
        }

        let workspace = &mut workspaces[workspace_profile.index];
        workspace.name = workspace_profile
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        workspace.synchronized = workspace_profile.synchronized;
        workspace.layout_kind = workspace_profile.layout;
        if !workspace_profile.split_ratios.is_empty() {
            workspace.split_ratios = workspace_profile.split_ratios.clone();
        }

        let mut profile_pane_ids = HashMap::new();
        for pane_profile in &workspace_profile.panes {
            let id = pane_profile.pane_id.unwrap_or(next_pane_id);
            next_pane_id = next_pane_id.max(id.saturating_add(1));
            profile_pane_ids.insert(pane_profile.id, id);

            let mut pane = Pane::new(id, scrollback, pane_profile.rect.unwrap_or_default().into());
            let profile_name = pane_profile
                .name
                .clone()
                .or_else(|| pane_profile.title.clone());
            pane.identity.custom_title = profile_name.clone();
            pane.identity.profile_name = profile_name;
            pane.identity.cwd = pane_profile.cwd.as_ref().map(|path| {
                crate::config::expand_path(path)
                    .to_string_lossy()
                    .to_string()
            });
            pane.identity.launch = pane_profile
                .argv
                .clone()
                .and_then(|argv| crate::pane::launch::PaneLaunch::direct(argv).ok())
                .or_else(|| {
                    pane_profile
                        .command
                        .clone()
                        .filter(|command| !command.trim().is_empty())
                        .map(crate::pane::launch::PaneLaunch::shell)
                });
            // Profile commands are replayed through the interactive shell (typed at the prompt)
            // rather than the command-runner shell: they were captured from what the user ran
            // interactively, so aliases, shell functions, and rc-file PATH entries must resolve.
            pane.identity.replay = matches!(
                pane.identity.launch.as_ref(),
                Some(crate::pane::launch::PaneLaunch::Shell { .. })
            );
            pane.identity.keep_open = pane_profile.keep_open;
            pane.place = pane_profile.place;
            pane.floating = pane_profile.floating;
            pane.fullscreen = pane_profile.fullscreen;
            pane.pinned = pane_profile.pinned && pane.floating && !pane.fullscreen;
            pane.set_minimized(pane_profile.minimized && pane.floating && !pane.fullscreen);
            pane.scrollable_width = crate::layout::tiling::sanitize_scrollable_width(
                pane_profile
                    .scrollable_width
                    .unwrap_or(crate::layout::model::DEFAULT_SCROLLABLE_WIDTH),
            );
            workspace.panes.push(pane);
        }

        workspace.ensure_places(None, (80, 24));
        workspace.focused_pane = workspace_profile
            .focused_pane
            .and_then(|profile_id| profile_pane_ids.get(&profile_id).copied())
            .or_else(|| workspace.panes.first().map(|pane| pane.id));

        workspace.tile_tree = workspace_profile
            .tree
            .as_ref()
            .and_then(|tree| restore_dwindle_tree(tree, &profile_pane_ids));

        if workspace.tile_tree.is_none() {
            let tiled_ids: Vec<PaneId> = workspace
                .panes
                .iter()
                .filter(|pane| !pane.floating)
                .map(|pane| pane.id)
                .collect();
            for id in tiled_ids {
                append_tiled_window(workspace, id);
            }
        }
    }

    let active_workspace = if profile.active_workspace < WORKSPACE_COUNT {
        profile.active_workspace
    } else {
        0
    };
    let focused_pane = workspaces[active_workspace].focused_pane;

    if workspaces
        .iter()
        .all(|workspace| workspace.panes.is_empty())
    {
        return None;
    }

    let mut attachment = crate::state::Attachment::new();
    attachment.workspaces = workspaces;
    attachment.active_workspace = active_workspace;
    attachment.focused_pane = focused_pane;
    attachment.next_pane_id = next_pane_id;
    Some(attachment)
}

pub fn replace_layout_from_profile(state: &mut State, mut profile: Profile, first_pane_id: PaneId) {
    if first_pane_id > 1
        && profile
            .workspaces
            .iter()
            .all(|workspace| workspace.panes.is_empty())
    {
        profile.workspaces = vec![WorkspaceProfile {
            index: 0,
            panes: vec![PaneProfile {
                id: 0,
                pane_id: Some(first_pane_id),
                ..PaneProfile::default()
            }],
            ..WorkspaceProfile::default()
        }];
    }
    if first_pane_id > 1 {
        let mut next = first_pane_id;
        for workspace in &mut profile.workspaces {
            for pane in &mut workspace.panes {
                pane.pane_id = Some(next);
                next = next.saturating_add(1);
            }
        }
    }
    let mut restored =
        restore_state_from_profile(state.config.clone(), state.theme.clone(), profile);
    let restored = restored.current_mut();
    let next_pane_id = restored.next_pane_id.max(first_pane_id);
    let current = state.current_mut();
    current.workspaces = std::mem::take(&mut restored.workspaces);
    current.active_workspace = restored.active_workspace;
    current.focused_pane = restored.focused_pane;
    current.next_pane_id = next_pane_id;
}

fn restore_dwindle_tree(
    tree: &ProfileTree,
    profile_pane_ids: &HashMap<PaneId, PaneId>,
) -> Option<DwindleTree> {
    to_dwindle(tree, &|pane| profile_pane_ids.get(pane).copied(), false)
}

fn workspace_profile_from_state(index: usize, workspace: &Workspace) -> WorkspaceProfile {
    let pane_indices: HashMap<PaneId, usize> = workspace
        .panes
        .iter()
        .filter(|pane| !pane.closing && pane.linked.is_none())
        .enumerate()
        .map(|(index, pane)| (pane.id, index))
        .collect();

    WorkspaceProfile {
        index,
        name: workspace.name.clone(),
        synchronized: workspace.synchronized,
        layout: workspace.layout_kind,
        split_ratios: workspace.split_ratios.clone(),
        focused_pane: workspace
            .focused_pane
            .and_then(|id| pane_indices.get(&id).copied())
            .map(|index| index as PaneId),
        tree: workspace
            .tile_tree
            .as_ref()
            .and_then(|tree| profile_tree_from_dwindle(tree, &pane_indices)),
        panes: workspace
            .panes
            .iter()
            .filter(|pane| !pane.closing && pane.linked.is_none())
            .enumerate()
            .map(|(index, pane)| {
                let (command, argv) = match pane.identity.launch.as_ref() {
                    Some(crate::pane::launch::PaneLaunch::Direct { argv }) => {
                        (None, Some(argv.clone()))
                    }
                    Some(crate::pane::launch::PaneLaunch::Shell { command }) => (
                        live_running_command(pane).or_else(|| Some(command.clone())),
                        None,
                    ),
                    None => (live_running_command(pane), None),
                };
                PaneProfile {
                    id: index as PaneId,
                    pane_id: Some(pane.id),
                    name: pane
                        .identity
                        .custom_title
                        .clone()
                        .or_else(|| pane.identity.profile_name.clone()),
                    title: pane.identity.custom_title.clone(),
                    cwd: pane.local_cwd().map(PathBuf::from),
                    command,
                    argv,
                    keep_open: pane.identity.keep_open,
                    place: pane.place,
                    floating: pane.floating,
                    fullscreen: pane.fullscreen,
                    pinned: pane.pinned,
                    minimized: pane.minimized,
                    rect: pane.floating.then_some(pane.floating_rect.into()),
                    scrollable_width: {
                        let width =
                            crate::layout::tiling::sanitize_scrollable_width(pane.scrollable_width);
                        (width != crate::layout::model::DEFAULT_SCROLLABLE_WIDTH).then_some(width)
                    },
                }
            })
            .collect(),
    }
}

/// The command a pane is running *right now*, if it is worth replaying on restore. See
/// [`crate::pane::launch::replayable_foreground_command`], which resurrection snapshots share.
fn live_running_command(pane: &Pane) -> Option<String> {
    crate::pane::launch::replayable_foreground_command(crate::pane::launch::ForegroundSnapshot {
        command_phase: pane.terminal.command_phase,
        program: pane.terminal.foreground_program.as_deref(),
        executable: pane.terminal.foreground_executable.as_deref(),
        arguments: &pane.terminal.foreground_arguments,
        remote: pane.terminal.cwd_host.is_some(),
        shell: pane.terminal.foreground_shell,
    })
}

fn profile_tree_from_dwindle(
    tree: &DwindleTree,
    pane_indices: &HashMap<PaneId, usize>,
) -> Option<ProfileTree> {
    from_dwindle(tree, &|id| {
        pane_indices.get(&id).copied().map(|pane| pane as PaneId)
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub version: u32,
    pub active_workspace: usize,
    pub workspaces: Vec<WorkspaceProfile>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            version: 1,
            active_workspace: 0,
            workspaces: Vec::new(),
        }
    }
}

impl Profile {
    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    pub fn from_toml_str(input: &str) -> Result<Self, String> {
        let profile: Self = toml::from_str(input).map_err(|error| error.to_string())?;
        for workspace in &profile.workspaces {
            let mut occupied = Vec::new();
            for pane in &workspace.panes {
                if let Some(place) = pane.place {
                    if !place.valid()
                        || (!pane.floating && occupied.iter().any(|&p| place.overlaps(p)))
                    {
                        return Err(format!(
                            "workspace {} pane {} has an invalid or overlapping place",
                            workspace.index, pane.id
                        ));
                    }
                    if !pane.floating {
                        occupied.push(place);
                    }
                }
                if pane.command.is_some() && pane.argv.is_some() {
                    return Err(format!(
                        "workspace {} pane {} declares both `command` and `argv`",
                        workspace.index, pane.id
                    ));
                }
                if let Some(argv) = &pane.argv {
                    crate::pane::launch::PaneLaunch::direct(argv.clone()).map_err(|error| {
                        format!("workspace {} pane {}: {error}", workspace.index, pane.id)
                    })?;
                }
            }
        }
        Ok(profile)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceProfile {
    pub index: usize,
    pub name: Option<String>,
    pub synchronized: bool,
    pub layout: ProfileLayoutKind,
    pub split_ratios: Vec<f32>,
    pub focused_pane: Option<PaneId>,
    pub tree: Option<ProfileTree>,
    pub panes: Vec<PaneProfile>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneProfile {
    pub id: PaneId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    pub name: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<PathBuf>,
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    pub keep_open: bool,
    pub floating: bool,
    pub fullscreen: bool,
    /// Carried to every workspace; only meaningful for a floating, non-fullscreen pane.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Shown only as a pill in the corner tray; only meaningful for a floating, non-fullscreen pane.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub minimized: bool,
    pub rect: Option<ProfileRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<crate::layout::spatial::Place>,
    /// Scrollable column width fraction; absent restores as [`crate::layout::model::DEFAULT_SCROLLABLE_WIDTH`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrollable_width: Option<f32>,
}

pub type ProfileTree = SerializedTree<PaneId>;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Default for ProfileRect {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        }
    }
}

impl From<FloatRect> for ProfileRect {
    fn from(rect: FloatRect) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            w: rect.w,
            h: rect.h,
        }
    }
}

impl From<ProfileRect> for FloatRect {
    fn from(rect: ProfileRect) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            w: rect.w,
            h: rect.h,
        }
    }
}

pub type ProfileLayoutKind = crate::layout::model::LayoutKind;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tree_ser::SerializedSplitAxis;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    use crate::config::Config;
    use crate::layout::model::{LayoutKind, SplitAxis};
    use crate::state::{Pane, State};
    use tui_lipan::Theme;

    /// `docs/profiles.md` points readers at this file as the profile format, so a schema change
    /// that leaves it behind hands them a broken starting point.
    #[test]
    fn documented_profile_example_still_loads() {
        let profile = Profile::from_toml_str(include_str!("../examples/profiles/dev.toml"))
            .expect("profile example parses");

        assert_eq!(profile.workspaces.len(), 1);
        let panes = &profile.workspaces[0].panes;
        assert_eq!(
            panes
                .iter()
                .map(|pane| pane.command.as_deref())
                .collect::<Vec<_>>(),
            [Some("lazygit"), Some("nvim")]
        );
    }

    #[test]
    fn client_scratchpad_is_excluded_from_profiles() {
        let mut state = State::new(Config::default(), Theme::default());
        let scratch_id = 1 << 31;
        state
            .scratch
            .panes
            .push(Pane::new(scratch_id, 100, tui_lipan::FloatRect::default()));
        crate::layout::tiling::append_tiled_window(&mut state.scratch, scratch_id);

        let profile = profile_from_state(&state);
        assert!(
            profile
                .workspaces
                .iter()
                .all(|workspace| { workspace.panes.iter().all(|pane| pane.id != scratch_id) })
        );
    }

    #[test]
    fn profile_tree_toml_shape_is_stable() {
        let profile = Profile {
            version: 1,
            active_workspace: 0,
            workspaces: vec![WorkspaceProfile {
                index: 0,
                name: Some("dev".to_string()),
                synchronized: true,
                layout: ProfileLayoutKind::Master,
                split_ratios: vec![0.4],
                focused_pane: Some(2),
                tree: Some(ProfileTree::Split {
                    axis: SerializedSplitAxis::Vertical,
                    ratio: 0.375,
                    first: Box::new(ProfileTree::Leaf { pane: 2 }),
                    second: Box::new(ProfileTree::Leaf { pane: 9 }),
                }),
                panes: Vec::new(),
            }],
        };

        assert_eq!(
            profile.to_toml_string().unwrap(),
            concat!(
                "version = 1\n",
                "active_workspace = 0\n",
                "\n",
                "[[workspaces]]\n",
                "index = 0\n",
                "name = \"dev\"\n",
                "synchronized = true\n",
                "layout = \"master\"\n",
                "split_ratios = [0.4]\n",
                "focused_pane = 2\n",
                "panes = []\n",
                "\n",
                "[workspaces.tree]\n",
                "kind = \"split\"\n",
                "axis = \"vertical\"\n",
                "ratio = 0.375\n",
                "\n",
                "[workspaces.tree.first]\n",
                "kind = \"leaf\"\n",
                "pane = 2\n",
                "\n",
                "[workspaces.tree.second]\n",
                "kind = \"leaf\"\n",
                "pane = 9\n",
            )
        );
    }

    fn assert_rect_eq(actual: ProfileRect, expected: ProfileRect) {
        assert_eq!(actual, expected);
    }

    fn cwd_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn a_pinned_minimized_pane_survives_a_profile_round_trip() {
        let mut state = State::new(Config::default(), Theme::default());
        let rect = FloatRect {
            x: 11.0,
            y: 7.0,
            w: 40.0,
            h: 12.0,
        };
        let mut pinned = Pane::new(2, state.config.scrollback, rect);
        pinned.floating = true;
        pinned.pinned = true;
        pinned.minimized = true;
        state.current_mut().workspaces[0].panes.push(pinned);

        let mut profile = profile_from_state(&state);
        let text = toml::to_string(&profile).expect("serialize");
        assert_eq!(text.matches("pinned = true").count(), 1, "{text}");
        assert_eq!(text.matches("minimized = true").count(), 1, "{text}");
        let restored = State::from_profile(Config::default(), Theme::default(), profile.clone());
        let panes = &restored.current().workspaces[0].panes;
        assert!(
            panes
                .iter()
                .any(|pane| pane.floating && pane.pinned && pane.minimized)
        );
        assert!(
            panes
                .iter()
                .any(|pane| !pane.floating && !pane.pinned && !pane.minimized)
        );

        // A pin or a minimize written on a tiled or fullscreen pane is ignored.
        for pane in &mut profile.workspaces[0].panes {
            pane.pinned = true;
            pane.minimized = true;
            pane.fullscreen = pane.floating;
        }
        let restored = State::from_profile(Config::default(), Theme::default(), profile);
        assert!(
            restored.current().workspaces[0]
                .panes
                .iter()
                .all(|pane| !pane.pinned && !pane.minimized)
        );
    }

    #[test]
    fn snapshot_preserves_custom_name_and_floating_rect() {
        let mut state = State::new(Config::default(), Theme::default());
        let first = state.current_mut().workspaces[0]
            .panes
            .first_mut()
            .expect("initial pane");
        first.set_custom_title("editor");
        first.identity.profile_name = Some("profile-editor".to_string());
        first.identity.cwd = Some("/tmp/rozi-profile-test".to_string());
        first.identity.launch = Some(crate::pane::launch::PaneLaunch::shell("nvim src/main.rs"));
        first.fullscreen = true;
        state.current_mut().workspaces[0].split_ratios[0] = 0.63;

        let floating_rect = FloatRect {
            x: 11.0,
            y: 7.0,
            w: 91.0,
            h: 31.0,
        };
        let mut floating = Pane::new(2, state.config.scrollback, floating_rect);
        floating.floating = true;
        floating.pinned = true;
        floating.identity.profile_name = Some("scratch".to_string());
        state.current_mut().workspaces[0].panes.push(floating);
        state.current_mut().workspaces[0].focused_pane = Some(2);
        state.current_mut().focused_pane = Some(2);

        let profile = profile_from_state(&state);

        assert_eq!(profile.version, 1);
        assert_eq!(profile.active_workspace, 0);
        let workspace = &profile.workspaces[0];
        assert!(!workspace.synchronized);
        assert_eq!(workspace.focused_pane, Some(1));
        assert_eq!(workspace.split_ratios[0], 0.63);
        assert_eq!(workspace.panes.len(), 2);
        assert_eq!(workspace.panes[0].id, 0);
        assert_eq!(workspace.panes[0].pane_id, Some(1));
        assert_eq!(workspace.panes[0].name.as_deref(), Some("editor"));
        assert_eq!(workspace.panes[0].title.as_deref(), Some("editor"));
        assert_eq!(
            workspace.panes[0].cwd.as_deref(),
            Some(std::path::Path::new("/tmp/rozi-profile-test"))
        );
        assert_eq!(
            workspace.panes[0].command.as_deref(),
            Some("nvim src/main.rs")
        );
        assert!(!workspace.panes[0].floating);
        assert!(workspace.panes[0].fullscreen);
        assert_eq!(workspace.panes[1].id, 1);
        assert_eq!(workspace.panes[1].pane_id, Some(2));
        assert_eq!(workspace.panes[1].name.as_deref(), Some("scratch"));
        assert_eq!(workspace.panes[1].title.as_deref(), None);
        assert!(workspace.panes[1].floating);
        assert!(workspace.panes[1].pinned);
        assert!(!workspace.panes[0].pinned);
        assert_rect_eq(
            workspace.panes[1].rect.expect("floating rect"),
            floating_rect.into(),
        );
        assert_eq!(workspace.tree, Some(ProfileTree::Leaf { pane: 0 }));
    }

    #[test]
    fn restore_preserves_explicit_session_pane_ids_and_tree() {
        let profile = Profile {
            workspaces: vec![WorkspaceProfile {
                index: 0,
                focused_pane: Some(1),
                tree: Some(ProfileTree::Split {
                    axis: SerializedSplitAxis::Horizontal,
                    ratio: 0.42,
                    first: Box::new(ProfileTree::Leaf { pane: 0 }),
                    second: Box::new(ProfileTree::Leaf { pane: 1 }),
                }),
                panes: vec![
                    PaneProfile {
                        id: 0,
                        pane_id: Some(2),
                        ..PaneProfile::default()
                    },
                    PaneProfile {
                        id: 1,
                        pane_id: Some(3),
                        ..PaneProfile::default()
                    },
                ],
                ..WorkspaceProfile::default()
            }],
            ..Profile::default()
        };

        let state = State::from_profile(Config::default(), Theme::default(), profile);
        let workspace = &state.current().workspaces[0];

        assert_eq!(
            workspace
                .panes
                .iter()
                .map(|pane| pane.id)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(workspace.focused_pane, Some(3));
        assert_eq!(state.current().next_pane_id, 4);
        assert_eq!(
            workspace.tile_tree,
            Some(DwindleTree::Split {
                axis: SplitAxis::Horizontal,
                ratio: 0.42,
                first: Box::new(DwindleTree::Leaf(2)),
                second: Box::new(DwindleTree::Leaf(3)),
            })
        );
    }

    #[test]
    fn cleared_restored_name_does_not_round_trip_old_profile_name() {
        let profile = Profile {
            workspaces: vec![WorkspaceProfile {
                index: 0,
                panes: vec![PaneProfile {
                    id: 0,
                    name: Some("server".to_string()),
                    ..PaneProfile::default()
                }],
                ..WorkspaceProfile::default()
            }],
            ..Profile::default()
        };
        let mut state = State::from_profile(Config::default(), Theme::default(), profile);
        let pane_id = state.current().workspaces[0].panes[0].id;

        crate::ops::identity::rename_pane_in_workspaces(
            &mut state.current_mut().workspaces,
            pane_id,
            "",
        );
        let snapshot = profile_from_state(&state);
        let restored = State::from_profile(Config::default(), Theme::default(), snapshot);

        assert_eq!(
            restored.current().workspaces[0].panes[0]
                .identity
                .custom_title,
            None
        );
        assert_eq!(
            restored.current().workspaces[0].panes[0]
                .identity
                .profile_name,
            None
        );
    }

    /// A default that is not configured, or cannot be read, must still yield a working session
    /// rather than blocking one from opening.
    #[test]
    fn default_seed_falls_back_to_a_blank_session() {
        let config = Config::default();
        assert!(config.profile.default.is_none());
        let (attachment, intent) = default_session_seed(&config);
        assert_eq!(attachment.workspaces[0].panes.len(), 1);
        assert!(matches!(intent, crate::state::AttachIntent::Plain));

        let mut config = Config::default();
        config.profile.default = Some("rozi-no-such-profile-xyzzy".to_string());
        let (attachment, intent) = default_session_seed(&config);
        assert_eq!(attachment.workspaces[0].panes.len(), 1);
        assert!(
            matches!(intent, crate::state::AttachIntent::Plain),
            "an unreadable default must not claim the session came from it"
        );
    }

    #[test]
    fn rebasing_moves_repository_paths_into_the_checkout_and_leaves_the_rest() {
        let checkouts = [
            "/src/rozi".to_string(),
            "/src/rozi/.worktrees/nested".to_string(),
            "/src/rozi-worktrees/old".to_string(),
        ];
        let target = "/src/rozi-worktrees/feat/";
        for (cwd, expected) in [
            ("/src/rozi", Some("/src/rozi-worktrees/feat")),
            (
                "/src/rozi/frontend/src",
                Some("/src/rozi-worktrees/feat/frontend/src"),
            ),
            // Captured in another checkout of the same repository.
            (
                "/src/rozi-worktrees/old/docs",
                Some("/src/rozi-worktrees/feat/docs"),
            ),
            // The innermost checkout wins, so a nested worktree is not mistaken for a directory.
            (
                "/src/rozi/.worktrees/nested/api",
                Some("/src/rozi-worktrees/feat/api"),
            ),
            // A shared prefix is not containment.
            ("/src/rozi-tools", None),
            ("/home/me", None),
        ] {
            assert_eq!(
                rebase_host_path(cwd, &checkouts, target).as_deref(),
                expected,
                "{cwd}"
            );
        }

        // Another host's paths are compared as text and rebuilt with the target's separator.
        let windows = ["C:/code/repo".to_string()];
        assert_eq!(
            rebase_host_path(
                "C:\\code\\repo\\web",
                &windows,
                "C:\\code\\repo-worktrees\\x"
            )
            .as_deref(),
            Some("C:\\code\\repo-worktrees\\x\\web")
        );

        let checkouts = ["C:/Code/Repo".to_string()];
        assert_eq!(
            rebase_host_path(
                "c:\\code\\repo\\Web",
                &checkouts,
                "C:\\code\\repo-worktrees\\x"
            )
            .as_deref(),
            Some("C:\\code\\repo-worktrees\\x\\Web")
        );
        // POSIX names are case-sensitive: this is a different directory.
        assert_eq!(
            rebase_host_path("/Src/Rozi/web", &["/src/rozi".to_string()], "/wt/x"),
            None
        );
    }

    /// Containment is decided on lexically normalized, rooted paths: a `..` that climbs out of the
    /// checkout, or a relative path, is never "inside the repository", which is what a remote
    /// profile is checked against.
    #[test]
    fn containment_resolves_dot_dot_and_requires_a_rooted_path() {
        let inside = |cwd: &str, checkout: &str| {
            innermost_checkout_rest(cwd, &[checkout.to_string()]).is_some()
        };
        assert!(!inside("/src/rozi/../outside", "/src/rozi"));
        assert!(!inside("src/rozi/frontend", "/src/rozi"));
        assert!(!inside("C:\\Code\\Repo\\..\\outside", "C:\\Code\\Repo"));
        assert!(inside("C:\\Code\\Repo\\Web", "c:\\code\\repo"));

        // Resolved `..` that stays inside is fine, and so is `.`.
        assert_eq!(
            innermost_checkout_rest("/src/rozi/docs/../web/./app", &["/src/rozi".into()]),
            Some(vec!["web", "app"])
        );
        // Climbing above the root, a drive-relative path, and another drive or share never match.
        assert!(!inside("/src/../../etc", "/src"));
        assert!(!inside("C:Repo\\web", "C:\\Repo"));
        assert!(!inside("D:\\Code\\Repo\\web", "C:\\Code\\Repo"));
        assert!(inside("\\\\host\\share\\repo\\web", "//HOST/share/repo"));
        assert!(!inside("\\\\other\\share\\repo\\web", "//host/share/repo"));
        // A checkout at a bare root would contain everything, so it contains nothing.
        assert!(!inside("/etc", "/"));

        // A `/` root is Unix: a backslash is part of a name, and names keep their case.
        assert_eq!(
            innermost_checkout_rest("/src/Foo\\Bar/web", &["/src/Foo\\Bar".into()]),
            Some(vec!["web"])
        );
        assert!(!inside("/src/Foo\\Bar/web", "/src/foo\\bar"));
        assert!(!inside("/src/Foo\\Bar", "/src/Foo"));
        // Rooted at the current drive, which is unknown here.
        assert!(!inside("\\Code\\Repo\\web", "C:\\Code\\Repo"));

        assert_eq!(
            rebase_host_path("/src/rozi/../outside", &["/src/rozi".into()], "/wt/feat"),
            None
        );
    }

    /// A profile is a file on this machine. On another host, a pane directory outside the
    /// repository cannot be rebased and would name an unrelated remote path, so the profile is
    /// skipped there; one whose directories all rebase still applies.
    #[test]
    fn a_remote_worktree_refuses_a_profile_with_directories_outside_the_repository() {
        let profiles = crate::config::profiles_dir();
        std::fs::create_dir_all(&profiles).expect("profiles dir");
        let pane = |id, cwd: Option<&str>| PaneProfile {
            id,
            cwd: cwd.map(PathBuf::from),
            ..PaneProfile::default()
        };
        let save = |name: &str, panes: Vec<PaneProfile>| {
            let profile = Profile {
                workspaces: vec![WorkspaceProfile {
                    index: 0,
                    panes,
                    ..WorkspaceProfile::default()
                }],
                ..Profile::default()
            };
            save_profile(&profiles.join(format!("{name}.toml")), &profile).expect("save profile");
        };
        save(
            "wt-outside",
            vec![
                pane(0, Some("/src/rozi/frontend")),
                pane(1, Some("/var/log")),
            ],
        );
        save(
            "wt-inside",
            vec![pane(0, Some("/src/rozi/frontend")), pane(1, None)],
        );
        let checkouts = ["/src/rozi".to_string(), "/wt/feat".to_string()];
        let mut config = Config::default();

        config.worktrees.profile = Some("wt-outside".into());
        assert!(matches!(
            load_worktree_profile(&config, &checkouts, false),
            Ok(Some(_))
        ));
        let refused = load_worktree_profile(&config, &checkouts, true).expect_err("refused");
        assert!(refused.contains("/var/log"), "{refused}");

        save("wt-escape", vec![pane(0, Some("/src/rozi/../outside"))]);
        config.worktrees.profile = Some("wt-escape".into());
        assert!(
            load_worktree_profile(&config, &checkouts, true).is_err(),
            "a `..` that climbs out of the repository is outside it"
        );

        config.worktrees.profile = Some("wt-inside".into());
        assert!(matches!(
            load_worktree_profile(&config, &checkouts, true),
            Ok(Some(_))
        ));

        let _ = std::fs::remove_file(profiles.join("wt-outside.toml"));
        let _ = std::fs::remove_file(profiles.join("wt-inside.toml"));
        let _ = std::fs::remove_file(profiles.join("wt-escape.toml"));
    }

    #[test]
    fn a_worktree_session_without_a_profile_is_one_shell_in_the_checkout() {
        let config = Config {
            cwd: Some("/source".into()),
            profile: crate::config::ProfileConfig {
                default: Some("dev".into()),
            },
            ..Default::default()
        };
        let (attachment, intent) =
            worktree_session_seed(&config, "/checkout/feature", &["/source".into()], None);
        assert_eq!(attachment.workspaces[0].panes.len(), 1);
        assert_eq!(
            attachment.workspaces[0].panes[0].identity.cwd.as_deref(),
            Some("/checkout/feature")
        );
        assert_eq!(
            intent,
            crate::state::AttachIntent::WorktreeSeed {
                path: "/checkout/feature".into(),
                profile: None,
            }
        );
    }

    #[test]
    fn a_worktree_profile_is_rebased_onto_the_checkout_and_recorded() {
        let pane = |id, cwd: Option<&str>| PaneProfile {
            id,
            cwd: cwd.map(PathBuf::from),
            ..PaneProfile::default()
        };
        let loaded = LoadedProfile {
            name: "dev".into(),
            path: PathBuf::from("/config/profiles/dev.toml"),
            profile: Profile {
                workspaces: vec![WorkspaceProfile {
                    index: 0,
                    panes: vec![
                        pane(0, Some("/src/rozi/frontend")),
                        pane(1, Some("/var/log")),
                        pane(2, None),
                    ],
                    ..WorkspaceProfile::default()
                }],
                ..Profile::default()
            },
        };
        let (attachment, intent) = worktree_session_seed(
            &Config::default(),
            "/wt/feat",
            &["/src/rozi".into(), "/wt/feat".into()],
            Some(loaded),
        );
        let cwds: Vec<_> = attachment.workspaces[0]
            .panes
            .iter()
            .map(|pane| pane.identity.cwd.as_deref())
            .collect();
        assert_eq!(
            cwds,
            [
                Some("/wt/feat/frontend"),
                Some("/var/log"),
                Some("/wt/feat")
            ]
        );
        assert_eq!(
            intent,
            crate::state::AttachIntent::WorktreeSeed {
                path: "/wt/feat".into(),
                profile: Some(("dev".into(), PathBuf::from("/config/profiles/dev.toml"))),
            }
        );
    }

    /// `[profile] default` has to seed *every* session opened without a recipe, not only the launch
    /// that started rozi - creating a session later used to silently start blank.
    #[test]
    fn default_seed_restores_the_configured_profile_and_records_its_origin() {
        // Resolved rather than chosen: `default_session_seed` looks the profile up by name under
        // the config directory, which `test_support` has already pointed at a scratch root.
        let profiles = crate::config::profiles_dir();
        std::fs::create_dir_all(&profiles).expect("profiles dir");

        let profile = Profile {
            workspaces: vec![WorkspaceProfile {
                index: 0,
                panes: vec![
                    PaneProfile {
                        id: 0,
                        ..PaneProfile::default()
                    },
                    PaneProfile {
                        id: 1,
                        ..PaneProfile::default()
                    },
                ],
                ..WorkspaceProfile::default()
            }],
            ..Profile::default()
        };
        save_profile(&profiles.join("work.toml"), &profile.clone()).expect("write default profile");

        let mut config = Config::default();
        config.profile.default = Some("work".to_string());
        let (attachment, intent) = default_session_seed(&config);

        let _ = std::fs::remove_file(profiles.join("work.toml"));

        assert_eq!(
            attachment.workspaces[0].panes.len(),
            2,
            "the default profile's layout should seed the session"
        );
        match intent {
            crate::state::AttachIntent::ProfileSeed { profile, .. } => assert_eq!(profile, "work"),
            other => panic!("expected the seed to record its origin profile, got {other:?}"),
        }
    }

    #[test]
    fn restore_expands_tilde_cwd_before_launch_identity_is_stored() {
        // `test_support` already points `$HOME` at this process's scratch root, so the expansion
        // has a home to resolve against without any test touching the real one.
        let home = crate::test_support::isolate_user_dirs();
        let profile = Profile {
            workspaces: vec![WorkspaceProfile {
                index: 0,
                panes: vec![PaneProfile {
                    id: 0,
                    cwd: Some(PathBuf::from("~/code/my-app")),
                    ..PaneProfile::default()
                }],
                ..WorkspaceProfile::default()
            }],
            ..Profile::default()
        };

        let state = State::from_profile(Config::default(), Theme::default(), profile);

        let expected = home.join("code/my-app").to_string_lossy().to_string();
        assert_eq!(
            state.current().workspaces[0].panes[0]
                .identity
                .cwd
                .as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn profile_round_trips_named_pane_and_tree() {
        let profile = Profile {
            version: 1,
            active_workspace: 0,
            workspaces: vec![WorkspaceProfile {
                index: 0,
                name: Some("main".to_string()),
                synchronized: true,
                layout: ProfileLayoutKind::Dwindle,
                split_ratios: vec![0.61, 0.39],
                focused_pane: Some(1),
                tree: Some(ProfileTree::Split {
                    axis: SerializedSplitAxis::Horizontal,
                    ratio: 0.58,
                    first: Box::new(ProfileTree::Leaf { pane: 0 }),
                    second: Box::new(ProfileTree::Leaf { pane: 1 }),
                }),
                panes: vec![
                    PaneProfile {
                        id: 0,
                        name: Some("editor".to_string()),
                        title: Some("editor".to_string()),
                        cwd: Some(PathBuf::from("/tmp/rozi-profile-test")),
                        command: Some("nvim src/main.rs".to_string()),
                        floating: false,
                        fullscreen: true,
                        pinned: false,
                        minimized: false,
                        rect: Some(ProfileRect {
                            x: 1.0,
                            y: 2.0,
                            w: 80.0,
                            h: 24.0,
                        }),
                        ..PaneProfile::default()
                    },
                    PaneProfile {
                        id: 1,
                        name: Some("shell".to_string()),
                        title: Some("shell".to_string()),
                        cwd: Some(PathBuf::from("/tmp/rozi-profile-test")),
                        command: Some("bash -l".to_string()),
                        floating: false,
                        fullscreen: false,
                        pinned: false,
                        minimized: false,
                        rect: Some(ProfileRect {
                            x: 81.0,
                            y: 2.0,
                            w: 80.0,
                            h: 24.0,
                        }),
                        ..PaneProfile::default()
                    },
                ],
            }],
        };

        let encoded = profile.to_toml_string().expect("profile serializes");
        let decoded = Profile::from_toml_str(&encoded).expect("profile parses");

        assert_eq!(decoded, profile);
    }

    #[test]
    fn old_profile_without_synchronized_loads_false() {
        let profile = Profile::from_toml_str(
            r#"
            version = 1
            active_workspace = 0

            [[workspaces]]
            index = 0

            [[workspaces.panes]]
            id = 0
            "#,
        )
        .expect("old profile parses");

        assert!(!profile.workspaces[0].synchronized);
        let state = State::from_profile(Config::default(), Theme::default(), profile);
        assert!(!state.current().workspaces[0].synchronized);
    }

    #[test]
    fn synchronized_workspace_round_trips_from_state() {
        let mut state = State::new(Config::default(), Theme::default());
        state.current_mut().workspaces[0].synchronized = true;

        let profile = profile_from_state(&state);
        let restored = State::from_profile(Config::default(), Theme::default(), profile);

        assert!(restored.current().workspaces[0].synchronized);
    }

    #[test]
    fn save_captures_local_runtime_identity_without_remote_paths_or_shells() {
        let mut state = State::new(Config::default(), Theme::default());
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.identity.cwd = Some("/local/fallback".to_string());
        pane.terminal.cwd = Some("/remote/project".to_string());
        pane.terminal.cwd_host = Some("server.example".to_string());
        pane.terminal.foreground_program = Some("nvim".to_string());

        let profile = profile_from_state(&state);
        let saved = &profile.workspaces[0].panes[0];
        assert_eq!(saved.cwd.as_deref(), Some(Path::new("/local/fallback")));
        assert_eq!(saved.command.as_deref(), Some("nvim"));

        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.cwd = Some("/local/project".to_string());
        pane.terminal.cwd_host = None;
        pane.terminal.foreground_program = Some("zsh".to_string());
        pane.terminal.foreground_shell = true;
        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(saved.cwd.as_deref(), Some(Path::new("/local/project")));
        assert_eq!(saved.command, None);

        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.identity.launch = Some(crate::pane::launch::PaneLaunch::shell("cargo test"));
        pane.terminal.foreground_program = Some("bash".to_string());
        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(saved.command.as_deref(), Some("cargo test"));
    }

    /// Which program is a shell is the session server's call, made on the host running the pane. A
    /// remote session's custom shell at its prompt, which this client's configuration never names,
    /// is still not a command to replay.
    #[test]
    fn save_trusts_the_server_on_which_program_is_a_shell() {
        use crate::session::protocol::PaneCommandPhase;

        let mut state = State::new(Config::default(), Theme::default());
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.cwd_host = Some("server.example".to_string());
        pane.terminal.command_phase = PaneCommandPhase::Unknown;
        pane.terminal.foreground_program = Some("xonsh".to_string());
        pane.terminal.foreground_shell = true;
        assert_eq!(
            profile_from_state(&state).workspaces[0].panes[0].command,
            None
        );

        // The same name, when the server says it is a program the shell runs, is one.
        state.current_mut().workspaces[0].panes[0]
            .terminal
            .foreground_shell = false;
        assert_eq!(
            profile_from_state(&state).workspaces[0].panes[0]
                .command
                .as_deref(),
            Some("xonsh")
        );
    }

    #[test]
    fn save_ignores_stale_executable_reported_by_an_idle_prompt() {
        use crate::session::protocol::PaneCommandPhase;

        // `foreground_program` still holds the last command's executable (here a shell hook that
        // ran during `cd`) while shell integration reports the pane idle at a prompt; capturing
        // it would replay prompt machinery as a pane command on restore.
        let mut state = State::new(Config::default(), Theme::default());
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.foreground_program = Some("__zoxide_hook".to_string());
        for phase in [
            PaneCommandPhase::Prompt,
            PaneCommandPhase::Input,
            PaneCommandPhase::Completed { exit_status: None },
        ] {
            state.current_mut().workspaces[0].panes[0]
                .terminal
                .command_phase = phase;
            let saved = &profile_from_state(&state).workspaces[0].panes[0];
            assert_eq!(
                saved.command, None,
                "stale executable captured at {phase:?}"
            );
        }

        // A command genuinely mid-flight is worth replaying.
        state.current_mut().workspaces[0].panes[0]
            .terminal
            .command_phase = PaneCommandPhase::Executing;
        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(saved.command.as_deref(), Some("__zoxide_hook"));
    }

    #[test]
    fn save_replays_an_off_path_program_by_the_path_the_server_reported() {
        // A pane started through a shell alias runs a binary whose *name* nothing resolves, so
        // capturing the name replays as `command not found`. The server sends the path exactly
        // when the name is unusable; that is what the profile has to store.
        let mut state = State::new(Config::default(), Theme::default());
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.foreground_program = Some("opencode-tui".to_string());
        pane.terminal.foreground_executable =
            Some("/home/dev/opencode/target/release/opencode-tui".to_string());

        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(
            saved.command.as_deref(),
            Some("/home/dev/opencode/target/release/opencode-tui")
        );

        // A path with a space is still one command word at the prompt.
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.foreground_executable = Some("/opt/My Apps/opencode-tui".to_string());
        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(
            saved.command.as_deref(),
            Some("'/opt/My Apps/opencode-tui'")
        );

        // Under `--remote` the path names a file on the server's filesystem, which the local
        // restore cannot run: fall back to the name.
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.cwd = Some("/remote/project".to_string());
        pane.terminal.cwd_host = Some("server.example".to_string());
        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(saved.command.as_deref(), Some("opencode-tui"));
    }

    #[test]
    fn save_captures_the_arguments_the_program_is_running_with() {
        // The flags are the pane: an agent restored without `--dangerously-skip-permissions` is
        // not the agent that was captured.
        let mut state = State::new(Config::default(), Theme::default());
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.foreground_program = Some("claude".to_string());
        pane.terminal.foreground_arguments = vec![
            "--dangerously-skip-permissions".to_string(),
            "--model".to_string(),
            "opus".to_string(),
        ];

        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(
            saved.command.as_deref(),
            Some("claude --dangerously-skip-permissions --model opus")
        );

        // Arguments are quoted per word, so a path with a space stays one argument.
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.foreground_arguments = vec!["/tmp/my notes.md".to_string()];
        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(saved.command.as_deref(), Some("claude '/tmp/my notes.md'"));

        // The path replaces only the program word; the arguments follow it.
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.foreground_executable = Some("/opt/agents/claude".to_string());
        pane.terminal.foreground_arguments = vec!["--resume".to_string()];
        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(
            saved.command.as_deref(),
            Some("/opt/agents/claude --resume")
        );

        // A remote pane describes a process on another host: neither its path nor its arguments
        // are ours to replay locally.
        let pane = &mut state.current_mut().workspaces[0].panes[0];
        pane.terminal.cwd = Some("/remote/project".to_string());
        pane.terminal.cwd_host = Some("server.example".to_string());
        let saved = &profile_from_state(&state).workspaces[0].panes[0];
        assert_eq!(saved.command.as_deref(), Some("claude"));
    }

    #[test]
    fn restored_profile_commands_are_marked_for_interactive_replay() {
        let profile = Profile {
            version: 1,
            active_workspace: 0,
            workspaces: vec![WorkspaceProfile {
                index: 0,
                panes: vec![
                    PaneProfile {
                        id: 0,
                        command: Some("n".to_string()),
                        ..PaneProfile::default()
                    },
                    PaneProfile {
                        id: 1,
                        ..PaneProfile::default()
                    },
                    PaneProfile {
                        id: 2,
                        command: Some("   ".to_string()),
                        ..PaneProfile::default()
                    },
                ],
                ..WorkspaceProfile::default()
            }],
        };

        let state = State::from_profile(Config::default(), Theme::default(), profile);
        let panes = &state.current().workspaces[0].panes;
        assert_eq!(
            panes[0]
                .identity
                .launch
                .as_ref()
                .and_then(crate::pane::launch::PaneLaunch::shell_command),
            Some("n")
        );
        assert!(panes[0].identity.replay);
        assert_eq!(panes[1].identity.launch, None);
        assert!(!panes[1].identity.replay);
        // A blank command must not become a stray injected carriage return.
        assert_eq!(panes[2].identity.launch, None);
        assert!(!panes[2].identity.replay);
    }

    #[test]
    fn direct_argv_profiles_round_trip_without_shell_replay() {
        let argv = vec![
            "ssh".to_string(),
            "--".to_string(),
            "host with spaces; $literal".to_string(),
        ];
        let profile = Profile {
            workspaces: vec![WorkspaceProfile {
                index: 0,
                panes: vec![PaneProfile {
                    id: 0,
                    argv: Some(argv.clone()),
                    ..PaneProfile::default()
                }],
                ..WorkspaceProfile::default()
            }],
            ..Profile::default()
        };

        let state = State::from_profile(Config::default(), Theme::default(), profile);
        let pane = &state.current().workspaces[0].panes[0];
        assert_eq!(
            pane.identity.launch,
            Some(crate::pane::launch::PaneLaunch::Direct { argv: argv.clone() })
        );
        assert!(!pane.identity.replay);
        assert_eq!(
            profile_from_state(&state).workspaces[0].panes[0].argv,
            Some(argv)
        );
        assert!(
            Profile::from_toml_str(
                r#"
                [[workspaces]]
                index = 0

                [[workspaces.panes]]
                id = 0
                command = "ssh host"
                argv = ["ssh", "host"]
                "#
            )
            .unwrap_err()
            .contains("both `command` and `argv`")
        );
    }

    #[test]
    fn in_place_profile_replacement_remaps_ids_and_preserves_session_runtime() {
        let mut state = State::new(Config::default(), Theme::default());
        state.current_mut().session_name = Some("work".to_string());
        state.current_mut().session_attached = true;
        state.runtime_epoch = 9;
        state.current_mut().next_pty_generation = 42;
        state.current_mut().next_pane_id = 20;
        let profile = Profile {
            version: 1,
            active_workspace: 0,
            workspaces: vec![WorkspaceProfile {
                index: 0,
                panes: vec![
                    PaneProfile {
                        id: 0,
                        pane_id: Some(2),
                        ..PaneProfile::default()
                    },
                    PaneProfile {
                        id: 1,
                        pane_id: Some(3),
                        ..PaneProfile::default()
                    },
                ],
                ..WorkspaceProfile::default()
            }],
        };

        replace_layout_from_profile(&mut state, profile, 20);

        assert_eq!(
            state.current().workspaces[0]
                .panes
                .iter()
                .map(|pane| pane.id)
                .collect::<Vec<_>>(),
            vec![20, 21]
        );
        assert_eq!(state.current().next_pane_id, 22);
        assert_eq!(state.current().next_pty_generation, 42);
        assert_eq!(state.runtime_epoch, 9);
        assert_eq!(state.current().session_name.as_deref(), Some("work"));
        assert!(state.current().session_attached);
    }

    #[test]
    fn named_workspace_round_trips_from_state() {
        let mut state = State::new(Config::default(), Theme::default());
        state.current_mut().workspaces[0].name = Some("code".to_string());

        let profile = profile_from_state(&state);
        assert_eq!(profile.workspaces[0].name.as_deref(), Some("code"));

        let restored = State::from_profile(Config::default(), Theme::default(), profile);
        assert_eq!(
            restored.current().workspaces[0].name.as_deref(),
            Some("code")
        );

        let mut state = State::new(Config::default(), Theme::default());
        state.current_mut().workspaces[0].name = Some("code".to_string());
        let mut profile = profile_from_state(&state);
        profile.workspaces[0].name = Some("   ".to_string());

        let restored = State::from_profile(Config::default(), Theme::default(), profile);

        assert_eq!(restored.current().workspaces[0].name, None);
    }

    /// The autosave records the layout, every pane's working directory, and the commands they were
    /// launched with. It was written `0644` by a plain `fs::write`; it is private now, and replacing
    /// an old permissive snapshot carries the new mode rather than inheriting the old one.
    #[cfg(unix)]
    #[test]
    fn the_session_snapshot_is_written_private_and_replaces_a_world_readable_one() {
        use std::os::unix::fs::PermissionsExt;

        let directory = crate::test_support::private_temp_dir("session-snapshot-mode");
        let path = directory.join("session.toml");
        std::fs::write(&path, "# left by an older rozi\n").expect("an existing snapshot");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("world-readable, the way it used to be written");

        write_session_snapshot(&directory, &path, &Profile::default()).expect("write the snapshot");

        let metadata = std::fs::metadata(&path).expect("the snapshot");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert!(
            !std::fs::read_to_string(&path)
                .expect("readable")
                .contains("older rozi"),
            "and it is the new snapshot, not the old one"
        );
        assert!(
            std::fs::read_dir(&directory)
                .expect("directory")
                .filter_map(|entry| entry.ok())
                .all(|entry| entry.file_name() == "session.toml"),
            "the temporary is renamed into place, never left behind"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn save_profile_creates_parent_directory_and_file() {
        let root =
            std::env::temp_dir().join(format!("rozi-save-profile-test-{}", std::process::id()));
        let path = root.join("nested").join("project.toml");

        let result = save_profile(&path, &Profile::default());

        assert!(result.is_ok(), "save failed: {result:?}");
        let contents = std::fs::read_to_string(&path).expect("profile file was written");
        assert!(contents.contains("version = 1"), "contents: {contents}");

        std::fs::remove_dir_all(root).expect("temporary profile directory removed");
    }

    #[test]
    fn save_profile_writes_bare_relative_path_in_current_directory() {
        let _guard = cwd_lock().lock().expect("cwd lock");
        let original_cwd = std::env::current_dir().expect("current dir");
        let root = std::env::temp_dir().join(format!(
            "rozi-save-profile-bare-relative-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("temporary profile directory created");

        std::env::set_current_dir(&root).expect("changed to temporary profile directory");
        let result = save_profile(Path::new("bare-relative-profile.toml"), &Profile::default());
        std::env::set_current_dir(original_cwd).expect("restored current dir");

        assert!(result.is_ok(), "save failed: {result:?}");
        let path = root.join("bare-relative-profile.toml");
        let contents = std::fs::read_to_string(&path).expect("profile file was written");
        assert!(contents.contains("version = 1"), "contents: {contents}");

        std::fs::remove_dir_all(root).expect("temporary profile directory removed");
    }

    #[test]
    fn profile_remembers_spatial_places_across_layout_switches() {
        let input = r#"
[[workspaces]]
layout = "spatial"
[[workspaces.panes]]
id = 0
place = { x = -80, y = 10, cols = 60, rows = 25 }
[[workspaces.panes]]
id = 1
"#;
        let mut live = State::from_profile(
            Config::default(),
            Theme::default(),
            Profile::from_toml_str(input).unwrap(),
        );
        let workspace = &mut live.current_mut().workspaces[0];
        assert_eq!(workspace.layout_kind, LayoutKind::Spatial);
        let a = workspace.panes[0].place.unwrap();
        assert_eq!(a.x, -80);
        assert!(!a.overlaps(workspace.panes[1].place.unwrap()));
        workspace.layout_kind = LayoutKind::Grid;
        let encoded = profile_from_state(&live).to_toml_string().unwrap();
        let saved = Profile::from_toml_str(&encoded).unwrap();
        assert_eq!(saved.workspaces[0].panes[0].place, Some(a));
        assert!(Profile::from_toml_str(&input.replace("rows = 25", "rows = 0")).is_err());
    }

    #[test]
    fn profile_scrollable_width_defaults_and_round_trips() {
        let absent = r#"
version = 1
active_workspace = 0
[[workspaces]]
index = 0
layout = "scrollable"
[[workspaces.panes]]
id = 0
"#;
        let profile = Profile::from_toml_str(absent).expect("parse");
        assert_eq!(profile.workspaces[0].panes[0].scrollable_width, None);
        let state = State::from_profile(Config::default(), Theme::default(), profile);
        assert_eq!(
            state.current().workspaces[0].panes[0].scrollable_width,
            crate::layout::model::DEFAULT_SCROLLABLE_WIDTH
        );

        let mut live = State::new(Config::default(), Theme::default());
        live.current_mut().workspaces[0].layout_kind = LayoutKind::Scrollable;
        live.current_mut().workspaces[0].panes[0].scrollable_width =
            crate::layout::model::DEFAULT_SCROLLABLE_WIDTH;
        let quiet = profile_from_state(&live);
        assert_eq!(
            quiet.workspaces[0].panes[0].scrollable_width, None,
            "default width must omit from saved profiles"
        );
        let toml = quiet.to_toml_string().expect("encode");
        assert!(
            !toml.contains("scrollable_width"),
            "default width must stay out of TOML: {toml}"
        );

        live.current_mut().workspaces[0].panes[0].scrollable_width = 0.62;
        let captured = profile_from_state(&live);
        assert_eq!(captured.workspaces[0].panes[0].scrollable_width, Some(0.62));
        let restored = State::from_profile(Config::default(), Theme::default(), captured);
        assert!((restored.current().workspaces[0].panes[0].scrollable_width - 0.62).abs() < 1e-6);

        let invalid = r#"
version = 1
active_workspace = 0
[[workspaces]]
index = 0
layout = "scrollable"
[[workspaces.panes]]
id = 0
scrollable_width = 9.0
"#;
        let profile = Profile::from_toml_str(invalid).expect("parse");
        let state = State::from_profile(Config::default(), Theme::default(), profile);
        assert_eq!(
            state.current().workspaces[0].panes[0].scrollable_width,
            crate::layout::model::MAX_SPLIT_RATIO
        );
    }

    #[test]
    fn restore_recreates_focus_identity_and_tree() {
        let profile = Profile {
            version: 1,
            active_workspace: 1,
            workspaces: vec![
                WorkspaceProfile {
                    index: 0,
                    layout: ProfileLayoutKind::Dwindle,
                    panes: vec![PaneProfile {
                        id: 0,
                        name: Some("docs".to_string()),
                        title: Some("docs".to_string()),
                        cwd: Some(PathBuf::from("/tmp/rozi-docs")),
                        command: Some("bash".to_string()),
                        floating: false,
                        fullscreen: false,
                        pinned: false,
                        minimized: false,
                        rect: None,
                        ..PaneProfile::default()
                    }],
                    ..WorkspaceProfile::default()
                },
                WorkspaceProfile {
                    index: 1,
                    layout: ProfileLayoutKind::Master,
                    split_ratios: vec![0.67, 0.33],
                    focused_pane: Some(1),
                    tree: Some(ProfileTree::Leaf { pane: 0 }),
                    panes: vec![
                        PaneProfile {
                            id: 0,
                            name: Some("editor".to_string()),
                            cwd: Some(PathBuf::from("/tmp/rozi-editor")),
                            command: Some("nvim src/main.rs".to_string()),
                            floating: false,
                            fullscreen: true,
                            pinned: false,
                            minimized: false,
                            rect: None,
                            ..PaneProfile::default()
                        },
                        PaneProfile {
                            id: 1,
                            name: Some("scratch".to_string()),
                            floating: true,
                            fullscreen: false,
                            pinned: false,
                            minimized: false,
                            rect: Some(ProfileRect {
                                x: 12.0,
                                y: 6.0,
                                w: 90.0,
                                h: 28.0,
                            }),
                            ..PaneProfile::default()
                        },
                    ],
                    ..WorkspaceProfile::default()
                },
            ],
        };

        let state = State::from_profile(Config::default(), Theme::default(), profile);

        assert_eq!(state.current().active_workspace, 1);
        assert_eq!(
            state.current().workspaces[1].layout_kind,
            LayoutKind::Master
        );
        assert_eq!(state.current().focused_pane, Some(3));
        assert_eq!(state.current().workspaces[1].focused_pane, Some(3));
        assert_eq!(state.current().workspaces[1].split_ratios[0], 0.67);
        assert_eq!(
            state.current().workspaces[1].panes[0]
                .identity
                .custom_title
                .as_deref(),
            Some("editor")
        );
        assert_eq!(
            state.current().workspaces[1].panes[0]
                .identity
                .profile_name
                .as_deref(),
            Some("editor")
        );
        assert!(state.current().workspaces[1].panes[0].fullscreen);
        assert_eq!(
            state.current().workspaces[1].panes[0]
                .identity
                .cwd
                .as_deref(),
            Some("/tmp/rozi-editor")
        );
        assert_eq!(
            state.current().workspaces[1].panes[0]
                .identity
                .launch
                .as_ref()
                .and_then(crate::pane::launch::PaneLaunch::shell_command),
            Some("nvim src/main.rs")
        );
        assert_eq!(
            state.current().workspaces[1].panes[1]
                .identity
                .custom_title
                .as_deref(),
            Some("scratch")
        );
        assert_eq!(
            state.current().workspaces[1].panes[1]
                .identity
                .profile_name
                .as_deref(),
            Some("scratch")
        );
        assert!(state.current().workspaces[1].panes[1].floating);
        assert!(!state.current().workspaces[1].panes[1].fullscreen);
        assert!(state.current().workspaces[1].tile_tree.is_some());
        assert_eq!(state.current().next_pane_id, 4);
    }

    #[test]
    fn restore_falls_back_when_no_valid_panes_restore() {
        let profile = Profile {
            version: 1,
            active_workspace: 0,
            workspaces: vec![WorkspaceProfile {
                index: WORKSPACE_COUNT + 1,
                panes: vec![PaneProfile {
                    id: 0,
                    name: Some("invalid".to_string()),
                    ..PaneProfile::default()
                }],
                ..WorkspaceProfile::default()
            }],
        };

        let state = State::from_profile(Config::default(), Theme::default(), profile);

        assert_eq!(state.current().workspaces[0].panes.len(), 1);
        assert_eq!(state.current().focused_pane, Some(1));
        assert_eq!(state.current().next_pane_id, 2);
    }
}
