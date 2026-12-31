use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr;
use tui_lipan::prelude::*;
use tui_lipan::{CapStyle, DEFAULT_FRAME_RATE, ModifierNames};

use crate::layout::anim::WindowAnimationConfig;
use crate::layout::model::DEFAULT_SPLIT_WIDTH_MULTIPLIER;
use crate::pane::chrome::{PaneBorderMode, PaneTitlebarMode};
use crate::state::{AlertMode, AlertPaint, PaneAlertPaint, PaneBorderStyle, ThemePreset};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WmModifier {
    Super,
    Alt,
}

impl WmModifier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Super => ModifierNames::current().super_key(),
            Self::Alt => ModifierNames::current().alt(),
        }
    }

    pub fn key_mods(self) -> KeyMods {
        match self {
            Self::Super => KeyMods {
                super_key: true,
                ..KeyMods::NONE
            },
            Self::Alt => KeyMods::ALT,
        }
    }

    /// Spelling of this modifier in tui-lipan `KeyBinding` strings (e.g. `alt-c`).
    pub fn token(self) -> &'static str {
        match self {
            Self::Super => "super",
            Self::Alt => "alt",
        }
    }

    pub fn matches(self, key: KeyEvent) -> bool {
        self.is_held(key.mods)
    }

    pub fn is_held(self, mods: KeyMods) -> bool {
        match self {
            Self::Super => mods.super_key,
            Self::Alt => mods.alt,
        }
    }
}

/// Which frontend provides the client's keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputFrontend {
    #[default]
    Terminal,
    Desktop,
    MacosDesktop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputConfig {
    pub frontend: InputFrontend,
    pub prefix: KeyBinding,
    pub modifier: WmModifier,
    /// When true (the default), every built-in default key is also registered as a held
    /// WM-modifier chord (`<modifier>-<key>`, e.g. `Alt+q`) alongside its `<prefix> <key>`
    /// leader chord. Set to false to drop the modifier layer entirely, leaving prefix-only
    /// bindings so held `Alt`/`Super` chords pass straight through to the focused pane.
    pub modifier_shortcuts: bool,
    /// How reluctant the which-key strip is: off, or how long the prefix is held before the strip
    /// listing what the next key can be appears. Held WM-modifier chords resolve in one key and
    /// never go pending, so this only ever affects the leader scheme.
    pub which_key: WhichKey,
    /// Lines or rows a scrollable surface moves per wheel event the host terminal sends. Stacks
    /// with the terminal's own wheel multiplier.
    pub scroll_multiplier: u16,
}

/// Whether the which-key strip appears at all, and how long the prefix is held before it does.
///
/// One ladder rather than a bool plus a delay: the only decision anyone actually makes here is how
/// reluctant the strip should be, from beating their muscle memory to never showing up. Named steps
/// rather than a millisecond field, because a free number invites tuning a value whose exact size
/// nobody can perceive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WhichKey {
    /// The strip never appears. The `PREFIX` badge and the withheld pane caret are unaffected.
    Off,
    /// No delay - the strip appears with the `PREFIX` badge. Best while learning the keys, at the
    /// cost of a flash on every chord finished from muscle memory.
    Instant,
    /// Long enough that a chord typed without thinking never shows the strip, short enough that it
    /// is already there when you pause to think.
    #[default]
    Short,
    /// Only appears once you have visibly stopped, so the strip stays out of the way until asked.
    Long,
}

impl WhichKey {
    /// Cycle order for the Settings row, ascending in how long the strip waits. `Off` leads so it
    /// sits one step from `Instant` in one direction and one from `Long` in the other.
    pub fn all() -> &'static [Self] {
        &[Self::Off, Self::Instant, Self::Short, Self::Long]
    }

    /// One spelling per step; an unrecognized value warns and leaves the default in place.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "instant" => Some(Self::Instant),
            "short" => Some(Self::Short),
            "long" => Some(Self::Long),
            _ => None,
        }
    }

    /// The config spelling, so `parse(which_key.id())` round-trips.
    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Instant => "instant",
            Self::Short => "short",
            Self::Long => "long",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Instant => "Instant",
            Self::Short => "Short",
            Self::Long => "Long",
        }
    }

    /// Whether the strip is drawn at all. The view checks this before ever reading the runtime's
    /// revealed flag, which is what lets [`Self::reveal_delay`] stay a plain `Duration`.
    pub fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// `Short` sits past a fluent prefix chord, so it reads as "you hesitated" rather than
    /// "you were slow". `Long` is roughly double that: past any hesitation, into a deliberate stop.
    ///
    /// `Off` has no meaningful delay - nothing waits on the revealed flag - so it reports zero
    /// rather than parking a timer whose result is discarded.
    pub fn reveal_delay(self) -> std::time::Duration {
        std::time::Duration::from_millis(match self {
            Self::Off | Self::Instant => 0,
            Self::Short => 500,
            Self::Long => 1000,
        })
    }

    pub fn step(self, reverse: bool) -> Self {
        let choices = Self::all();
        let index = choices
            .iter()
            .position(|choice| *choice == self)
            .unwrap_or_default();
        let offset = if reverse { choices.len() - 1 } else { 1 };
        choices[(index + offset) % choices.len()]
    }
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            frontend: InputFrontend::Terminal,
            prefix: KeyBinding::from_str("ctrl-b").expect("default prefix key parses"),
            modifier: WmModifier::Alt,
            modifier_shortcuts: true,
            which_key: WhichKey::default(),
            scroll_multiplier: INPUT_DEFAULT_SCROLL_MULTIPLIER,
        }
    }
}

/// Expand one key step into its scheme-generated shortcuts: the leader chord
/// (`<prefix> <key>`) plus, when `modifier_shortcuts` is enabled, the held WM-modifier chord
/// (`<modifier>-<key>`). A malformed step yields an empty result rather than a panic.
pub fn scheme_shortcuts(input: &InputConfig, key: &str) -> Vec<KeyBinding> {
    KeyBinding::from_str(key)
        .ok()
        .filter(|step| step.step_count() == 1)
        .map(|step| super::BindingExpr::Scheme(step).resolve(input))
        .unwrap_or_default()
}

#[derive(Clone, Debug)]
pub struct ThemeConfig {
    /// Name of the active theme: a built-in preset id, the reserved name `system` (adapt to the
    /// environment), or the file stem of a custom theme in [`crate::config::themes_dir`].
    /// A custom file shadows a built-in of the same name.
    pub name: String,
    /// Theme used when `name` is `system` and rozi-desktop reports a dark appearance.
    pub dark: String,
    /// Theme used when `name` is `system` and rozi-desktop reports a light appearance.
    pub light: String,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            name: ThemePreset::ROZI.id().to_string(),
            dark: ThemePreset::ROZI.id().to_string(),
            light: ThemePreset::ROZI_LIGHT.id().to_string(),
        }
    }
}

/// A resolved theme source: a built-in preset, the host-derived system theme, or a named custom
/// theme file in the themes directory. Some sources, such as the ANSI fallback, are resolvable
/// without appearing in the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    System,
    Builtin(ThemePreset),
    Custom { name: String, path: PathBuf },
}

impl ThemeChoice {
    /// Human-facing name shown in the theme picker.
    pub fn label(&self) -> String {
        match self {
            Self::System => "System".to_string(),
            Self::Builtin(preset) => preset.label(),
            Self::Custom { name, .. } => name.clone(),
        }
    }

    /// Config-facing id persisted as `[theme].name`.
    pub fn id(&self) -> String {
        match self {
            Self::System => "system".to_string(),
            Self::Builtin(preset) => preset.id().to_string(),
            Self::Custom { name, .. } => name.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProfileConfig {
    /// Name of a profile in [`crate::config::profiles_dir`] to load on startup when no CLI profile
    /// is given.
    pub default: Option<String>,
}

/// What activating a checkout in the Worktrees sidebar tab opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorktreeOpen {
    /// The checkout's session, or a new one rooted in it.
    #[default]
    Session,
    /// A shell in the checkout, as a new pane of the current session.
    Pane,
}

impl WorktreeOpen {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "session" => Some(Self::Session),
            "pane" => Some(Self::Pane),
            _ => None,
        }
    }

    /// What Ctrl+click and Ctrl+Enter open instead.
    pub fn other(self) -> Self {
        match self {
            Self::Session => Self::Pane,
            Self::Pane => Self::Session,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct WorktreesConfig {
    /// Profile seeding a new worktree session. Its pane directories inside the repository are
    /// rebased onto the new checkout; see [`crate::profiles::rebase_onto_worktree`].
    pub profile: Option<String>,
    /// Where new checkouts go by default, as `<directory>/<repo>/<branch>`, on the session host.
    /// `None` puts them beside the repository in `<repo>-worktrees/<branch>`.
    pub directory: Option<String>,
    /// Which copies of a removed checkout's branch to delete too, when merged.
    pub delete_branch: crate::git::worktrees::BranchDeletion,
    /// Skip the extra ignored-file warning in the sidebar and picker.
    pub skip_ignored_confirmation: bool,
    /// What a plain click or Enter on a checkout in the sidebar opens.
    pub sidebar_open: WorktreeOpen,
}

#[derive(Clone, Copy, Debug)]
pub struct LayoutConfig {
    /// Terminal cell height divided by cell width, used to compare tile dimensions visually.
    pub split_width_multiplier: f32,
    /// Layout mode every fresh workspace starts in. Profiles override this per workspace.
    pub default: crate::layout::model::LayoutKind,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            split_width_multiplier: DEFAULT_SPLIT_WIDTH_MULTIPLIER,
            default: crate::layout::model::LayoutKind::Dwindle,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileEntry {
    pub name: String,
    pub path: PathBuf,
}

/// The initial Sessions tab when opened without an explicit host destination.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionPickerOpenOn {
    #[default]
    CurrentHost,
    All,
}

impl SessionPickerOpenOn {
    pub fn all() -> &'static [Self] {
        &[Self::CurrentHost, Self::All]
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "current-host" => Some(Self::CurrentHost),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::CurrentHost => "current-host",
            Self::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CurrentHost => "Current host",
            Self::All => "All sessions",
        }
    }
}

/// What a bare launch (no target/`--session`) does before opening the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionStartup {
    /// Silently attach to this process's ephemeral session.
    Ephemeral,
    /// Show the session picker first (when any candidate exists), so the user can reattach to a
    /// named session or start a fresh ephemeral one, without creating a session until they choose.
    /// Equivalent to passing `--pick`. With no candidate to pick, an ephemeral starts directly.
    #[default]
    Picker,
    /// Reopen the exact most recently used named session. When it is not available, open the
    /// picker with it highlighted rather than silently attaching an unrelated session.
    Last,
    /// Open the session named after `[profile] default`, exactly as `rozi <that name>` would:
    /// attach when it is running, otherwise create it from its canonical same-name profile. With no
    /// default configured, or nothing to open under that name, fall through to the picker.
    Profile,
}

impl SessionStartup {
    /// Cycle order for the Settings row, ascending in how much it decides for you: ask, scratch,
    /// wherever you were, one fixed workplace.
    pub fn all() -> &'static [Self] {
        &[Self::Picker, Self::Ephemeral, Self::Last, Self::Profile]
    }

    /// The modes the Settings row offers. `Profile` is withheld while no default profile is set,
    /// since it has nothing to open then; starring one in Profiles brings it back. A row is a single
    /// visible value rather than a list, so there is nothing to grey out the way a dependent row is.
    pub fn choices(default_profile_set: bool) -> Vec<Self> {
        Self::all()
            .iter()
            .copied()
            .filter(|mode| default_profile_set || *mode != Self::Profile)
            .collect()
    }

    /// One spelling per mode: an unrecognized value warns and leaves the default in place rather
    /// than resolving through aliases that describe a different mode than they name.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ephemeral" => Some(Self::Ephemeral),
            "picker" => Some(Self::Picker),
            "last" => Some(Self::Last),
            "profile" => Some(Self::Profile),
            _ => None,
        }
    }

    /// The config spelling, so `parse(startup.id())` round-trips.
    pub fn id(self) -> &'static str {
        match self {
            Self::Ephemeral => "ephemeral",
            Self::Picker => "picker",
            Self::Last => "last",
            Self::Profile => "profile",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ephemeral => "Ephemeral",
            Self::Picker => "Picker",
            Self::Last => "Last",
            Self::Profile => "Profile",
        }
    }

    pub fn next(self) -> Self {
        self.step_in(Self::all(), false)
    }

    pub fn prev(self) -> Self {
        self.step_in(Self::all(), true)
    }

    /// Step within an offered subset. A value the subset no longer contains (a config that says
    /// `profile` after its default profile went away) is not a position to move from, so either
    /// direction lands on the nearest end instead of silently staying put.
    pub fn step_in(self, choices: &[Self], reverse: bool) -> Self {
        let Some(first) = choices.first().copied() else {
            return self;
        };
        let Some(index) = choices.iter().position(|mode| *mode == self) else {
            return if reverse {
                choices[choices.len() - 1]
            } else {
                first
            };
        };
        let offset = if reverse { choices.len() - 1 } else { 1 };
        choices[(index + offset) % choices.len()]
    }
}

/// What resurrection does with something a pane was doing that its launch intent does not cover:
/// a command observed running at its prompt, or an agent conversation it reported.
///
/// An explicit launch intent (`rozi split -- btop`, a profile command) is replayable by
/// construction: the user told Rozi to run it. A command typed at a prompt is only *observed*, and
/// Rozi cannot tell `btop` from `terraform apply` by looking at argv. This is the knob that decides
/// how much benefit of the doubt an observation gets, since no heuristic can earn it. Reopening an
/// agent conversation is a different risk - the agent acts on nothing until prompted - so it has
/// its own setting with its own default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RestoreMode {
    /// Run it again: type a command back and submit it, or exec an agent's resume command.
    Auto,
    /// Type the line at the restored pane's prompt and leave it there unsubmitted.
    /// `Enter` runs it, anything else edits or discards it.
    #[default]
    Hold,
    /// Restore the shell and its scrollback; forget what was running in it. Under this setting
    /// nothing about it is written to the snapshot in the first place.
    Never,
}

impl RestoreMode {
    /// Cycle order for the Settings row, ascending in how much it does without being asked.
    pub fn all() -> &'static [Self] {
        &[Self::Never, Self::Hold, Self::Auto]
    }

    /// One spelling per mode: an unrecognized value warns and leaves the default in place rather
    /// than resolving through aliases that describe a different mode than they name.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "hold" => Some(Self::Hold),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hold => "hold",
            Self::Never => "never",
        }
    }

    /// Named for what the restored pane does, not for the policy: the Settings row is read by
    /// someone deciding whether they want a command to come back running.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Run again",
            Self::Hold => "Wait at prompt",
            Self::Never => "Forget",
        }
    }

    /// [`Self::label`] for the agents row, where `Auto` reopens a conversation rather than
    /// re-running a command.
    pub fn agent_label(self) -> &'static str {
        match self {
            Self::Auto => "Reopen",
            Self::Hold => "Wait at prompt",
            Self::Never => "Forget",
        }
    }

    pub fn step_in(self, reverse: bool) -> Self {
        let choices = Self::all();
        let index = choices.iter().position(|mode| *mode == self).unwrap_or(0);
        let offset = if reverse { choices.len() - 1 } else { 1 };
        choices[(index + offset) % choices.len()]
    }
}

/// What a writable client does when another client controls the session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionOnAttach {
    #[default]
    Ask,
    Follow,
    Take,
}

impl SessionOnAttach {
    pub fn all() -> &'static [Self] {
        &[Self::Ask, Self::Follow, Self::Take]
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ask" => Some(Self::Ask),
            "follow" => Some(Self::Follow),
            "take" => Some(Self::Take),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Follow => "follow",
            Self::Take => "take",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::Follow => "Follow",
            Self::Take => "Take control",
        }
    }
}

#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// Persist the live layout on quit and restore it on next launch.
    pub autosave: bool,
    /// Keep the host awake while any server-owned agent is Working.
    pub keep_awake_while_agents_work: bool,
    /// Override the session file location; defaults to `$XDG_STATE_HOME/rozi/session.toml`.
    pub path: Option<PathBuf>,
    /// Whether a bare launch opens the session picker (the default), attaches to an ephemeral
    /// session, or reopens the last named session.
    pub startup: SessionStartup,
    /// Open Sessions on the contextual host or on All.
    pub picker_open_on: SessionPickerOpenOn,
    /// Persist and restart named sessions after their server disappears.
    pub resurrect: bool,
    /// What resurrection does with a command a pane was observed running at its prompt, rather
    /// than launched with. See [`RestoreMode`].
    pub resurrect_foreground: RestoreMode,
    /// What resurrection does with an agent conversation a pane reported. `Never` also keeps the
    /// native session reference out of the snapshot.
    pub resurrect_agents: RestoreMode,
    /// What resurrection does with a command a program reported through the Program Resume
    /// Protocol (OSC 7577). `Never` also keeps panes from announcing support for it, so programs
    /// report nothing. A program Rozi recognizes as an agent follows `resurrect_agents` instead.
    pub resurrect_programs: RestoreMode,
    /// Let a writable follower take layout control immediately instead of waiting for the current
    /// controller to grant its request.
    ///
    /// Defaults to `true`. Every client that can attach at all is already the same OS account (the
    /// endpoint is per-user), so this is a politeness policy between equally trusted clients rather
    /// than a permission boundary — and the common multi-client case is one person on two machines,
    /// where waiting to be granted means walking to the other keyboard. Taking control is
    /// symmetric and instantly reversible; set `false` for a session shared with another person,
    /// or attach that person with `--read-only`.
    pub allow_takeover: bool,
    /// Policy for a writable attach to an occupied session.
    pub on_attach: SessionOnAttach,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            autosave: false,
            keep_awake_while_agents_work: false,
            path: None,
            startup: SessionStartup::default(),
            picker_open_on: SessionPickerOpenOn::default(),
            resurrect: true,
            resurrect_foreground: RestoreMode::Hold,
            resurrect_agents: RestoreMode::Auto,
            resurrect_programs: RestoreMode::Hold,
            allow_takeover: true,
            on_attach: SessionOnAttach::default(),
        }
    }
}

/// When `--remote` finds no compatible binary on the far side (Phase 4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RemoteInstallPolicy {
    /// Prompt interactively; never mutate in non-interactive mode.
    #[default]
    Prompt,
    Never,
    Always,
}

impl RemoteInstallPolicy {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "prompt" => Some(Self::Prompt),
            "never" => Some(Self::Never),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// When to show predicted keystrokes in a remote session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PredictiveEcho {
    /// Never predict local echo.
    #[default]
    Never,
    /// Predict local echo when remote echoes are slow.
    Auto,
    /// Predict even on fast links once the program has echoed input.
    Always,
}

impl PredictiveEcho {
    pub fn all() -> &'static [Self] {
        &[Self::Never, Self::Auto, Self::Always]
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|mode| raw.trim().eq_ignore_ascii_case(mode.as_str()))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Auto => "auto",
            Self::Always => "always",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Never => "Never",
            Self::Auto => "Auto",
            Self::Always => "Always",
        }
    }
}

/// Per-alias `[remote.hosts.<name>]` settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteHostConfig {
    pub host: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub ssh_args: Vec<String>,
    pub binary_path: Option<String>,
}

/// Per-peer `[remote.peers.<id>]` settings for trusted cross-machine agent messaging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotePeerConfig {
    /// Local `--remote` alias or endpoint (matching `~/.ssh/config` or `[remote.hosts.*]`).
    pub remote: String,
    /// Open a reverse peer bridge over this UI's SSH connection so agents on the peer can write
    /// back to local sessions even when this machine cannot accept inbound SSH. Defaults to `true`.
    pub bridge: bool,
}

/// `[remote.ports]` configuration for client-owned SSH port forwarding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotePortsConfig {
    /// Automatically forward `http`/`https` loopback URLs opened from remote panes onto the client.
    pub auto_forward_links: bool,
    /// When no local port is requested, try binding the remote port number on `127.0.0.1` first.
    pub prefer_same_port: bool,
}

impl Default for RemotePortsConfig {
    fn default() -> Self {
        Self {
            auto_forward_links: true,
            prefer_same_port: true,
        }
    }
}

/// `[remote]` configuration for SSH session attach.
#[derive(Clone, Debug)]
pub struct RemoteConfig {
    /// Reconnect deliberately connected hosts when the next client starts.
    pub reconnect_on_launch: bool,
    pub default_host: Option<String>,
    /// Local peer identity announced in cross-machine agent write-back addresses and reverse peer
    /// bridges. Opt-in: `None` disables advertising this machine as a peer.
    pub identity: Option<String>,
    pub hosts: HashMap<String, RemoteHostConfig>,
    /// Trusted peer identities mapped to their local `--remote` destination and reverse-bridge
    /// preference.
    pub peers: std::collections::BTreeMap<String, RemotePeerConfig>,
    pub connection_timeout_secs: u64,
    pub server_alive_interval_secs: u64,
    pub server_alive_count_max: u64,
    pub install: RemoteInstallPolicy,
    /// Pass `BatchMode=yes` to ssh, refusing every interactive prompt.
    ///
    /// Off by default: a running client answers through its SSH dialog, and interactive CLI
    /// commands use the terminal. Without either, SSH always runs in batch mode, and so does
    /// every connection nobody asked for (see [`RemoteConfig::unattended`]).
    pub batch_mode: bool,
    /// Only the attached client draws predictions.
    pub predictive_echo: PredictiveEcho,
    pub ports: RemotePortsConfig,
}

impl RemoteConfig {
    /// This config for an ssh nobody is waiting on: an automatic reconnect after the transport
    /// dropped, a background host sweep or monitor. Such a connection must never raise a password
    /// or host-key dialog, so it runs in batch mode whatever `batch_mode` says.
    pub fn unattended(&self) -> Self {
        Self {
            batch_mode: true,
            ..self.clone()
        }
    }
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            reconnect_on_launch: true,
            default_host: None,
            identity: None,
            hosts: HashMap::new(),
            peers: std::collections::BTreeMap::new(),
            connection_timeout_secs: 15,
            server_alive_interval_secs: 15,
            server_alive_count_max: 3,
            install: RemoteInstallPolicy::default(),
            batch_mode: false,
            predictive_echo: PredictiveEcho::default(),
            ports: RemotePortsConfig::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HoverFocusPauseModifier {
    None,
    #[default]
    Shift,
    Ctrl,
    Alt,
}

impl HoverFocusPauseModifier {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "shift" => Some(Self::Shift),
            "ctrl" => Some(Self::Ctrl),
            "alt" | "option" => Some(Self::Alt),
            _ => None,
        }
    }

    pub fn is_held(self, mods: KeyMods) -> bool {
        match self {
            Self::None => false,
            Self::Shift => mods.shift,
            Self::Ctrl => mods.ctrl,
            Self::Alt => mods.alt,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PaneConfig {
    /// Minimum interval between PTY resize batches. Zero forwards geometry reports immediately.
    pub resize_debounce_ms: u64,
    /// Keep naturally exited panes in the layout so they can be respawned in place.
    pub hold_on_exit: bool,
    /// Whether the focused pane uses the theme's panel background instead of the normal
    /// workspace backdrop. Disabled by default so hover focus does not repaint terminal bg.
    pub highlight_focused_background: bool,
    /// Whether the focused pane uses the theme's active border color instead of the normal border.
    pub highlight_focused_border: bool,
    /// Whether the focused pane uses the focused titlebar colors and emphasis.
    pub highlight_focused_titlebar: bool,
    /// Whether a pane's title names its agent (`Codex 2`) while the session runs more than one.
    /// Request marks show either way.
    pub show_agent_names: bool,
    /// Whether moving the mouse over a pane focuses it.
    pub focus_on_hover: bool,
    /// Whether dragging a tiled pane outlines the slot it would drop into.
    pub drop_preview: bool,
    /// Modifier that temporarily suspends hover focus while held.
    pub focus_on_hover_pause_modifier: HoverFocusPauseModifier,
    /// Whether the workbar (workspace tabs, mode chips, etc.) is shown.
    pub show_workbar: bool,
    /// Whether there is a 1-line gap between the workbar and the panes area.
    pub workbar_gap: bool,
    /// Paints the workbar as a distinct strip: `surface.panel` on a solid canvas, `surface.element`
    /// when the canvas follows the terminal. Off, the bar matches the canvas.
    pub workbar_background: bool,
    /// Whether the workbar is drawn on the last row (below the panes) instead of the first row.
    pub workbar_at_bottom: bool,
    /// Whether tiled/floating panes render their selected titlebar layout.
    pub show_titles: bool,
    /// Structural presentation for tiled/floating pane titles.
    pub titlebar: PaneTitlebarMode,
    /// Draw a gap above a separate frame on desktop without consuming a terminal row.
    pub detached_titlebar: bool,
    /// Whether panes use separate frames, merged frames, no borders, or internal dividers.
    pub border_mode: PaneBorderMode,
    /// Whether configured pane alert colors are drawn, and whether they hold still or breathe.
    /// Named for the border it first drove; it sets the beat for the content tint too.
    pub alert_border: AlertMode,
    /// What a pane alert colors: the frame, a faint wash over the terminal content, or both.
    pub alert_paint: PaneAlertPaint,
    /// Per-state theme roles for pane-alert borders and content tints. `None` disables that state.
    pub alert_colors: PaneAlertColors,
    /// Keep frames around floating panes, popups, and the scratchpad when the selected
    /// border mode otherwise disables per-pane frames. On by default: a floating pane, popup, or
    /// scratchpad is a layer above the tiles, and in `none`/`dividers` its frame is the only thing
    /// that says where it ends. Config-file only. Glyphs come from `float_border_style` or
    /// `scratch_border_style`.
    pub keep_special_borders: bool,
    /// Whether `surface.backdrop` (canvas gaps, unfocused pane frames) always tracks the host
    /// terminal's own background instead of the active theme's authored value. Overrides any
    /// theme, including a custom file that already sets a concrete `backdrop`.
    pub background_follows_terminal: bool,
    /// Border glyphs for tiled panes.
    pub border_style: PaneBorderStyle,
    /// Border glyphs for floating panes and popups. Defaults to double so a layer above the tiles
    /// stays visually distinct from tiled frames.
    pub float_border_style: PaneBorderStyle,
    /// Border glyphs for scratchpad panes. A config that omits this key inherits `float_border_style`.
    pub scratch_border_style: PaneBorderStyle,
    /// Border glyphs for fullscreen panes. A config that omits this key inherits `border_style`.
    pub fullscreen_border_style: PaneBorderStyle,
    /// Border glyphs for command palettes, Settings, Help, Search, and the other pickers.
    pub picker_border_style: PaneBorderStyle,
    /// Whether picker category tabs sit on a distinct strip. Uses the same lift as the sidebar tab
    /// strip over `surface.element`. Off, the tabs share the picker body fill.
    pub picker_tab_background: bool,
    /// End-cap style for picker category tabs. A config that omits this key inherits
    /// `workbar_tab_style`.
    pub picker_tab_style: CapStyle,
    /// End-cap style for the selected row in command palettes, Settings, Help, Search, and the
    /// other pickers.
    pub picker_selection_style: CapStyle,
    /// Blank cells inserted between a pane's border and its terminal grid, as
    /// `(top, right, bottom, left)`. Purely cosmetic: each cell of padding costs a column/row of
    /// usable terminal space, so this stays off by default. Painted with the pane's frame
    /// background. Configured with CSS-style shorthand in the `[pane]` file schema.
    pub padding: (u16, u16, u16, u16),
    /// App-wide end-cap style for pane titlebars.
    pub title_style: CapStyle,
    /// End-cap style for the workbar's colored badges (the title chip and mode chips).
    pub workbar_badge_style: CapStyle,
    /// Whether adjacent center and trailing workbar badges chain into a powerline (no gap between
    /// chips, each cap drawn over its left neighbor's color) instead of standing apart with a gap.
    /// Independent of `workbar_badge_style`, which only controls the pill shape.
    pub workbar_powerline: bool,
    /// End-cap style for workspace tabs.
    pub workbar_tab_style: CapStyle,
    /// End-cap style for the workbar itself: the whole panel bar reads as a pill/point over the
    /// backdrop rather than a flush edge-to-edge bar.
    pub workbar_style: CapStyle,
    /// How opaque a toast's background is over the pane content it covers, in `[0.0, 1.0]`.
    ///
    /// The default `0.8` reads as tinted glass: the theme's panel color blended per cell with
    /// whatever is behind, so content underneath stays visible rather than being replaced. `1.0`
    /// paints the panel color solid.
    ///
    /// Below `1.0` the text contrast depends on what the toast covers, and themes differ widely in
    /// how much headroom their panel/text pair has. Measured over white, yellow, red, and dark
    /// panes across the 30 bundled themes, the worst case sits under the 4.5:1 readability floor
    /// on 17 of them at `0.8`, 7 at `0.9`, and 2 at `1.0` — and those last 2 are at their own
    /// theme's ceiling either way. Raise it on a theme whose toasts read poorly.
    pub toast_opacity: f32,
    /// How far an unfocused pane's content fades toward the canvas backdrop, in `0.0..=1.0`. `0.0`
    /// leaves it alone. Off by default because `focus_on_hover` would repaint panes as the pointer
    /// crosses them, and a pane read while typing in another should stay legible.
    pub unfocused_dim: f32,
}

impl Default for PaneConfig {
    fn default() -> Self {
        Self {
            resize_debounce_ms: 16,
            hold_on_exit: false,
            highlight_focused_background: false,
            highlight_focused_border: true,
            highlight_focused_titlebar: true,
            show_agent_names: true,
            focus_on_hover: true,
            focus_on_hover_pause_modifier: HoverFocusPauseModifier::default(),
            show_workbar: true,
            workbar_gap: true,
            workbar_background: true,
            workbar_at_bottom: false,
            show_titles: true,
            titlebar: PaneTitlebarMode::Bar,
            detached_titlebar: true,
            border_mode: PaneBorderMode::Separate,
            alert_border: AlertMode::Pulse,
            alert_paint: PaneAlertPaint::Both,
            alert_colors: PaneAlertColors::default(),
            drop_preview: false,
            keep_special_borders: true,
            background_follows_terminal: false,
            border_style: PaneBorderStyle::Rounded,
            float_border_style: PaneBorderStyle::Double,
            scratch_border_style: PaneBorderStyle::Double,
            fullscreen_border_style: PaneBorderStyle::Rounded,
            picker_border_style: PaneBorderStyle::Rounded,
            picker_tab_background: true,
            picker_tab_style: CapStyle::Padded,
            picker_selection_style: CapStyle::Padded,
            padding: (0, 0, 0, 0),
            title_style: CapStyle::Padded,
            workbar_badge_style: CapStyle::Padded,
            workbar_powerline: true,
            workbar_tab_style: CapStyle::Padded,
            workbar_style: CapStyle::Padded,
            toast_opacity: 0.8,
            unfocused_dim: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyOnSelect {
    Disabled,
    PrimarySelection,
    Clipboard,
    Both,
}

impl CopyOnSelect {
    pub const fn all() -> &'static [Self] {
        &[
            Self::Disabled,
            Self::PrimarySelection,
            Self::Clipboard,
            Self::Both,
        ]
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Disabled),
            "primary" => Some(Self::PrimarySelection),
            "clipboard" => Some(Self::Clipboard),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Disabled => "off",
            Self::PrimarySelection => "primary",
            Self::Clipboard => "clipboard",
            Self::Both => "both",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Off",
            Self::PrimarySelection => "Primary",
            Self::Clipboard => "Clipboard",
            Self::Both => "Both",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiddleClickPaste {
    Disabled,
    PrimarySelection,
    Clipboard,
}

impl MiddleClickPaste {
    pub const fn all() -> &'static [Self] {
        &[Self::Disabled, Self::PrimarySelection, Self::Clipboard]
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Disabled),
            "primary" => Some(Self::PrimarySelection),
            "clipboard" => Some(Self::Clipboard),
            _ => None,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Disabled => "off",
            Self::PrimarySelection => "primary",
            Self::Clipboard => "clipboard",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Off",
            Self::PrimarySelection => "Primary",
            Self::Clipboard => "Clipboard",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RightClickClipboardAction {
    /// Open the pane's context menu, when `[mouse] context_menus` is on.
    ContextMenu,
    Disabled,
    PasteClipboard,
    CopyOrPaste,
}

impl RightClickClipboardAction {
    pub const fn all() -> &'static [Self] {
        &[
            Self::ContextMenu,
            Self::Disabled,
            Self::PasteClipboard,
            Self::CopyOrPaste,
        ]
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "context-menu" => Some(Self::ContextMenu),
            "off" => Some(Self::Disabled),
            "paste" => Some(Self::PasteClipboard),
            "copy-or-paste" => Some(Self::CopyOrPaste),
            _ => None,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::ContextMenu => "context-menu",
            Self::Disabled => "off",
            Self::PasteClipboard => "paste",
            Self::CopyOrPaste => "copy-or-paste",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ContextMenu => "Context menu",
            Self::Disabled => "Off",
            Self::PasteClipboard => "Paste",
            Self::CopyOrPaste => "Copy or paste",
        }
    }
}

/// `[mouse]`: right-click menus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseConfig {
    /// Right-click menus on panes, workspace tabs, and picker rows.
    pub context_menus: bool,
    /// Held with a right click, opens the pane menu even over a program that tracks the mouse.
    /// `None` leaves such clicks to the program.
    pub context_menu_modifier: Option<KeyMods>,
}

impl Default for MouseConfig {
    fn default() -> Self {
        Self {
            context_menus: true,
            context_menu_modifier: Some(KeyMods::CTRL),
        }
    }
}

/// Parse a `context_menu_modifier` value: `off`, or modifiers joined by `-` or `+`.
pub fn parse_context_menu_modifier(value: &str) -> Option<Option<KeyMods>> {
    let value = value.trim().to_ascii_lowercase();
    if value == "off" {
        return Some(None);
    }
    let mut mods = KeyMods::NONE;
    for part in value.split(['-', '+']) {
        match part {
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "option" => mods.alt = true,
            "shift" => mods.shift = true,
            "super" | "cmd" | "command" => mods.super_key = true,
            _ => return None,
        }
    }
    Some(Some(mods))
}

/// How a copied selection is highlighted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyFeedback {
    Off,
    Flash,
    Fade,
    Scan,
    Pulse,
}

impl CopyFeedback {
    pub const fn all() -> &'static [Self] {
        &[Self::Off, Self::Flash, Self::Fade, Self::Scan, Self::Pulse]
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|feedback| feedback.id() == value)
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Flash => "flash",
            Self::Fade => "fade",
            Self::Scan => "scan",
            Self::Pulse => "pulse",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Flash => "Flash",
            Self::Fade => "Fade",
            Self::Scan => "Scan",
            Self::Pulse => "Pulse",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipboardConfig {
    pub copy_on_select: CopyOnSelect,
    /// Confirm mouse copies after the desktop clipboard accepts the text.
    pub copy_toast: bool,
    pub middle_click_paste: MiddleClickPaste,
    pub right_click: RightClickClipboardAction,
    pub enable_osc52: bool,
    /// Take drops from, and start drags to, other applications through a host terminal that
    /// supports drag and drop.
    pub drag_and_drop: bool,
    /// How a successful copy highlights the copied text.
    pub copy_feedback: CopyFeedback,
    /// Whether copy-on-select highlights too.
    pub copy_feedback_on_select: bool,
    /// Whether a copied selection is cleared once its highlight ends.
    pub clear_selection_after_copy: bool,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        let primary_selection = crate::platform::clipboard::has_primary_selection_convention();
        Self {
            copy_toast: true,
            copy_on_select: if primary_selection {
                CopyOnSelect::Both
            } else {
                CopyOnSelect::Clipboard
            },
            middle_click_paste: if primary_selection {
                MiddleClickPaste::PrimarySelection
            } else {
                MiddleClickPaste::Disabled
            },
            right_click: RightClickClipboardAction::ContextMenu,
            enable_osc52: true,
            drag_and_drop: true,
            copy_feedback: CopyFeedback::Flash,
            copy_feedback_on_select: false,
            clear_selection_after_copy: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdatesConfig {
    /// Whether a client contacts the release host at all. With this off, rozi never checks and
    /// never toasts; `rozi update --check` still works on demand.
    pub check: bool,
    /// Hours between re-checks while a client stays open. A client that runs for days would
    /// otherwise report whatever was current the morning it started.
    pub interval_hours: u32,
    /// Whether the client includes this install in the anonymous weekly usage count. It rides on
    /// the release check, so `check = false` turns it off too.
    pub count_usage: bool,
    /// Whether the first idle moment after an update opens the new release's notes. Needs no
    /// network: a release build carries its own notes.
    pub release_notes: bool,
}

impl UpdatesConfig {
    /// Smallest accepted [`Self::interval_hours`]. The check costs two HTTPS requests and only
    /// ever fires once per release, so anything under an hour is noise against the release host.
    pub const MIN_INTERVAL_HOURS: u32 = 1;

    pub fn interval(self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(self.interval_hours) * 60 * 60)
    }
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self {
            check: true,
            interval_hours: 6,
            count_usage: true,
            release_notes: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationsConfig {
    pub enabled: bool,
    pub pane_exit: bool,
    pub pane_exit_error: bool,
    pub bell: bool,
    pub pane_blocked: bool,
    pub pane_done: bool,
    pub pane_error: bool,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            // A clean natural exit is the one pane-exit edge that is not attendance-gated: the
            // pane is gone, so there is no pane left to attend. Announcing it tells the user what
            // they just watched happen, which is the same thing the toast policy forbids.
            pane_exit: false,
            pane_exit_error: true,
            bell: true,
            pane_blocked: true,
            pane_done: false,
            pane_error: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundsConfig {
    pub enabled: bool,
    pub bell: bool,
    pub blocked: bool,
    pub done: bool,
    pub error: bool,
    pub throttle_ms: u64,
    pub bell_file: Option<PathBuf>,
    pub blocked_file: Option<PathBuf>,
    pub done_file: Option<PathBuf>,
    pub error_file: Option<PathBuf>,
    pub player: Option<String>,
}
impl Default for SoundsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bell: true,
            blocked: true,
            done: true,
            error: true,
            throttle_ms: 2000,
            bell_file: None,
            blocked_file: None,
            done_file: None,
            error_file: None,
            player: None,
        }
    }
}
impl SoundsConfig {
    pub fn enabled_for(&self, cue: crate::platform::sound::Cue) -> bool {
        match cue {
            crate::platform::sound::Cue::Bell => self.bell,
            crate::platform::sound::Cue::Blocked => self.blocked,
            crate::platform::sound::Cue::Done => self.done,
            crate::platform::sound::Cue::Error => self.error,
        }
    }
    pub fn file_for(&self, cue: crate::platform::sound::Cue) -> Option<&PathBuf> {
        match cue {
            crate::platform::sound::Cue::Bell => self.bell_file.as_ref(),
            crate::platform::sound::Cue::Blocked => self.blocked_file.as_ref(),
            crate::platform::sound::Cue::Done => self.done_file.as_ref(),
            crate::platform::sound::Cue::Error => self.error_file.as_ref(),
        }
    }
}

/// Resolved seamless-navigation policy for `smart-focus-*`: built-in and enabled extension
/// declarations unless an explicit `[navigation] editors` list replaces them. Matching is
/// case-insensitive against the foreground process name. Editor-specific edge behavior stays
/// outside core and returns through public focus actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavigationConfig {
    pub editors: Vec<String>,
    /// All declarations behind the resolved editor set. Runtime matching only needs `editors`,
    /// but retaining provenance makes extension policy explainable without putting extensions on
    /// the input path.
    pub(crate) registrations: Vec<NavigationProgramRegistration>,
}

impl Default for NavigationConfig {
    fn default() -> Self {
        let editors: Vec<_> = DEFAULT_SPLIT_EDITORS
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        Self {
            registrations: editors
                .iter()
                .map(|program| NavigationProgramRegistration {
                    program: program.clone(),
                    sources: vec![NavigationTargetSource::Builtin],
                })
                .collect(),
            editors,
        }
    }
}

impl NavigationConfig {
    /// Whether `command` (a pane's foreground process name) is a program that handles its own
    /// splits, so `smart-focus-*` should forward the navigation key to it rather than move focus.
    pub fn is_split_editor(&self, command: &str) -> bool {
        let command = crate::platform::command::normalized_program_name(command);
        self.editors
            .iter()
            .any(|name| crate::platform::command::normalized_program_name(name) == command)
    }

    pub(crate) fn replace_with_user_editors(&mut self, editors: Vec<String>) {
        self.registrations = editors
            .iter()
            .map(|program| NavigationProgramRegistration {
                program: program.clone(),
                sources: vec![NavigationTargetSource::User],
            })
            .collect();
        self.editors = editors;
    }

    pub(crate) fn add_extension_targets(&mut self, targets: &[NavigationTargetContribution]) {
        for target in targets {
            for program in &target.programs {
                let source = NavigationTargetSource::Extension {
                    id: target.extension_id.clone(),
                    target: target.name.clone(),
                };
                if let Some(registration) = self
                    .registrations
                    .iter_mut()
                    .find(|entry| entry.program.eq_ignore_ascii_case(program))
                {
                    if !registration.sources.contains(&source) {
                        registration.sources.push(source);
                    }
                    continue;
                }
                self.editors.push(program.clone());
                self.registrations.push(NavigationProgramRegistration {
                    program: program.clone(),
                    sources: vec![source],
                });
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NavigationTargetContribution {
    pub(crate) name: String,
    pub(crate) programs: Vec<String>,
    pub(crate) extension_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NavigationProgramRegistration {
    pub(crate) program: String,
    pub(crate) sources: Vec<NavigationTargetSource>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NavigationTargetSource {
    Builtin,
    Extension { id: String, target: String },
    User,
}

/// Foreground programs that `smart-focus-*` forwards navigation keys to by default. Names match
/// the platform's foreground executable basename and cover common split-aware editors and TUIs;
/// extensions augment these, while `[navigation] editors` replaces the complete resolved list.
const DEFAULT_SPLIT_EDITORS: &[&str] = &[
    "vim",
    "nvim",
    "vi",
    "view",
    "vimdiff",
    "nvim-wrapped",
    "hx",
    "helix",
    "kak",
    "emacs",
    "emacsclient",
    "fzf",
];

/// Which destructive actions require a confirming second press within the confirm window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfirmConfig {
    /// Confirm before closing a pane whose process is still running.
    pub close_pane: bool,
    /// Confirm before killing every pane on the active workspace.
    pub kill_workspace: bool,
    /// Confirm before shutting down the attached session server.
    pub kill_session: bool,
    /// Confirm before closing a temporary session at the leave prompt — the second `Enter` on an
    /// empty name, which shuts its server down and kills its PTYs. With this off, leaving without
    /// naming closes it on the first press. Named sessions are never closed by leaving, so they are
    /// unaffected either way.
    pub quit_ephemeral: bool,
    /// Confirm before discarding the current ephemeral session to start a fresh one (its panes
    /// are killed). Named sessions are detached safely and do not need confirmation.
    pub new_temporary_session: bool,
    /// Confirm before replacing a live disposable session from the profile picker.
    pub load_profile: bool,
}

impl Default for ConfirmConfig {
    fn default() -> Self {
        Self {
            close_pane: false,
            kill_workspace: true,
            kill_session: true,
            quit_ephemeral: true,
            new_temporary_session: true,
            load_profile: true,
        }
    }
}

/// Default fraction of the viewport height the dropdown scratchpad occupies.
pub const SCRATCHPAD_DEFAULT_HEIGHT: f32 = 0.4;
pub const SCRATCHPAD_MIN_HEIGHT: f32 = 0.1;
pub const SCRATCHPAD_MAX_HEIGHT: f32 = 0.9;

#[derive(Clone, Debug)]
pub struct ScratchpadConfig {
    /// Command to run instead of the normal shell (e.g. `btop`); `None` uses the shell.
    pub command: Option<String>,
    pub cwd: Option<String>,
    /// Height as a fraction of the viewport (clamped to `0.1..=0.9`).
    pub height: f32,
}

impl Default for ScratchpadConfig {
    fn default() -> Self {
        Self {
            command: None,
            cwd: None,
            height: SCRATCHPAD_DEFAULT_HEIGHT,
        }
    }
}

/// `[shell_integration] mode` (cross-platform plan Phase 8): whether rozi injects its
/// OSC 7/133 shell-integration scripts into resolved-interactive-shell spawns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShellIntegrationMode {
    /// Inject for a recognized shell (bash/zsh/fish today; PowerShell/cmd.exe stay documented
    /// opt-in per the plan even once Milestone 2 lands), unless an existing rozi or
    /// terminal-native integration is already loaded.
    #[default]
    Auto,
    /// Never inject; panes get whatever shell config/integration the user already has.
    Off,
}

impl ShellIntegrationMode {
    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ShellIntegrationConfig {
    pub mode: ShellIntegrationMode,
}

#[derive(Clone, Debug, Default)]
pub struct EnvironmentConfig {
    /// Additional client-process variables to copy into newly created local panes.
    pub forward: Vec<String>,
}

/// Default `window_title`: rozi, the session when it has a name, and the focused pane.
pub const DEFAULT_WINDOW_TITLE: &str = "rozi · {session} · {pane}";

/// What an unqualified second launch of rozi-desktop does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DesktopSecondInstance {
    #[default]
    Focus,
    NewWindow,
}

/// Default `desktop.floating_inactive_opacity`.
pub const DEFAULT_FLOATING_INACTIVE_OPACITY: f32 = 0.9;

/// How rozi-desktop draws rozi: with its desktop effects, or like rozi in a terminal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DesktopEffects {
    /// Rounded corners, shadows, translucency and motion finer than a cell.
    #[default]
    Full,
    /// Square, opaque chrome that moves in whole cells, as in a terminal.
    Plain,
}

/// Which panes use desktop frames when full desktop effects are enabled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DesktopPaneEffects {
    Off,
    Floating,
    #[default]
    All,
}

/// Which macOS Option keys the native frontend treats as Alt.
///
/// The left key by default, so the default held modifier works. The right key still types the
/// layout's characters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DesktopMacosOptionAsAlt {
    None,
    #[default]
    Left,
    Right,
    Both,
}

/// Which cell backgrounds the desktop window's background opacity reaches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DesktopTranslucentCells {
    /// Only cells in the window background color.
    WindowBackground,
    /// Also colors close to it (panels, selections, tints); accents stay opaque.
    #[default]
    Surfaces,
    /// Every cell background except reversed cells.
    All,
}

/// Native macOS window title bar style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DesktopMacosTitlebar {
    #[default]
    Themed,
    Native,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Interactive-shell override (argument-preserving; first element is the program). `None`
    /// falls through to `$SHELL`/`/bin/sh` on Unix or `pwsh.exe`/`powershell.exe`/`%COMSPEC%`/
    /// `cmd.exe` on Windows - see [`crate::platform::command::resolve_interactive_shell`].
    pub shell: Option<Vec<String>>,
    /// Command-runner override (argument-preserving) used for one-off command lines: pane/popup
    /// commands, hooks, workbar `command:` segments, `[keys] run`, profile commands, and
    /// control-socket run requests. `None` falls through to a fixed, non-detection-based default
    /// (`["/bin/sh", "-c"]` on Unix, `[%COMSPEC%, "/D", "/S", "/C"]` on Windows) - see
    /// [`crate::platform::command::resolve_command_shell`].
    pub command_shell: Option<Vec<String>>,
    /// Whether pane shells start as login shells; applied by
    /// [`crate::platform::command::resolve_interactive_shell`].
    pub login_shell: crate::platform::command::LoginShell,
    pub shell_integration: ShellIntegrationConfig,
    pub environment: EnvironmentConfig,
    pub cwd: Option<String>,
    pub scrollback: usize,
    /// Ceiling on frames the client draws for content nothing asked it to redraw: every live pane
    /// is polled on this cadence, and animations advance on it. Lowering it trades smoothness for
    /// client CPU, which is the trade worth making over a slow link or on battery. The server's PTY
    /// reads are unaffected - output is coalesced into fewer repaints, never dropped.
    pub frame_rate: u16,
    /// Use Nerd Font private-use glyphs for decorative UI chrome: pane title icons, workbar
    /// location and named-session badges, the Sessions sidebar client-count badge, sidebar
    /// directory chevrons, the Files explorer search prefix, and `round`/`arrow` end caps.
    /// File-kind icons in the sidebar still need the per-tab `icons` flag as well. On by default
    /// so existing installs keep their current look.
    pub nerd_icons: bool,
    /// Format of the native or enclosing terminal window's title, kept in sync with the session and focused pane
    /// (see `update::host_title`). Empty leaves the host title alone.
    pub window_title: String,
    pub desktop_second_instance: DesktopSecondInstance,
    pub desktop_effects: DesktopEffects,
    pub desktop_pane_effects: DesktopPaneEffects,
    /// Round the outer corners of the filled, padded workbar under full desktop effects.
    pub desktop_rounded_workbar: bool,
    /// Under full desktop effects, the opacity of the focused floating pane (`1.0` is opaque).
    pub desktop_floating_active_opacity: f32,
    /// Under full desktop effects, the opacity of floating panes without focus and of a pane
    /// being dragged.
    pub desktop_floating_inactive_opacity: f32,
    /// Which macOS Option keys act as Alt shortcuts in native windows.
    pub desktop_macos_option_as_alt: DesktopMacosOptionAsAlt,
    pub desktop_macos_titlebar: DesktopMacosTitlebar,
    pub desktop_icon: Option<PathBuf>,
    pub desktop_font: tui_lipan::host::WindowFont,
    /// Opacity of the native desktop window's default background (`0.0..=1.0`; `1.0` is opaque).
    pub desktop_background_opacity: f32,
    /// Which cell backgrounds `desktop_background_opacity` reaches.
    pub desktop_translucent_cells: DesktopTranslucentCells,
    /// Inner padding `[horizontal, vertical]` around the desktop window's cell grid in logical pixels.
    pub desktop_window_padding: [u16; 2],
    /// Whether bold text in normal ANSI colors uses the bright palette slots in the desktop app.
    pub desktop_bold_is_bright: bool,
    /// Request read-only accessibility outlines from trusted local native apps.
    pub desktop_native_pane_accessibility: bool,
    /// Let trusted local native apps receive drops when clipboard drag and drop is enabled.
    pub desktop_native_pane_drag_and_drop: bool,
    /// Optional initial desktop window size as `(columns, rows)`.
    pub desktop_window_size: Option<(u16, u16)>,
    pub cursor: super::CursorConfig,
    pub input: InputConfig,
    pub animations: WindowAnimationConfig,
    pub theme: ThemeConfig,
    pub profile: ProfileConfig,
    pub worktrees: WorktreesConfig,
    pub session: SessionConfig,
    pub remote: RemoteConfig,
    pub layout: LayoutConfig,
    pub pane: PaneConfig,
    pub clipboard: ClipboardConfig,
    pub mouse: MouseConfig,
    pub updates: UpdatesConfig,
    pub notifications: NotificationsConfig,
    pub sounds: SoundsConfig,
    pub navigation: NavigationConfig,
    pub confirm: ConfirmConfig,
    pub scratchpad: ScratchpadConfig,
    pub sidebar: SidebarConfig,
    pub rules: Vec<RuleConfig>,
    pub hints: Vec<HintConfig>,
    pub link_handlers: Vec<LinkHandler>,
    /// Rows added to right-click menus: `[[context_menus]]` first, then extensions'.
    pub context_menus: Vec<MenuContribution>,
    pub hooks: Vec<HookConfig>,
    pub commands: Vec<NamedCommand>,
    pub services: Vec<ServiceConfig>,
    /// Agent definitions from `[[agents]]` and from installed extensions, ahead of the built-in
    /// catalog. Detection happens in the session server, so this is what the controller hands it;
    /// see [`crate::agent_detection::AgentCatalog`].
    pub agents: Vec<crate::agent_detection::AgentDefinition>,
    pub agent_launch: super::AgentLaunchConfig,
    /// Stable IDs of extensions that are valid, compatible, unique, and enabled for this load.
    pub active_extensions: HashSet<String>,
    /// Chords extensions asked for and got: command id -> bindings. Separate from
    /// [`Self::key_overrides`], which means "the user bound this by hand" and outranks these.
    pub extension_key_defaults: HashMap<String, Vec<KeyBinding>>,
    /// Granted `[[suggested_keybindings]]`, keyed by extension-bindable core action id.
    pub extension_action_key_defaults: HashMap<String, Vec<KeyBinding>>,
    /// Every enabled extension suggestion and its deterministic resolution, including provenance
    /// for reports and picker details.
    pub suggested_keybinding_resolutions:
        Vec<super::extensions::ExtensionSuggestedKeybindingDiagnostic>,
    /// Stable IDs of every extension present on disk, whatever its status. Wider than
    /// [`Self::active_extensions`] on purpose: a durable sidebar placement naming a tab from a
    /// disabled or currently broken extension is kept, and only one that is gone gets pruned.
    pub installed_extensions: HashSet<String>,
    /// Installed candidates that are invalid, incompatible, or ambiguous.
    pub extension_problems: usize,
    /// Process-facing definitions used to preserve or rotate opaque runtime fencing tokens.
    pub(crate) extension_runtime:
        std::collections::BTreeMap<String, super::extensions::ExtensionRuntimeFingerprint>,
    /// Contributions that run on a session host rather than here, per extension that has any.
    pub extension_placements:
        std::collections::BTreeMap<String, super::extensions::placement::SharedPlacements>,
    pub logging: LoggingConfig,
    pub capture: CaptureConfig,
    pub recording: RecordingConfig,
    pub workbar: WorkbarConfig,
    /// `[keys]` action and named-command entries as written. The source of truth for anything that
    /// edits bindings; see [`crate::config::BindingExpr`].
    pub key_sources: HashMap<String, super::KeyOverrideSpec>,
    /// [`Self::key_sources`] resolved for [`Self::input`]: command id -> native `KeyBinding`
    /// shortcuts. A command id present with an empty list is an explicit unbind; an id absent here
    /// uses the built-in defaults (see `crate::commands`). Never edited directly.
    pub key_overrides: HashMap<String, Vec<KeyBinding>>,
    /// User-defined `[keys]` entries keyed by a literal trigger binding (rather than a built-in
    /// action id): each becomes its own generated command (see `crate::commands`).
    pub user_commands: Vec<UserCommand>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookConfig {
    pub event: crate::events::EventKind,
    pub run: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ServiceRestart {
    #[default]
    OnFailure,
    Always,
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceConfig {
    pub name: String,
    pub launch: ServiceLaunch,
    pub cwd: Option<String>,
    pub restart: ServiceRestart,
    pub env: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceLaunch {
    Direct(Vec<String>),
    Shell(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedCommand {
    pub id: String,
    pub label: Option<String>,
    pub action: UserCommandAction,
    pub category: String,
    pub env: Vec<(String, String)>,
    /// Key steps an extension suggests after the leader prefix. A suggestion only: it is resolved
    /// into [`Config::extension_key_defaults`] at load, and dropped there if anything already
    /// answers to that chord. Always `None` for a `config.toml` command, which has `[keys]`.
    pub default_key: Option<String>,
    /// Left out of the command palette until its extension shows it. The manifest's starting
    /// choice; an extension changes it at runtime with `command-visibility`, which a UI keeps per
    /// extension generation. Always `false` for a `config.toml` command.
    pub hidden: bool,
}

impl NamedCommand {
    /// The extension that declared this command, or `None` for a `config.toml` command.
    pub fn extension(&self) -> Option<&str> {
        self.env
            .iter()
            .find(|(key, _)| key == "ROZI_EXTENSION")
            .map(|(_, value)| value.as_str())
    }

    pub fn label(&self) -> String {
        if let Some(label) = &self.label {
            return label.clone();
        }
        user_command_action_label(&self.action)
    }
}

/// Default ceiling on one pane log file. Generous enough that an ordinary logged session never
/// reaches it, small enough that a runaway pane cannot quietly fill the state directory.
pub const DEFAULT_LOG_MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct LoggingConfig {
    pub dir: Option<PathBuf>,
    /// Size ceiling for one pane log file. `0` disables the cap and restores unbounded growth.
    pub max_bytes: u64,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            dir: None,
            max_bytes: DEFAULT_LOG_MAX_BYTES,
        }
    }
}

/// `[capture]`: where the Screenshot pane and Screenshot UI actions write, and at what size.
#[derive(Clone, Debug)]
pub struct CaptureConfig {
    /// `None` writes into `rozi` in the pictures folder, else `captures` in the state directory.
    pub dir: Option<PathBuf>,
    /// PNG scale, `1..=`[`crate::control::MAX_CAPTURE_SCALE`].
    pub scale: u8,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            dir: None,
            scale: 1,
        }
    }
}

/// `[recording]`: what a pane recording uses when its request leaves something out. Read by the
/// session server that records, on its own host, when each recording starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingConfig {
    /// `None` writes into `rozi` in the videos folder, else `recordings` in the state directory.
    pub dir: Option<PathBuf>,
    pub max_fps: u32,
    pub duration_ms: u64,
    pub max_bytes: u64,
    /// Whether a UI recording shows its `REC` chip, and so records it. `--hide-indicator` hides it
    /// for one recording.
    pub ui_indicator: bool,
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self {
            dir: None,
            max_fps: crate::control::DEFAULT_RECORDING_MAX_FPS,
            duration_ms: crate::control::DEFAULT_RECORDING_DURATION_MS,
            max_bytes: crate::control::DEFAULT_RECORDING_MAX_BYTES,
            ui_indicator: true,
        }
    }
}

#[derive(Clone, Debug)]
pub enum RuleMatcher {
    Substring(String),
    Regex(regex_lite::Regex),
}

impl PartialEq for RuleMatcher {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Substring(a), Self::Substring(b)) => a == b,
            (Self::Regex(a), Self::Regex(b)) => a.as_str() == b.as_str(),
            _ => false,
        }
    }
}

impl Eq for RuleMatcher {}

impl RuleMatcher {
    pub fn matches(&self, command: &str) -> bool {
        match self {
            Self::Substring(needle) => command.contains(needle),
            Self::Regex(regex) => regex.is_match(command),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Substring(needle) => needle.clone(),
            Self::Regex(regex) => regex.as_str().to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RuleConfig {
    pub matcher: RuleMatcher,
    pub float: bool,
    pub width: Option<f32>,
    pub height: Option<f32>,
    /// Where a floating pane is placed. Ignored unless [`Self::float`] is set.
    pub position: FloatPosition,
    /// Zero-based workspace index.
    pub workspace: Option<usize>,
    pub focus: bool,
    pub fullscreen: bool,
}

/// Where a rule-spawned (or `spawn-float`) floating pane sits on the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FloatPosition {
    #[default]
    Center,
    /// Center of the pane at the last mouse pointer. Falls back to canvas center when no pointer
    /// has been seen this run.
    Cursor,
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl FloatPosition {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "center" => Self::Center,
            "cursor" => Self::Cursor,
            "top-left" => Self::TopLeft,
            "top" => Self::Top,
            "top-right" => Self::TopRight,
            "left" => Self::Left,
            "right" => Self::Right,
            "bottom-left" => Self::BottomLeft,
            "bottom" => Self::Bottom,
            "bottom-right" => Self::BottomRight,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Center => "center",
            Self::Cursor => "cursor",
            Self::TopLeft => "top-left",
            Self::Top => "top",
            Self::TopRight => "top-right",
            Self::Left => "left",
            Self::Right => "right",
            Self::BottomLeft => "bottom-left",
            Self::Bottom => "bottom",
            Self::BottomRight => "bottom-right",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkHandler {
    pub schemes: Vec<String>,
    /// Lowercase file-name patterns limiting which files a `file` handler opens; empty opens all.
    pub files: Vec<String>,
    pub action: LinkAction,
}

impl LinkHandler {
    /// Whether this handler opens a `scheme` link, and for a `file` link, the file at `path`.
    pub fn opens(&self, scheme: &str, path: Option<&str>) -> bool {
        if !self
            .schemes
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(scheme))
        {
            return false;
        }
        if self.files.is_empty() || !scheme.eq_ignore_ascii_case("file") {
            return true;
        }
        let Some(path) = path else {
            return false;
        };
        let name = path
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_lowercase();
        self.files
            .iter()
            .any(|pattern| wildcard_match(pattern, &name))
    }
}

/// Match `text` against a pattern where `*` stands for any run of characters and `?` for one.
pub(crate) fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    // Where the last `*` was, and the text position it is currently stretched to.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&ch) if ch == '?' || ch == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((star_p, star_t)) => {
                    p = star_p + 1;
                    t = star_t + 1;
                    star = Some((star_p, star_t + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&ch| ch == '*')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkAction {
    Inline(UserCommandAction),
    Command(String),
}

/// Which right-click menu a contribution adds to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuTarget {
    Pane,
    EmptyWorkspace,
    File,
    Directory,
    GitFile,
}

impl MenuTarget {
    pub(crate) fn is_file(self) -> bool {
        matches!(self, Self::File | Self::Directory | Self::GitFile)
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "pane" => Some(Self::Pane),
            "empty-workspace" => Some(Self::EmptyWorkspace),
            "file" => Some(Self::File),
            "directory" => Some(Self::Directory),
            "git-file" => Some(Self::GitFile),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pane => "pane",
            Self::EmptyWorkspace => "empty-workspace",
            Self::File => "file",
            Self::Directory => "directory",
            Self::GitFile => "git-file",
        }
    }
}

/// A row or submenu added to right-click menus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuContribution {
    /// `<extension>.<name>`, or a position for one from `config.toml`.
    pub id: String,
    pub label: String,
    pub on: Vec<MenuTarget>,
    pub content: MenuContent,
    /// Hidden by the user. Its publishers are still served.
    pub hidden: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuContent {
    /// One row.
    Action(LinkAction),
    /// A submenu of declared rows.
    Entries(Vec<MenuEntry>),
    /// A submenu of rows the extension publishes, each of which runs `command`.
    Stream { command: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub label: String,
    pub action: LinkAction,
}

#[derive(Clone, Debug)]
pub struct HintConfig {
    pub pattern: regex_lite::Regex,
    pub open: bool,
    pub on_open: Option<LinkAction>,
}

impl PartialEq for HintConfig {
    fn eq(&self, other: &Self) -> bool {
        self.open == other.open
            && self.on_open == other.on_open
            && self.pattern.as_str() == other.pattern.as_str()
    }
}

/// What a user-defined keybinding does: `Run` spawns a new pane running the shell command;
/// `Send` writes literal text to the focused pane's PTY (TOML escapes like `\n` already work);
/// `Popup` runs the command in a centered floating pane.
///
/// `keep_open` preserves command output after exit instead of tearing the pane down. A `Run` pane
/// then becomes an interactive shell; a `Popup` remains as a read-only result. It defaults to
/// `true` because a user command names a specific thing to run, and its output is the reason it was
/// run at all. Long-lived programs that own the pane for their whole life (`nvim`, `lazygit`) are
/// the case worth setting `keep_open = false` on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserCommandAction {
    Run {
        command: String,
        keep_open: bool,
    },
    Send(String),
    Popup {
        command: String,
        keep_open: bool,
    },
    /// Run detached with no pane and no popup, output discarded.
    ///
    /// For a command whose whole result is a side effect - it drives rozi over the control socket,
    /// or hands off to another program - a pane is pure cost: the layout opens and closes around
    /// output nobody reads. `keep_open` has no meaning here because nothing is held open. A
    /// non-zero exit still raises an error toast, so this is quiet rather than silent.
    Exec {
        command: String,
    },
    /// Run an argv vector directly without a command shell.
    ExecDirect {
        argv: Vec<String>,
    },
}

impl UserCommandAction {
    /// A `run` action with the default hold-after-exit behavior.
    pub fn run(command: impl Into<String>) -> Self {
        Self::Run {
            command: command.into(),
            keep_open: true,
        }
    }

    /// A `popup` action with the default hold-after-exit behavior.
    pub fn popup(command: impl Into<String>) -> Self {
        Self::Popup {
            command: command.into(),
            keep_open: true,
        }
    }

    /// The command line or literal text the action carries, for labels and detail lines.
    pub fn target(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Run { command, .. } | Self::Popup { command, .. } | Self::Exec { command } => {
                std::borrow::Cow::Borrowed(command)
            }
            Self::Send(text) => std::borrow::Cow::Borrowed(text),
            Self::ExecDirect { argv } => std::borrow::Cow::Owned(argv.join(" ")),
        }
    }
}

pub const INPUT_DEFAULT_SCROLL_MULTIPLIER: u16 = 3;
pub const INPUT_MIN_SCROLL_MULTIPLIER: u16 = 1;
pub const INPUT_MAX_SCROLL_MULTIPLIER: u16 = 50;

pub const SIDEBAR_MIN_WIDTH: u16 = 16;
pub const SIDEBAR_MAX_WIDTH: u16 = 80;
pub const SIDEBAR_MAX_PANELS: usize = 3;
pub const SIDEBAR_MIN_COMMAND_INTERVAL_SECS: u64 = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SidebarPosition {
    #[default]
    Left,
    Right,
}

impl SidebarPosition {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SidebarTabId(String);

impl SidebarTabId {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarLauncherEntry {
    pub label: String,
    /// Section this entry belongs under, or `None` for the unheaded run at the top of the tab.
    /// Entries are clustered by it at parse time, so the stored order is already display order.
    pub group: Option<String>,
    pub action: UserCommandAction,
}

/// Which projection a file-tree sidebar tab shows. The two tabs are one integration over the same
/// widget: `Files` browses the tree, `Changes` shows only paths git reports as changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarTreeView {
    Files,
    Changes,
}

impl SidebarTreeView {
    pub fn id(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Changes => "git",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Changes => "Git",
        }
    }
}

/// Where a file-tree tab is rooted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarTreeRoot {
    /// The focused pane's working directory: browse where you are.
    #[default]
    Cwd,
    /// The git repository containing that directory, so changes elsewhere in the repo are still
    /// visible from a subdirectory. Falls back to the working directory outside a repository.
    Repo,
}

impl SidebarTreeRoot {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "cwd" | "pane" => Some(Self::Cwd),
            "repo" | "repository" | "root" => Some(Self::Repo),
            _ => None,
        }
    }
}

pub const SIDEBAR_TREE_MAX_ENTRIES_LIMIT: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarTreeConfig {
    pub root: SidebarTreeRoot,
    pub show_hidden: bool,
    /// Show the fuzzy-find input above the tree.
    pub explorer: bool,
    /// Show `+N -M` diff stats beside change markers.
    pub diff_stats: bool,
    /// In the changes view, fold directories that hold only one changed subdirectory into a single
    /// `a/b/c` row.
    pub compact_dirs: bool,
    pub max_entries: usize,
    /// What activating a row does. `{path}` is replaced with the activated path.
    pub on_click: Option<UserCommandAction>,
}

impl SidebarTreeConfig {
    /// Defaults per view: browsing wants the pane's directory, a search bar, and no change noise,
    /// while the changes view is only useful repo-wide and with diff stats on, and lists too few
    /// files to need searching.
    pub fn for_view(view: SidebarTreeView) -> Self {
        Self {
            root: match view {
                SidebarTreeView::Files => SidebarTreeRoot::Cwd,
                SidebarTreeView::Changes => SidebarTreeRoot::Repo,
            },
            show_hidden: true,
            explorer: view == SidebarTreeView::Files,
            diff_stats: view == SidebarTreeView::Changes,
            compact_dirs: true,
            max_entries: 2_000,
            on_click: Some(UserCommandAction::Send("{path}".to_string())),
        }
    }
}

/// How the Activity and Agents tabs lay out several checkouts of one repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorktreeLayout {
    /// Each checkout is its own section, headed by the repository and its branch.
    #[default]
    Separate,
    /// One section per repository, with each checkout's branch as a line beneath it.
    Repository,
}

impl WorktreeLayout {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "separate" => Some(Self::Separate),
            "repository" => Some(Self::Repository),
            _ => None,
        }
    }
}

/// Options for the Activity tab, from its table form in `[sidebar] tabs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SidebarActivityConfig {
    pub worktrees: WorktreeLayout,
    /// List agents alongside other activities. Off by default: the Agents tab lists every agent,
    /// so Activity keeps to what nothing else shows.
    pub agents: bool,
}

/// Options for the Agents tab. Kept apart from Activity's, so one tab can name each repository once
/// while the other keeps a section per checkout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SidebarAgentsConfig {
    pub worktrees: WorktreeLayout,
    /// What activating a conversation running in the background of its pane does.
    pub open: AgentRowOpen,
}

/// What a click or Enter on an agent conversation running in the background of its pane does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentRowOpen {
    /// Go to its pane and ask the program there to show it.
    #[default]
    Switch,
    /// Reopen it in a new pane of the current session.
    Pane,
}

impl AgentRowOpen {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "switch" => Some(Self::Switch),
            "pane" => Some(Self::Pane),
            _ => None,
        }
    }

    /// What Ctrl+click and Ctrl+Enter do instead.
    pub fn other(self) -> Self {
        match self {
            Self::Switch => Self::Pane,
            Self::Pane => Self::Switch,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarTab {
    Activity {
        config: SidebarActivityConfig,
    },
    /// Every agent this client knows about, in every session and on every connected host.
    Agents {
        config: SidebarAgentsConfig,
    },
    /// The current session host's installed agents and custom commands.
    Launchers,
    /// Every checkout any session works in, on every host, by repository.
    Projects,
    Panes,
    Sessions,
    /// The focused pane's repository's Git worktrees.
    Worktrees,
    Tree {
        view: SidebarTreeView,
        config: SidebarTreeConfig,
    },
    Launcher {
        name: SidebarTabId,
        label: String,
        entries: Vec<SidebarLauncherEntry>,
        /// Environment an extension's tab passes to whatever its rows launch. Empty for a
        /// `config.toml` tab, which runs as the user with nothing added.
        env: Vec<(String, String)>,
    },
    Command {
        name: SidebarTabId,
        label: String,
        command: String,
        interval_secs: u64,
        on_click: Option<UserCommandAction>,
        /// Marks which output lines are section headers rather than rows. A line starting with it
        /// renders as a header with the prefix stripped; without it every line is an ordinary row,
        /// which is what a command that knows nothing about rozi produces.
        group_prefix: Option<String>,
        /// Environment for the polling process and for `on_click`. Empty for a `config.toml` tab.
        env: Vec<(String, String)>,
        /// How the command's output becomes rows.
        format: SidebarCommandFormat,
    },
    /// Rows published by programs over `rozi sidebar publish` streams, one or more at once.
    Stream {
        name: SidebarTabId,
        label: String,
    },
}

/// How a command tab reads its command's output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarCommandFormat {
    /// One row per output line.
    #[default]
    Lines,
    /// One JSON object, `{"rows":[...]}`, describing a tree of rows.
    Json,
}

impl SidebarCommandFormat {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "lines" => Some(Self::Lines),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

impl SidebarTab {
    /// A file-tree tab at that view's own defaults.
    pub fn tree(view: SidebarTreeView) -> Self {
        Self::Tree {
            view,
            config: SidebarTreeConfig::for_view(view),
        }
    }

    /// The Activity tab with its default options.
    pub const fn activity() -> Self {
        Self::Activity {
            config: SidebarActivityConfig {
                worktrees: WorktreeLayout::Separate,
                agents: false,
            },
        }
    }

    /// The Agents tab with its default options.
    pub const fn agents() -> Self {
        Self::Agents {
            config: SidebarAgentsConfig {
                worktrees: WorktreeLayout::Separate,
                open: AgentRowOpen::Switch,
            },
        }
    }

    pub fn id(&self) -> SidebarTabId {
        match self {
            Self::Activity { .. } => SidebarTabId::new("activity"),
            Self::Agents { .. } => SidebarTabId::new("agents"),
            Self::Launchers => SidebarTabId::new("launchers"),
            Self::Projects => SidebarTabId::new("projects"),
            Self::Panes => SidebarTabId::new("panes"),
            Self::Sessions => SidebarTabId::new("sessions"),
            Self::Worktrees => SidebarTabId::new("worktrees"),
            Self::Tree { view, .. } => SidebarTabId::new(view.id()),
            Self::Launcher { name, .. }
            | Self::Command { name, .. }
            | Self::Stream { name, .. } => name.clone(),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Activity { .. } => "Activity",
            Self::Agents { .. } => "Agents",
            Self::Launchers => "Launchers",
            Self::Projects => "Projects",
            Self::Panes => "Panes",
            Self::Sessions => "Sessions",
            Self::Worktrees => "Worktrees",
            Self::Tree { view, .. } => view.label(),
            Self::Launcher { label, .. }
            | Self::Command { label, .. }
            | Self::Stream { label, .. } => label,
        }
    }

    /// Whether the tab body manages its own scrolling. The file tree scrolls internally, so the
    /// sidebar must not wrap it in a second scroll view.
    pub fn scrolls_itself(&self) -> bool {
        matches!(self, Self::Tree { .. })
    }

    /// Environment the tab's own processes receive. Only an extension's tab carries any: it is how
    /// a contributed tab is told where it is installed and what the user configured.
    pub fn env(&self) -> &[(String, String)] {
        match self {
            Self::Launcher { env, .. } | Self::Command { env, .. } => env,
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarTabLocation {
    pub dock: String,
    /// One-based panel number, matching Settings and the tab manager.
    pub panel: usize,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarLayoutPreset {
    pub name: String,
    pub label: String,
    pub layout: SidebarDockLayout,
}

/// Durable docking preferences for one sidebar side.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SidebarDock {
    pub width: u16,
    pub panels: Vec<SidebarDockPanel>,
}

impl Default for SidebarDock {
    fn default() -> Self {
        Self {
            width: 32,
            panels: Vec::new(),
        }
    }
}

impl SidebarDock {
    /// Normalized display weights for the panels at `homes`.
    pub fn displayed_weights(&self, homes: &[usize]) -> Vec<f32> {
        if homes.is_empty() {
            return Vec::new();
        }
        let weights: Vec<f64> = homes
            .iter()
            .map(|&home| {
                self.panels
                    .get(home)
                    .map_or(1.0, |panel| f64::from(panel.weight))
            })
            .collect();
        let total: f64 = weights.iter().sum();
        weights
            .into_iter()
            .map(|weight| ((weight / total) as f32).max(f32::MIN_POSITIVE))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SidebarDockPanel {
    pub weight: f32,
    pub tabs: Vec<String>,
}

impl Default for SidebarDockPanel {
    fn default() -> Self {
        Self {
            weight: 1.0,
            tabs: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SidebarDockLayout {
    pub left: SidebarDock,
    pub right: SidebarDock,
    pub hidden: Vec<String>,
}

impl Default for SidebarDockLayout {
    fn default() -> Self {
        Self {
            left: SidebarDock {
                panels: vec![
                    SidebarDockPanel {
                        weight: 0.4,
                        tabs: vec![
                            "agents".into(),
                            "activity".into(),
                            "panes".into(),
                            "sessions".into(),
                            "launchers".into(),
                        ],
                    },
                    SidebarDockPanel {
                        weight: 0.6,
                        tabs: vec![
                            "files".into(),
                            "git".into(),
                            "worktrees".into(),
                            "projects".into(),
                        ],
                    },
                ],
                ..SidebarDock::default()
            },
            right: SidebarDock::default(),
            hidden: vec!["launchers".into()],
        }
    }
}

/// What a file or saved layout sets for one dock; anything left out keeps its default.
#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SidebarDockPatch {
    pub(crate) width: Option<u16>,
    pub(crate) panels: Option<Vec<SidebarDockPanel>>,
}

/// What a file or saved layout sets for both docks.
#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SidebarLayoutPatch {
    pub(crate) left: Option<SidebarDockPatch>,
    pub(crate) right: Option<SidebarDockPatch>,
    pub(crate) hidden: Vec<String>,
}

impl<'de> serde::Deserialize<'de> for SidebarDockLayout {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        SidebarLayoutPatch::deserialize(deserializer).map(Self::from_patch)
    }
}

impl SidebarDockLayout {
    /// The default layout with `patch` applied.
    pub(crate) fn from_patch(patch: SidebarLayoutPatch) -> Self {
        let mut layout = Self {
            hidden: patch.hidden,
            ..Self::default()
        };
        let explicit: [HashSet<String>; 2] = [&patch.left, &patch.right].map(|dock| {
            dock.as_ref()
                .and_then(|dock| dock.panels.as_ref())
                .into_iter()
                .flatten()
                .flat_map(|panel| panel.tabs.iter().cloned())
                .collect()
        });
        for (index, (side, patch)) in [
            (SidebarPosition::Left, patch.left),
            (SidebarPosition::Right, patch.right),
        ]
        .into_iter()
        .enumerate()
        {
            let dock = layout.dock_mut(side);
            let explicit_panels = patch.as_ref().is_some_and(|p| p.panels.is_some());
            if let Some(patch) = patch {
                if let Some(width) = patch.width {
                    dock.width = width;
                }
                if let Some(panels) = patch.panels {
                    dock.panels = panels;
                }
            }
            // An explicit assignment overrides a fallback placement on the opposite dock.
            if !explicit_panels {
                for panel in &mut dock.panels {
                    // Let the catalog place opt-in tabs when the file only sets a width.
                    panel
                        .tabs
                        .retain(|id| id != "launchers" && !explicit[1 - index].contains(id));
                }
            }
        }
        layout
    }
}

impl SidebarDockLayout {
    pub fn dock(&self, side: SidebarPosition) -> &SidebarDock {
        match side {
            SidebarPosition::Left => &self.left,
            SidebarPosition::Right => &self.right,
        }
    }
    pub fn dock_mut(&mut self, side: SidebarPosition) -> &mut SidebarDock {
        match side {
            SidebarPosition::Left => &mut self.left,
            SidebarPosition::Right => &mut self.right,
        }
    }
    pub fn location(&self, id: &str) -> Option<(SidebarPosition, usize)> {
        [SidebarPosition::Left, SidebarPosition::Right]
            .into_iter()
            .find_map(|side| {
                self.dock(side)
                    .panels
                    .iter()
                    .position(|panel| panel.tabs.iter().any(|tab| tab == id))
                    .map(|panel| (side, panel))
            })
    }
    pub fn place(&mut self, id: &str, side: SidebarPosition, panel: usize) {
        for side in [SidebarPosition::Left, SidebarPosition::Right] {
            for panel in &mut self.dock_mut(side).panels {
                panel.tabs.retain(|tab| tab != id);
            }
        }
        let dock = self.dock_mut(side);
        dock.panels
            .resize_with(dock.panels.len().max(panel + 1), SidebarDockPanel::default);
        dock.panels[panel].tabs.push(id.to_string());
    }
    /// Remove any saved panel that no longer owns a tab.
    pub fn prune_empty_panels(&mut self) {
        for side in [SidebarPosition::Left, SidebarPosition::Right] {
            self.dock_mut(side)
                .panels
                .retain(|panel| !panel.tabs.is_empty());
        }
    }
    /// Append a saved panel after the caller has checked the dock's visible capacity.
    pub(crate) fn place_in_new_panel(&mut self, id: &str, side: SidebarPosition) {
        for dock_side in [SidebarPosition::Left, SidebarPosition::Right] {
            for panel in &mut self.dock_mut(dock_side).panels {
                panel.tabs.retain(|tab| tab != id);
            }
        }
        self.prune_empty_panels();
        let dock = self.dock_mut(side);
        let weight = if dock.panels.is_empty() {
            1.0
        } else {
            let total: f64 = dock.panels.iter().map(|p| f64::from(p.weight)).sum();
            ((total / dock.panels.len() as f64) as f32).max(f32::MIN_POSITIVE)
        };
        dock.panels.push(SidebarDockPanel {
            weight,
            tabs: vec![id.to_string()],
        });
    }
    pub fn validate(&mut self, warnings: &mut Vec<String>) {
        let mut seen = HashSet::new();
        for side in [SidebarPosition::Left, SidebarPosition::Right] {
            let dock = self.dock_mut(side);
            dock.width = dock.width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
            for panel in &mut dock.panels {
                if !panel.weight.is_finite() || panel.weight <= 0.0 {
                    warnings.push(format!(
                        "sidebar.layout.{} panel weight must be finite and positive; using 1",
                        side.id()
                    ));
                    panel.weight = 1.0;
                }
                panel.tabs.retain(|id| {
                    let keep = !id.trim().is_empty() && seen.insert(id.clone());
                    if !keep {
                        warnings.push(format!(
                            "Duplicate or empty sidebar placement `{id}`; skipped"
                        ));
                    }
                    keep
                });
            }
            dock.panels.retain(|panel| !panel.tabs.is_empty());
        }
        self.hidden.sort();
        self.hidden.dedup();
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SidebarConfig {
    pub startup: bool,
    pub presets: Vec<SidebarLayoutPreset>,
    pub layout: SidebarDockLayout,
    pub tabs: Vec<SidebarTab>,
    /// The settings each configurable tab offers, by tab id: a built-in tab's own, or the extension
    /// settings an extension tab names. A tab with no settings has no entry.
    pub tab_settings: std::collections::BTreeMap<String, super::setting_schema::SettingsGroup>,
    /// Paints the sidebar with the canvas backdrop instead of the elevated panel fill.
    pub background_follows_canvas: bool,
    /// Keeps one row between each panel's tab bar and its list.
    pub gap: bool,
    /// Paints the tab strip as a distinct bar: an elevated body fill on a solid sidebar,
    /// `surface.element` when the sidebar follows the canvas. Off, the strip matches the body.
    pub background: bool,
    /// End-cap style for sidebar tabs. Half-block is not available on tab bars.
    pub tab_style: CapStyle,
}

impl SidebarConfig {
    /// `[sidebar.settings.agents]`, which governs the Agents view and agent rows in every tab,
    /// whether or not the Agents tab is listed.
    pub fn agents_config(&self) -> SidebarAgentsConfig {
        self.tab_settings
            .get("agents")
            .map(super::sidebar::agents_config)
            .unwrap_or_default()
    }
}

impl Default for SidebarConfig {
    fn default() -> Self {
        // Two panels out of the box: every agent and the session's own state on top, the
        // repository below. The trees cost nothing until their tab is the active one, so carrying
        // them by default only spends sidebar rows, not work.
        let mut tabs = vec![
            SidebarTab::agents(),
            SidebarTab::activity(),
            SidebarTab::Panes,
            SidebarTab::Sessions,
            SidebarTab::Launchers,
            SidebarTab::tree(SidebarTreeView::Files),
            SidebarTab::tree(SidebarTreeView::Changes),
            SidebarTab::Worktrees,
            SidebarTab::Projects,
        ];
        let mut tab_settings =
            super::sidebar::apply_builtin_settings(&mut tabs, &Default::default(), &mut Vec::new());
        tab_settings.insert(
            "worktrees".to_string(),
            super::sidebar::worktrees_group(Default::default(), false, None),
        );
        Self {
            startup: false,
            layout: SidebarDockLayout::default(),
            presets: Vec::new(),
            tabs,
            tab_settings,
            background_follows_canvas: false,
            gap: true,
            background: true,
            tab_style: CapStyle::Padded,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserCommand {
    pub action: UserCommandAction,
    /// The `[keys]` trigger as written. [`Self::bindings`] is this resolved for the current scheme.
    pub trigger: super::BindingExpr,
    /// Every chord this command answers to. A bare key step expands through the input scheme the
    /// same way a built-in action's default does, so one entry yields both the prefix chord and
    /// the held-modifier chord; an explicitly-written chord binds only itself.
    pub bindings: Vec<KeyBinding>,
    /// What the palette and help overlay print for the shortcut. A scheme-expanded command shows
    /// the bare key, matching how a built-in renders, rather than spelling out one of its forms.
    pub hint: String,
    /// Operator-supplied name from `[keys]`, used instead of the generated `Run: <command>`.
    pub label: Option<String>,
}

impl UserCommand {
    /// Human-facing description for the help overlay and command palette, since these have no
    /// static label of their own the way a built-in command does.
    pub fn label(&self) -> String {
        if let Some(label) = &self.label {
            return label.clone();
        }
        user_command_action_label(&self.action)
    }
}

fn user_command_action_label(action: &UserCommandAction) -> String {
    match action {
        UserCommandAction::Run { command, .. } => {
            format!("Run: {}", truncate_for_label(command))
        }
        UserCommandAction::Send(text) => {
            format!("Send: {}", truncate_for_label(&escape_for_label(text)))
        }
        UserCommandAction::Popup { command, .. } => {
            format!("Popup: {}", truncate_for_label(command))
        }
        UserCommandAction::Exec { command } => {
            format!("Exec: {}", truncate_for_label(command))
        }
        UserCommandAction::ExecDirect { argv } => {
            format!("Exec: {}", truncate_for_label(&argv.join(" ")))
        }
    }
}

/// Renders control characters visibly (e.g. a trailing `\n` reads as `\n`, not a line break)
/// so a `send` command's label stays on one line.
fn escape_for_label(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '\n' => "\\n".to_string(),
            '\t' => "\\t".to_string(),
            '\r' => "\\r".to_string(),
            other => other.to_string(),
        })
        .collect()
}

pub fn truncate_for_label(text: &str) -> String {
    const MAX_LEN: usize = 40;
    if text.chars().count() <= MAX_LEN {
        text.to_string()
    } else {
        let mut truncated: String = text.chars().take(MAX_LEN).collect();
        truncated.push('…');
        truncated
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            shell: None,
            command_shell: None,
            login_shell: crate::platform::command::LoginShell::default(),
            shell_integration: ShellIntegrationConfig::default(),
            environment: EnvironmentConfig::default(),
            cwd: std::env::current_dir()
                .ok()
                .map(|path| path.to_string_lossy().to_string()),
            scrollback: 5000,
            frame_rate: DEFAULT_FRAME_RATE,
            nerd_icons: true,
            window_title: DEFAULT_WINDOW_TITLE.to_string(),
            desktop_second_instance: DesktopSecondInstance::default(),
            desktop_effects: DesktopEffects::default(),
            desktop_pane_effects: DesktopPaneEffects::default(),
            desktop_rounded_workbar: true,
            desktop_floating_active_opacity: 1.0,
            desktop_floating_inactive_opacity: DEFAULT_FLOATING_INACTIVE_OPACITY,
            desktop_macos_option_as_alt: DesktopMacosOptionAsAlt::default(),
            desktop_macos_titlebar: DesktopMacosTitlebar::default(),
            desktop_icon: None,
            desktop_font: tui_lipan::host::WindowFont::default(),
            desktop_background_opacity: 1.0,
            desktop_translucent_cells: DesktopTranslucentCells::default(),
            desktop_window_padding: [0, 0],
            desktop_bold_is_bright: false,
            desktop_native_pane_accessibility: false,
            desktop_native_pane_drag_and_drop: false,
            desktop_window_size: None,
            cursor: super::CursorConfig::default(),
            input: InputConfig::default(),
            animations: WindowAnimationConfig::default(),
            theme: ThemeConfig::default(),
            profile: ProfileConfig::default(),
            worktrees: WorktreesConfig::default(),
            session: SessionConfig::default(),
            remote: RemoteConfig::default(),
            layout: LayoutConfig::default(),
            pane: PaneConfig::default(),
            clipboard: ClipboardConfig::default(),
            mouse: MouseConfig::default(),
            updates: UpdatesConfig::default(),
            notifications: NotificationsConfig::default(),
            sounds: SoundsConfig::default(),
            navigation: NavigationConfig::default(),
            confirm: ConfirmConfig::default(),
            scratchpad: ScratchpadConfig::default(),
            sidebar: SidebarConfig::default(),
            rules: Vec::new(),
            hints: Vec::new(),
            link_handlers: Vec::new(),
            context_menus: Vec::new(),
            hooks: Vec::new(),
            commands: Vec::new(),
            services: Vec::new(),
            agents: Vec::new(),
            agent_launch: super::AgentLaunchConfig::default(),
            active_extensions: HashSet::new(),
            installed_extensions: HashSet::new(),
            extension_problems: 0,
            extension_key_defaults: HashMap::new(),
            extension_action_key_defaults: HashMap::new(),
            suggested_keybinding_resolutions: Vec::new(),
            extension_runtime: std::collections::BTreeMap::new(),
            extension_placements: std::collections::BTreeMap::new(),
            logging: LoggingConfig::default(),
            capture: CaptureConfig::default(),
            recording: RecordingConfig::default(),
            workbar: WorkbarConfig::default(),
            key_sources: HashMap::new(),
            key_overrides: HashMap::new(),
            user_commands: Vec::new(),
        }
    }
}

impl Config {
    /// Round, arrow, and custom Private Use Area caps need a Nerd Font; with [`Self::nerd_icons`]
    /// off they render as padded. Styles drawn with standard Unicode stay as they are.
    pub fn effective_cap_style(&self, style: CapStyle) -> CapStyle {
        if self.nerd_icons {
            style
        } else {
            style.font_safe()
        }
    }

    /// Pane title icon for tiled / floating / fullscreen chrome. Empty when nerd icons are off so
    /// the title does not spend columns on a missing glyph or a substitute badge: floating and
    /// fullscreen already change the frame, and a tiled pane is the default.
    pub fn pane_title_icon(&self, fullscreen: bool, floating: bool, pinned: bool) -> &'static str {
        if !self.nerd_icons {
            return "";
        }
        if fullscreen {
            "󰊓"
        } else if pinned {
            "󰐃"
        } else if floating {
            "󰹙"
        } else {
            "󰖲"
        }
    }

    /// What stands in for a locked checkout's ✕ in the Worktrees tab: an open padlock. `○` and `◌`
    /// already mark sessions on the same rail, so the fallback is a shape they do not use.
    pub fn worktree_unlock_icon(&self) -> &'static str {
        self.chrome_icon("\u{f09c}", "◇")
    }

    fn chrome_icon(&self, nerd: &'static str, fallback: &'static str) -> &'static str {
        if self.nerd_icons { nerd } else { fallback }
    }

    /// The dot that marks a recorded pane in its title, border corner, or workspace tab.
    pub fn recording_icon(&self) -> &'static str {
        self.chrome_icon("󰑊", "●")
    }

    /// Workspace tab mark for a workspace another desktop window shows.
    pub fn other_window_icon(&self) -> &'static str {
        self.chrome_icon("󰏌", "↗")
    }

    /// Workbar location / SSH host prefix, including the trailing space.
    pub fn remote_host_icon(&self) -> &'static str {
        self.chrome_icon("󰒍 ", "⌁ ")
    }

    /// Workbar named-session prefix, including the trailing space.
    pub fn named_session_icon(&self) -> &'static str {
        self.chrome_icon("󰛤 ", "∞ ")
    }

    /// Sessions-tab shared-client count prefix, including the trailing space.
    pub fn shared_clients_icon(&self) -> &'static str {
        self.chrome_icon("󰍺 ", "⋈ ")
    }
}

/// Default refresh interval for a `command:` workbar segment that doesn't specify one.
pub const DEFAULT_WORKBAR_COMMAND_INTERVAL_SECS: u64 = 60;

/// A shell command and a contributed segment with the same spelling must poll independently.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WorkbarCommand {
    Shell(String),
    Extension(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExtensionWorkbarSegment {
    pub id: String,
    pub command: String,
    pub interval_secs: u64,
    pub color: Option<BadgeColor>,
    pub env: Vec<(String, String)>,
}

/// One segment of the configurable workbar. `Workspaces` is the workspace tab strip;
/// `Location` identifies the active remote host or retained remote count; `Session` is the live
/// attach-connection badge (invisible until attached to a named session);
/// `Text` is a literal with `{host}`/`{workspace}`/`{layout}`/`{session}` placeholders;
/// `Command` runs a shell command on a timer and shows the first line of its stdout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkbarSegment {
    Title,
    Workspaces,
    Location,
    Session,
    Clock,
    Layout,
    Activity,
    Text(String),
    Command {
        command: WorkbarCommand,
        interval_secs: u64,
    },
}

impl WorkbarSegment {
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if let Some(literal) = value.strip_prefix("text:") {
            return Some(Self::Text(literal.to_string()));
        }
        if let Some(rest) = value.strip_prefix("command:") {
            return Some(Self::parse_command(rest));
        }
        match value.to_ascii_lowercase().as_str() {
            "title" => Some(Self::Title),
            "workspaces" => Some(Self::Workspaces),
            "location" => Some(Self::Location),
            "session" => Some(Self::Session),
            "clock" => Some(Self::Clock),
            "layout" => Some(Self::Layout),
            "activity" => Some(Self::Activity),
            _ => None,
        }
    }

    /// Parses the part of a `command:` segment after the prefix: either `<command>` (default
    /// interval) or `<interval_secs>:<command>` when the part before the first colon is a
    /// plain integer.
    fn parse_command(rest: &str) -> Self {
        if let Some((secs, command)) = rest.split_once(':')
            && let Ok(interval_secs) = secs.trim().parse::<u64>()
        {
            return Self::Command {
                command: WorkbarCommand::Shell(command.to_string()),
                interval_secs: interval_secs.max(1),
            };
        }
        Self::Command {
            command: WorkbarCommand::Shell(rest.to_string()),
            interval_secs: DEFAULT_WORKBAR_COMMAND_INTERVAL_SECS,
        }
    }

    pub fn is_clock(&self) -> bool {
        matches!(self, Self::Clock)
    }
}

/// A workbar badge color chosen by theme role name (not a literal color) so a segment's badge
/// tracks the active theme. Resolved to concrete `(bg, fg)` colors at render time by the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeColor {
    Accent,
    Info,
    Success,
    Warning,
    Error,
    Neutral,
    Panel,
}

/// Per-state theme roles for pane-alert borders and content tints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneAlertColors {
    pub blocked: Option<BadgeColor>,
    pub error: Option<BadgeColor>,
    pub finished: Option<BadgeColor>,
    pub working: Option<BadgeColor>,
    pub idle: Option<BadgeColor>,
}

impl Default for PaneAlertColors {
    fn default() -> Self {
        Self {
            blocked: Some(BadgeColor::Warning),
            error: Some(BadgeColor::Error),
            finished: Some(BadgeColor::Success),
            working: None,
            idle: None,
        }
    }
}

impl BadgeColor {
    /// Accepted role names for the `color` field of a `[workbar]` segment table.
    pub const NAMES: &'static str = "accent, info, success, warning, error, neutral, panel";

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "accent" => Some(Self::Accent),
            "info" => Some(Self::Info),
            "success" => Some(Self::Success),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            "neutral" => Some(Self::Neutral),
            "panel" => Some(Self::Panel),
            _ => None,
        }
    }
}

/// A configured workbar segment with optional badge color and retention-priority overrides.
/// An unset override uses the segment's curated default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbarItem {
    pub segment: WorkbarSegment,
    pub color: Option<BadgeColor>,
    /// Larger values keep this segment visible longer when space is limited.
    pub priority: Option<u8>,
}

impl WorkbarItem {
    /// Effective retention priority for space-limited workbars.
    pub fn retention_priority(&self) -> u8 {
        self.priority.unwrap_or(match self.segment {
            WorkbarSegment::Session => 200,
            WorkbarSegment::Workspaces => 180,
            WorkbarSegment::Activity => 120,
            WorkbarSegment::Layout => 100,
            WorkbarSegment::Location => 80,
            WorkbarSegment::Clock => 60,
            WorkbarSegment::Text(_) | WorkbarSegment::Command { .. } => 50,
            WorkbarSegment::Title => 20,
        })
    }

    fn new(segment: WorkbarSegment) -> Self {
        Self {
            segment,
            color: None,
            priority: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbarConfig {
    pub left: Vec<WorkbarItem>,
    /// Segments pinned to the true center of the workbar.
    pub center: Vec<WorkbarItem>,
    pub right: Vec<WorkbarItem>,
    pub(crate) extension_segments: Vec<ExtensionWorkbarSegment>,
    pub clock_format: String,
    pub alert: WorkbarAlertConfig,
}

/// Workspace tab alerts. The flags say *which* states mark a tab, `mode` whether the mark holds
/// still or breathes, and `paint` what it colors — three independent axes, mirroring `[pane.alert]`
/// colors plus `[pane] alert_border` on the pane side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkbarAlertConfig {
    pub bell: bool,
    pub blocked: bool,
    pub error: bool,
    pub finished: bool,
    pub working: bool,
    pub idle: bool,
    pub mode: AlertMode,
    pub paint: AlertPaint,
}

impl Default for WorkbarAlertConfig {
    fn default() -> Self {
        Self {
            bell: true,
            blocked: true,
            error: true,
            finished: true,
            working: false,
            idle: false,
            mode: AlertMode::Pulse,
            paint: AlertPaint::Background,
        }
    }
}

impl Default for WorkbarConfig {
    fn default() -> Self {
        // Badge + workspace tabs on the left; the session badge sits on the right but stays
        // invisible until an attach connection exists, so local mode looks unchanged.
        Self {
            left: vec![
                WorkbarItem::new(WorkbarSegment::Title),
                WorkbarItem::new(WorkbarSegment::Workspaces),
            ],
            center: Vec::new(),
            right: vec![
                WorkbarItem::new(WorkbarSegment::Location),
                WorkbarItem::new(WorkbarSegment::Session),
            ],
            clock_format: "%H:%M".to_string(),
            alert: WorkbarAlertConfig::default(),
            extension_segments: Vec::new(),
        }
    }
}

impl WorkbarConfig {
    /// Every configured item: left, then center, then right.
    pub fn all_items(&self) -> impl Iterator<Item = &WorkbarItem> {
        self.left
            .iter()
            .chain(self.center.iter())
            .chain(self.right.iter())
    }

    pub fn has_clock(&self) -> bool {
        self.all_items().any(|item| item.segment.is_clock())
    }

    /// Unique `(command, interval_secs)` pairs across all workbar sections, one scheduled run per
    /// distinct shell command or extension id, even when placed more than once.
    pub fn command_specs(&self) -> Vec<(WorkbarCommand, u64)> {
        let mut seen = std::collections::HashSet::new();
        self.all_items()
            .filter_map(|item| match &item.segment {
                WorkbarSegment::Command {
                    command,
                    interval_secs,
                } => Some((command.clone(), *interval_secs)),
                _ => None,
            })
            .filter(|(command, _)| seen.insert(command.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{cap_style_id, cap_style_label, next_cap_style, parse_cap_style};

    #[test]
    fn session_startup_parses_known_values_and_defaults_to_picker() {
        assert_eq!(SessionStartup::default(), SessionStartup::Picker);
        assert_eq!(
            SessionStartup::parse("ephemeral"),
            Some(SessionStartup::Ephemeral)
        );
        assert_eq!(
            SessionStartup::parse("PICKER"),
            Some(SessionStartup::Picker)
        );
        assert_eq!(
            SessionStartup::parse(" picker "),
            Some(SessionStartup::Picker)
        );
        assert_eq!(SessionStartup::parse("last"), Some(SessionStartup::Last));
        assert_eq!(
            SessionStartup::parse("profile"),
            Some(SessionStartup::Profile)
        );
        assert_eq!(SessionStartup::parse("nonsense"), None);
        // Each mode has exactly one spelling: `attach` named a mode that attaches nothing and
        // `default` named the mode that is no longer the default, so both are rejected.
        assert_eq!(SessionStartup::parse("default"), None);
        assert_eq!(SessionStartup::parse("attach"), None);
        assert_eq!(SessionStartup::parse("pick"), None);
        assert_eq!(SessionStartup::parse("choose"), None);
    }

    /// The Settings row steps through this enum and writes `id()` back, so the ring has to be
    /// closed in both directions and every spelling has to parse back to the same mode.
    #[test]
    fn session_startup_cycles_through_every_mode_and_round_trips_its_id() {
        let mut mode = SessionStartup::Picker;
        for _ in 0..SessionStartup::all().len() {
            assert_eq!(SessionStartup::parse(mode.id()), Some(mode));
            assert_eq!(mode.next().prev(), mode);
            mode = mode.next();
        }
        assert_eq!(mode, SessionStartup::Picker, "next() must close the ring");
        assert_eq!(
            SessionStartup::Picker.prev(),
            SessionStartup::Profile,
            "prev() must wrap the other way"
        );
    }

    #[test]
    fn foreground_restore_cycles_both_ways_and_round_trips_its_id() {
        let mut mode = RestoreMode::Never;
        for _ in 0..RestoreMode::all().len() {
            assert_eq!(RestoreMode::parse(mode.as_str()), Some(mode));
            assert_eq!(mode.step_in(false).step_in(true), mode);
            mode = mode.step_in(false);
        }
        assert_eq!(
            mode,
            RestoreMode::Never,
            "forward stepping must close the ring"
        );
        assert_eq!(
            RestoreMode::Never.step_in(true),
            RestoreMode::Auto,
            "reverse stepping must wrap"
        );
        assert_eq!(RestoreMode::parse("AUTO"), Some(RestoreMode::Auto));
        assert_eq!(RestoreMode::parse(" rerun "), None);
    }

    /// Without a default profile there is nothing for `profile` mode to open, so the Settings row
    /// does not offer it. A config that already selected it still has to be steppable out of.
    #[test]
    fn session_startup_offers_profile_mode_only_with_a_default_profile() {
        let with = SessionStartup::choices(true);
        let without = SessionStartup::choices(false);
        assert!(with.contains(&SessionStartup::Profile));
        assert!(!without.contains(&SessionStartup::Profile));
        assert_eq!(without.len(), SessionStartup::all().len() - 1);

        // Ring of three: the last offered mode wraps to the first, skipping `profile` entirely.
        assert_eq!(
            SessionStartup::Last.step_in(&without, false),
            SessionStartup::Picker
        );
        assert_eq!(
            SessionStartup::Picker.step_in(&without, true),
            SessionStartup::Last
        );

        // Stranded on a mode that is no longer offered: both directions move to an offered one.
        assert_eq!(
            SessionStartup::Profile.step_in(&without, false),
            SessionStartup::Picker
        );
        assert_eq!(
            SessionStartup::Profile.step_in(&without, true),
            SessionStartup::Last
        );
    }

    #[test]
    fn user_command_label_describes_run_and_send() {
        let run = UserCommand {
            action: UserCommandAction::run("lazygit".to_string()),
            trigger: crate::config::BindingExpr::parse("ctrl-a g").unwrap(),
            bindings: vec![KeyBinding::from_str("ctrl-a g").unwrap()],
            hint: "ctrl+a g".to_string(),
            label: None,
        };
        assert_eq!(run.label(), "Run: lazygit");

        let send = UserCommand {
            action: UserCommandAction::Send("ls -la\n".to_string()),
            trigger: crate::config::BindingExpr::parse("ctrl-a g").unwrap(),
            bindings: vec![KeyBinding::from_str("ctrl-a g").unwrap()],
            hint: "ctrl+a g".to_string(),
            label: None,
        };
        assert_eq!(send.label(), "Send: ls -la\\n");

        let long = UserCommand {
            action: UserCommandAction::run("x".repeat(60)),
            trigger: crate::config::BindingExpr::parse("ctrl-a g").unwrap(),
            bindings: vec![KeyBinding::from_str("ctrl-a g").unwrap()],
            hint: "ctrl+a g".to_string(),
            label: None,
        };
        let label = long.label();
        assert!(label.starts_with("Run: "));
        assert!(label.ends_with('…'));
        assert!(label.chars().count() < 60);
    }

    #[test]
    fn workbar_defaults_match_documented_values() {
        let workbar = WorkbarConfig::default();
        assert_eq!(
            workbar.left,
            vec![
                WorkbarItem::new(WorkbarSegment::Title),
                WorkbarItem::new(WorkbarSegment::Workspaces),
            ]
        );
        assert!(!workbar.has_clock());
        assert_eq!(workbar.clock_format, "%H:%M");
        assert!(workbar.command_specs().is_empty());
        assert_eq!(
            workbar.right,
            vec![
                WorkbarItem {
                    segment: WorkbarSegment::Location,
                    color: None,
                    priority: None,
                },
                WorkbarItem {
                    segment: WorkbarSegment::Session,
                    color: None,
                    priority: None,
                },
            ]
        );
        assert!(PaneConfig::default().workbar_powerline);
        assert_eq!(PaneConfig::default().resize_debounce_ms, 16);
        assert!(PaneConfig::default().show_titles);
        assert!(PaneConfig::default().detached_titlebar);
        assert_eq!(PaneConfig::default().border_mode, PaneBorderMode::Separate);
        assert_eq!(PaneConfig::default().border_style, PaneBorderStyle::Rounded);
        assert_eq!(
            PaneConfig::default().float_border_style,
            PaneBorderStyle::Double
        );
        assert_eq!(
            PaneConfig::default().scratch_border_style,
            PaneBorderStyle::Double
        );
        assert_eq!(
            PaneConfig::default().fullscreen_border_style,
            PaneBorderStyle::Rounded
        );
        assert_eq!(
            PaneConfig::default().picker_border_style,
            PaneBorderStyle::Rounded
        );
        assert!(PaneConfig::default().picker_tab_background);
        assert_eq!(PaneConfig::default().picker_tab_style, CapStyle::Padded);
        assert_eq!(
            PaneConfig::default().picker_selection_style,
            CapStyle::Padded
        );
        assert!(PaneConfig::default().keep_special_borders);
        assert!(PaneConfig::default().highlight_focused_titlebar);
        assert!(PaneConfig::default().show_agent_names);
        assert_eq!(
            LayoutConfig::default().default,
            crate::layout::model::LayoutKind::Dwindle
        );
    }

    #[test]
    fn pane_title_style_parses_aliases_and_cycles() {
        assert_eq!(parse_cap_style("padded"), Some(CapStyle::Padded));
        assert_eq!(parse_cap_style("Half Block"), Some(CapStyle::Half));
        assert_eq!(parse_cap_style("pill"), Some(CapStyle::Round));
        assert_eq!(parse_cap_style("powerline"), Some(CapStyle::Arrow));
        assert_eq!(parse_cap_style("slant"), Some(CapStyle::Slant));
        assert_eq!(parse_cap_style("trapezoid"), Some(CapStyle::Trapezoid));
        assert_eq!(parse_cap_style("nonsense"), None);
        let custom = CapStyle::Custom {
            left: '◥',
            right: '◣',
        };
        assert_eq!(parse_cap_style(" ◥◣ "), Some(custom));
        assert_eq!(cap_style_label(CapStyle::Padded), "Padded");
        assert_eq!(cap_style_label(custom), "Custom");
        assert_eq!(parse_cap_style(&cap_style_id(custom)), Some(custom));
        assert_eq!(parse_cap_style("【】"), None, "caps must be one cell wide");
        assert_eq!(parse_cap_style("<->"), None);
        assert_eq!(next_cap_style(CapStyle::Trapezoid), CapStyle::Padded);
    }

    #[test]
    fn nerd_icons_default_on_and_force_round_arrow_caps_to_padded() {
        let mut config = Config::default();
        assert!(config.nerd_icons);
        assert_eq!(config.effective_cap_style(CapStyle::Round), CapStyle::Round);
        assert_eq!(config.effective_cap_style(CapStyle::Arrow), CapStyle::Arrow);
        assert_eq!(config.effective_cap_style(CapStyle::Half), CapStyle::Half);
        assert_eq!(config.pane_title_icon(false, false, false), "󰖲");
        assert_eq!(config.pane_title_icon(false, true, false), "󰹙");
        assert_eq!(config.pane_title_icon(false, true, true), "󰐃");
        assert_eq!(config.pane_title_icon(true, false, true), "󰊓");

        config.nerd_icons = false;
        assert_eq!(
            config.effective_cap_style(CapStyle::Round),
            CapStyle::Padded
        );
        assert_eq!(
            config.effective_cap_style(CapStyle::Arrow),
            CapStyle::Padded
        );
        assert_eq!(config.effective_cap_style(CapStyle::Half), CapStyle::Half);
        assert_eq!(config.effective_cap_style(CapStyle::Slant), CapStyle::Slant);
        assert_eq!(
            config.effective_cap_style(CapStyle::Padded),
            CapStyle::Padded
        );
        assert_eq!(config.pane_title_icon(false, false, false), "");
        assert_eq!(config.pane_title_icon(true, true, true), "");
        assert_eq!(config.remote_host_icon(), "⌁ ");
        assert_eq!(config.named_session_icon(), "∞ ");
        assert_eq!(config.shared_clients_icon(), "⋈ ");
        config.nerd_icons = true;
        assert_eq!(config.remote_host_icon(), "󰒍 ");
        assert_eq!(config.named_session_icon(), "󰛤 ");
        assert_eq!(config.shared_clients_icon(), "󰍺 ");
    }

    #[test]
    fn pane_titlebar_modes_parse_and_cycle() {
        assert_eq!(PaneTitlebarMode::parse("bar"), Some(PaneTitlebarMode::Bar));
        assert_eq!(
            PaneTitlebarMode::parse("frame"),
            Some(PaneTitlebarMode::Border)
        );
        assert_eq!(
            PaneTitlebarMode::parse("compact"),
            Some(PaneTitlebarMode::Integrated)
        );
        assert_eq!(
            PaneTitlebarMode::parse("inside"),
            Some(PaneTitlebarMode::Inset)
        );
        assert_eq!(PaneTitlebarMode::parse("off"), None);
        assert_eq!(PaneTitlebarMode::parse("nonsense"), None);
        assert!(PaneTitlebarMode::Bar.takes_outer_row());
        assert!(!PaneTitlebarMode::Integrated.takes_outer_row());
        // The inset strip lives inside the frame, so it never displaces the top border row.
        assert!(!PaneTitlebarMode::Inset.takes_outer_row());
        assert!(PaneTitlebarMode::Bar.fills_strip());
        // Both draw plain text over the pane, so neither has a strip for `title_style` to cap.
        assert!(!PaneTitlebarMode::Border.fills_strip());
        assert!(!PaneTitlebarMode::Inset.fills_strip());
        assert_eq!(PaneTitlebarMode::Integrated.next(), PaneTitlebarMode::Inset);
        assert_eq!(PaneTitlebarMode::Inset.next(), PaneTitlebarMode::Bar);
    }

    #[test]
    fn workbar_segment_parses_builtins_and_text_literals() {
        assert_eq!(WorkbarSegment::parse("clock"), Some(WorkbarSegment::Clock));
        assert_eq!(
            WorkbarSegment::parse("location"),
            Some(WorkbarSegment::Location)
        );
        assert_eq!(
            WorkbarSegment::parse("Workspaces"),
            Some(WorkbarSegment::Workspaces)
        );
        assert_eq!(
            WorkbarSegment::parse("text:hi {host}"),
            Some(WorkbarSegment::Text("hi {host}".to_string()))
        );
        assert_eq!(WorkbarSegment::parse("bogus"), None);
    }

    #[test]
    fn workbar_segment_parses_command_with_and_without_interval() {
        assert_eq!(
            WorkbarSegment::parse("command:uptime -p"),
            Some(WorkbarSegment::Command {
                command: WorkbarCommand::Shell("uptime -p".to_string()),
                interval_secs: DEFAULT_WORKBAR_COMMAND_INTERVAL_SECS,
            })
        );
        assert_eq!(
            WorkbarSegment::parse("command:5:uptime -p"),
            Some(WorkbarSegment::Command {
                command: WorkbarCommand::Shell("uptime -p".to_string()),
                interval_secs: 5,
            })
        );
        // A command containing colons but no valid leading integer keeps the default interval
        // and the whole remainder as the command.
        assert_eq!(
            WorkbarSegment::parse("command:echo 12:34"),
            Some(WorkbarSegment::Command {
                command: WorkbarCommand::Shell("echo 12:34".to_string()),
                interval_secs: DEFAULT_WORKBAR_COMMAND_INTERVAL_SECS,
            })
        );
    }

    #[test]
    fn workbar_config_command_specs_dedups_by_command_string() {
        let mut workbar = WorkbarConfig::default();
        workbar.left.push(WorkbarItem::new(WorkbarSegment::Command {
            command: WorkbarCommand::Shell("uptime -p".to_string()),
            interval_secs: 10,
        }));
        workbar
            .right
            .push(WorkbarItem::new(WorkbarSegment::Command {
                command: WorkbarCommand::Shell("uptime -p".to_string()),
                interval_secs: 30,
            }));
        workbar
            .right
            .push(WorkbarItem::new(WorkbarSegment::Command {
                command: WorkbarCommand::Shell("whoami".to_string()),
                interval_secs: 5,
            }));
        let specs = workbar.command_specs();
        assert_eq!(
            specs,
            vec![
                (WorkbarCommand::Shell("uptime -p".to_string()), 10),
                (WorkbarCommand::Shell("whoami".to_string()), 5),
            ]
        );
    }
}
