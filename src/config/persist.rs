use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::SettingValue;
use super::file::{config_home, config_path, note_config_text};
use super::schema::ProfileEntry;

static CONFIG_EDIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

thread_local! {
    static CONFIG_EDIT_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Exclusive use of the config file within this process, released on drop.
///
/// Re-entrant per thread: while a thread holds one, the saves it makes itself go straight
/// through instead of deadlocking on it. That is what lets a test hold the file across "save
/// through the UI, then read the file back" (see [`crate::test_support::lock_config_file`]).
#[must_use = "the config file is only held while the guard is alive"]
pub struct ConfigEditGuard {
    lock: Option<std::sync::MutexGuard<'static, ()>>,
}

impl Drop for ConfigEditGuard {
    fn drop(&mut self) {
        if self.lock.is_some() {
            CONFIG_EDIT_HELD.with(|held| held.set(false));
        }
    }
}

/// Serializes in-app edits of the config file within this process.
///
/// Every edit reads the file, rewrites its text, and writes it back. Two of those interleaving lose
/// one edit: the second writer never saw the first one's change. The UI saves preferences on one
/// thread, but nothing else makes edits take turns - tests that save settings in parallel do not,
/// and neither would a save that moved off the UI thread. Held from the read to the write.
pub(crate) fn config_edit_lock() -> ConfigEditGuard {
    if CONFIG_EDIT_HELD.with(std::cell::Cell::get) {
        return ConfigEditGuard { lock: None };
    }
    // An edit that panicked left the file either untouched or fully replaced, so the next one can
    // proceed.
    let lock = CONFIG_EDIT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    CONFIG_EDIT_HELD.with(|held| held.set(true));
    ConfigEditGuard { lock: Some(lock) }
}

/// Writes an updated config text, creating the config directory when needed, and records the
/// text as last-seen so the live-reload watcher does not treat our own write as an edit.
fn write_config_text(path: &Path, updated: String) -> std::result::Result<(), String> {
    let updated = format_config_text(&updated);
    toml::from_str::<toml::Value>(&updated).map_err(|error| {
        format!(
            "Refusing to write invalid config {}: {error}",
            path.display()
        )
    })?;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|err| {
            format!(
                "Could not create config directory {}: {err}",
                parent.display()
            )
        })?;
    }
    crate::platform::persist::replace_file(path, updated.as_bytes())
        .map_err(|err| format!("Could not write config {}: {err}", path.display()))?;
    note_config_text(Some(updated));
    Ok(())
}

/// Apply conservative whitespace formatting after every in-app config edit.
///
/// Rozi edits source text instead of serializing the parsed value so comments, table order, and
/// user-chosen value spellings survive. The formatter therefore limits itself to whitespace that
/// has no TOML meaning: trailing spaces, leading/trailing blank lines, repeated blank rows, and
/// exactly one blank line before each table or array-table header (except at the start of the
/// file). Blank lines inside a table stay; nothing is reordered or respelled.
fn format_config_text(text: &str) -> String {
    let mut output = Vec::new();
    let mut blank = false;
    let mut multiline = None;

    for line in text.lines() {
        if multiline.is_some() {
            output.push(line.to_string());
            toml_comment_with_multiline_state(line, &mut multiline);
            continue;
        }

        if open_multiline_string(line).is_some() {
            if blank {
                output.push(String::new());
                blank = false;
            }
            output.push(line.to_string());
            toml_comment_with_multiline_state(line, &mut multiline);
            continue;
        }

        let line = line.trim_end();
        if line.is_empty() {
            if !output.is_empty() {
                blank = true;
            }
            continue;
        }
        let section_gap = table_header_path(line).is_some() && !output.is_empty();
        if section_gap || blank {
            output.push(String::new());
            blank = false;
        }
        output.push(line.to_string());
    }

    let mut formatted = output.join("\n");
    if !formatted.is_empty() {
        formatted.push('\n');
    }
    formatted
}

#[derive(Clone, Copy)]
enum MultilineQuote {
    Basic,
    Literal,
}

impl MultilineQuote {
    fn delimiter(self) -> &'static str {
        match self {
            Self::Basic => "\"\"\"",
            Self::Literal => "'''",
        }
    }
}

/// Return the first multiline delimiter outside a comment or ordinary quoted string.
fn open_multiline_string(line: &str) -> Option<(MultilineQuote, usize)> {
    let bytes = line.as_bytes();
    let mut index = 0;
    let mut quoted = None;
    while index < bytes.len() {
        match (quoted, bytes[index]) {
            (None, b'#') => return None,
            (None, quote @ (b'"' | b'\'')) if bytes[index..].starts_with(&[quote; 3]) => {
                let quote = if quote == b'"' {
                    MultilineQuote::Basic
                } else {
                    MultilineQuote::Literal
                };
                return Some((quote, index));
            }
            (None, quote @ (b'"' | b'\'')) => quoted = Some(quote),
            (Some(b'"'), b'\\') => index += 1,
            (Some(quote), candidate) if quote == candidate => quoted = None,
            _ => {}
        }
        index += 1;
    }
    None
}

/// Byte offset immediately after the first unescaped closing delimiter on this line.
fn multiline_string_close_end(line: &str, quote: MultilineQuote) -> Option<usize> {
    let delimiter = quote.delimiter();
    let mut offset = 0;
    while let Some(relative) = line[offset..].find(delimiter) {
        let index = offset + relative;
        if matches!(quote, MultilineQuote::Literal)
            || line[..index]
                .bytes()
                .rev()
                .take_while(|byte| *byte == b'\\')
                .count()
                % 2
                == 0
        {
            let quote = delimiter.as_bytes()[0];
            let run = line[index..]
                .bytes()
                .take_while(|candidate| *candidate == quote)
                .count()
                .min(5);
            return Some(index + run);
        }
        offset = index + delimiter.len();
    }
    None
}

pub fn persist_theme_name(name: &str) -> std::result::Result<PathBuf, String> {
    persist_theme_key("name", name)
}

pub fn persist_theme_key(key: &str, value: &str) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };

    let updated = upsert_theme_key(&text, key, value);
    write_config_text(&path, updated)?;
    Ok(path)
}

fn upsert_theme_key(text: &str, key: &str, value: &str) -> String {
    let mut output = String::new();
    let mut in_theme = false;
    let mut saw_theme = false;
    let mut wrote_key = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(section) = table_header_path(trimmed) {
            if in_theme && !wrote_key {
                output.push_str(&format!("{key} = \"{value}\"\n"));
                wrote_key = true;
            }
            in_theme = section.len() == 1 && section[0] == "theme";
            saw_theme |= in_theme;
        }

        if in_theme
            && trimmed
                .split_once('=')
                .is_some_and(|(existing, _)| existing.trim() == key)
        {
            if !wrote_key {
                output.push_str(&format!("{key} = \"{value}\"\n"));
                wrote_key = true;
            }
            continue;
        }

        if in_theme && !wrote_key && trimmed.is_empty() {
            output.push_str(&format!("{key} = \"{value}\"\n"));
            wrote_key = true;
        }

        output.push_str(line);
        output.push('\n');
    }

    if in_theme && !wrote_key {
        output.push_str(&format!("{key} = \"{value}\"\n"));
    } else if !saw_theme {
        if !output.is_empty() && !output.ends_with("\n\n") {
            output.push('\n');
        }
        output.push_str("[theme]\n");
        output.push_str(&format!("{key} = \"{value}\"\n"));
    }

    output
}

pub fn persist_pane_flag(key: &str, value: bool) -> std::result::Result<PathBuf, String> {
    persist_bool("pane", key, value)
}

/// Persist a top-level bool such as `nerd_icons`. TOML root keys must sit before any table, so
/// this writes (or replaces) the assignment in the file prefix rather than inventing a section.
pub fn persist_top_level_flag(key: &str, value: bool) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    write_config_text(
        &path,
        upsert_top_level_value(&text, key, if value { "true" } else { "false" }),
    )?;
    Ok(path)
}

/// Persist the compact CSS-style vertical/horizontal pane padding form.
pub fn persist_pane_padding(
    vertical: u16,
    horizontal: u16,
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    let updated = upsert_pane_padding(&text, vertical, horizontal);
    write_config_text(&path, updated)?;
    Ok(path)
}

/// Serialize the Appearance editor's explicit vertical/horizontal form. Kept separate from I/O
/// so all accepted source forms are covered by a deterministic persistence test.
fn upsert_pane_padding(text: &str, vertical: u16, horizontal: u16) -> String {
    upsert_value_in_section(
        text,
        "pane",
        "padding",
        &format!("[{vertical}, {horizontal}]"),
    )
}

pub fn persist_animation_flag(key: &str, value: bool) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };

    let updated = upsert_bool_in_section(&text, "animations", key, value);
    write_config_text(&path, updated)?;
    Ok(path)
}

/// Save the resolved pair before removing the legacy shared style, preserving the other action.
pub fn persist_pane_animation_styles(
    open: &str,
    close: &str,
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    let updated = pane_animation_styles_text(&text, open, close);
    write_config_text(&path, updated)?;
    Ok(path)
}

fn pane_animation_styles_text(text: &str, open: &str, close: &str) -> String {
    let text = upsert_value_in_section(text, "animations", "pane_open_style", &toml_string(open));
    let text =
        upsert_value_in_section(&text, "animations", "pane_close_style", &toml_string(close));
    remove_value_in_section(&text, "animations", "pane_style")
}

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

/// The current config document, or an empty one when none exists yet.
pub fn read_config_text() -> std::result::Result<String, String> {
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(format!("Could not read config {}: {err}", path.display())),
    }
}

/// Apply a keybinding edit to config source text. Validation and the eventual write run this same
/// transform, so what was checked is what gets saved.
///
/// Override entries are written from their source expressions. `None` removes an entry so the
/// command follows its defaults again. `clear_*` drops the matching `[input]` key so the
/// compiled-in Prefix or Mod applies. Inline `[keys]` commands are keyed by a trigger rather than
/// a stable command id and are intentionally outside this API.
pub fn apply_keymap_edit(text: &str, edit: &super::KeymapEdit) -> String {
    let mut text = text.to_string();
    for (id, spec) in &edit.overrides {
        text = match spec {
            Some(spec) => upsert_value_in_section(&text, "keys", id, &spec.toml_value()),
            None => remove_value_in_section(&text, "keys", id),
        };
    }
    if edit.clear_prefix {
        text = remove_value_in_section(&text, "input", "prefix");
    } else if let Some(prefix) = &edit.prefix {
        let value = toml_string(&prefix.to_source());
        text = upsert_value_in_section(&text, "input", "prefix", &value);
    }
    if edit.clear_modifier {
        text = remove_value_in_section(&text, "input", "modifier");
    } else if let Some(modifier) = edit.modifier {
        let value = toml_string(modifier.token());
        text = upsert_value_in_section(&text, "input", "modifier", &value);
    }
    if edit.clear_modifier_shortcuts {
        text = remove_value_in_section(&text, "input", "modifier_shortcuts");
    } else if let Some(enabled) = edit.modifier_shortcuts {
        text = upsert_bool_in_section(&text, "input", "modifier_shortcuts", enabled);
    }
    text
}

/// Persist a keybinding edit with one validated config write.
pub fn persist_keymap_edit(edit: &super::KeymapEdit) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = apply_keymap_edit(&read_config_text()?, edit);
    write_config_text(&path, text)?;
    Ok(path)
}

fn toml_key_name(key: &str) -> String {
    if key
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        key.to_string()
    } else {
        toml_string(key)
    }
}

pub fn persist_session_flag(key: &str, value: bool) -> std::result::Result<PathBuf, String> {
    persist_bool("session", key, value)
}

/// Set a boolean `key` in `[section]`, which may be dotted.
pub fn persist_section_flag(
    section: &str,
    key: &str,
    value: bool,
) -> std::result::Result<PathBuf, String> {
    persist_bool(section, key, value)
}

/// Set a string `key` in `[section]`, which may be dotted.
pub fn persist_section_string(
    section: &str,
    key: &str,
    value: &str,
) -> std::result::Result<PathBuf, String> {
    persist_section_values(section, &[(key, &toml_string(value))])
}

fn persist_bool(section: &str, key: &str, value: bool) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    write_config_text(&path, upsert_bool_in_section(&text, section, key, value))?;
    Ok(path)
}

/// Update several keys of one section in a single read-modify-write.
///
/// A composite Settings row can change two `[pane]` keys at once. Writing them with separate
/// saves can leave the file half-updated when the second write fails.
pub fn persist_section_values(
    section: &str,
    values: &[(&str, &str)],
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    write_config_text(&path, apply_section_values(&text, section, values))?;
    Ok(path)
}

fn apply_section_values(text: &str, section: &str, values: &[(&str, &str)]) -> String {
    values
        .iter()
        .fold(text.to_string(), |text, (key, line_value)| {
            upsert_value_in_section(&text, section, key, line_value)
        })
}

/// Set or clear `[remote] identity` in `config.toml`, preserving surrounding comments and sections.
pub fn persist_remote_identity(identity: Option<&str>) -> std::result::Result<PathBuf, String> {
    apply_remote_identity_edit(identity, None)
}

/// Set or clear `[remote] identity` under `config_edit_lock` only when the current on-disk
/// identity still matches `expected_original` (and any new identity does not collide with an
/// existing peer on disk).
pub(crate) fn persist_remote_identity_checked(
    identity: Option<&str>,
    expected_original: Option<&str>,
) -> std::result::Result<PathBuf, String> {
    apply_remote_identity_edit(identity, Some(expected_original))
}

fn apply_remote_identity_edit(
    identity: Option<&str>,
    expected_original: Option<Option<&str>>,
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(Some(expected)) = expected_original {
                return Err(format!(
                    "Local peer identity `{expected}` changed or was cleared in config.toml; refresh and try again"
                ));
            }
            if identity.is_none() {
                return Ok(path);
            }
            String::new()
        }
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    toml::from_str::<toml::Value>(&text).map_err(|err| format!("Config is invalid: {err}"))?;
    if let Some(expected) = expected_original {
        let current = super::load_config_candidate(&text, super::InputFrontend::Terminal)
            .config
            .remote;
        if current.identity.as_deref() != expected {
            return Err(
                "Local peer identity changed or was cleared in config.toml; refresh and try again"
                    .to_string(),
            );
        }
        if let Some(new_id) = identity
            && current.peers.contains_key(new_id)
        {
            return Err(format!(
                "`{new_id}` is already configured as a remote peer; choose this machine's own name"
            ));
        }
    }
    let updated = match identity {
        Some(value) => upsert_remote_identity_text(&text, value),
        None => remove_toml_path(&text, &["remote", "identity"]),
    };
    verify_remote_config_update(&updated, &path, |raw, remote| {
        match identity {
            Some(expected) => {
                if toml_value_at(raw, &["remote", "identity"]).and_then(toml::Value::as_str)
                    != Some(expected)
                    || remote.identity.as_deref() != Some(expected)
                {
                    return Err(format!(
                        "Could not persist remote identity `{expected}` in {}",
                        path.display()
                    ));
                }
            }
            None => {
                if toml_value_at(raw, &["remote", "identity"]).is_some()
                    || remote.identity.is_some()
                {
                    return Err(format!(
                        "Could not clear remote identity from {}",
                        path.display()
                    ));
                }
            }
        }
        Ok(())
    })?;
    write_config_text(&path, updated)?;
    Ok(path)
}

/// Precondition checked under `config_edit_lock` before writing a peer edit from the UI.
#[derive(Clone, Copy)]
pub(crate) enum RemotePeerExpectation<'a> {
    /// Adding a new peer: refuse if the target peer ID already exists on disk.
    Absent,
    /// Editing, toggling, or renaming an existing peer: refuse if the original entry changed or
    /// was removed on disk since the UI opened or loaded it.
    Matches(&'a str, &'a super::RemotePeerConfig),
}

/// Insert or update `[remote.peers.<id>]` (`remote` and `bridge`) in `config.toml`.
pub fn persist_remote_peer(
    id: &str,
    peer: &super::RemotePeerConfig,
) -> std::result::Result<PathBuf, String> {
    apply_remote_peer_edit(None, id, peer, None)
}

/// Atomically rename `old_id` to `new_id` and update its (`remote`, `bridge`) fields in `config.toml`.
pub fn rename_remote_peer(
    old_id: &str,
    new_id: &str,
    peer: &super::RemotePeerConfig,
) -> std::result::Result<PathBuf, String> {
    apply_remote_peer_edit(Some(old_id), new_id, peer, None)
}

/// Insert, update, or rename a peer under `config_edit_lock` only when `expected` still holds on
/// disk, preventing a stale dialog or toggle from restoring a removed or modified trust entry.
pub(crate) fn persist_remote_peer_checked(
    old_id: Option<&str>,
    new_id: &str,
    peer: &super::RemotePeerConfig,
    expected: RemotePeerExpectation<'_>,
) -> std::result::Result<PathBuf, String> {
    apply_remote_peer_edit(old_id, new_id, peer, Some(expected))
}

fn apply_remote_peer_edit(
    old_id: Option<&str>,
    new_id: &str,
    peer: &super::RemotePeerConfig,
    expected: Option<RemotePeerExpectation<'_>>,
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    let raw =
        toml::from_str::<toml::Value>(&text).map_err(|err| format!("Config is invalid: {err}"))?;
    if let Some(expectation) = expected {
        let current = super::load_config_candidate(&text, super::InputFrontend::Terminal)
            .config
            .remote;
        match expectation {
            RemotePeerExpectation::Absent => {
                if current.peers.contains_key(new_id)
                    || toml_value_at(&raw, &["remote", "peers", new_id]).is_some()
                {
                    return Err(format!("Peer `{new_id}` already exists in config.toml"));
                }
            }
            RemotePeerExpectation::Matches(orig_id, orig_peer) => {
                if current.peers.get(orig_id) != Some(orig_peer) {
                    return Err(format!(
                        "Peer `{orig_id}` changed or was removed in config.toml; refresh and try again"
                    ));
                }
                if orig_id != new_id
                    && (current.peers.contains_key(new_id)
                        || toml_value_at(&raw, &["remote", "peers", new_id]).is_some())
                {
                    return Err(format!("Peer `{new_id}` already exists in config.toml"));
                }
            }
        }
    }
    let base = match old_id.filter(|old| *old != new_id) {
        Some(old_id) => remove_toml_path(&text, &["remote", "peers", old_id]),
        None => text,
    };
    let updated = upsert_remote_peer_text(&base, new_id, peer);
    verify_remote_config_update(&updated, &path, |raw, remote| {
        if let Some(old_id) = old_id.filter(|old| *old != new_id)
            && (toml_value_at(raw, &["remote", "peers", old_id]).is_some()
                || remote.peers.contains_key(old_id))
        {
            return Err(format!(
                "Could not remove previous peer `{old_id}` from {}",
                path.display()
            ));
        }
        if remote.peers.get(new_id) != Some(peer) {
            return Err(format!(
                "Could not persist remote peer `{new_id}` in {}",
                path.display()
            ));
        }
        Ok(())
    })?;
    write_config_text(&path, updated)?;
    Ok(path)
}

/// Remove `[remote.peers.<id>]` from `config.toml`, preserving all other sections and comments.
pub fn remove_remote_peer(id: &str) -> std::result::Result<PathBuf, String> {
    apply_remove_remote_peer(id, None)
}

/// Remove `[remote.peers.<id>]` under `config_edit_lock` only when it still matches
/// `expected_peer` on disk, preventing an armed deletion from deleting a concurrently modified peer.
pub(crate) fn remove_remote_peer_checked(
    id: &str,
    expected_peer: &super::RemotePeerConfig,
) -> std::result::Result<PathBuf, String> {
    apply_remove_remote_peer(id, Some(expected_peer))
}

fn apply_remove_remote_peer(
    id: &str,
    expected_peer: Option<&super::RemotePeerConfig>,
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if expected_peer.is_some() {
                return Err(format!("Peer `{id}` was already removed from config.toml"));
            }
            return Ok(path);
        }
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    toml::from_str::<toml::Value>(&text).map_err(|err| format!("Config is invalid: {err}"))?;
    if let Some(expected) = expected_peer {
        let current = super::load_config_candidate(&text, super::InputFrontend::Terminal)
            .config
            .remote;
        if current.peers.get(id) != Some(expected) {
            return Err(format!(
                "Peer `{id}` changed or was removed in config.toml; refresh and try again"
            ));
        }
    }
    let target = ["remote", "peers", id];
    let updated = remove_toml_path(&text, &target);
    verify_remote_config_update(&updated, &path, |raw, remote| {
        if toml_value_at(raw, &target).is_some() || remote.peers.contains_key(id) {
            return Err(format!(
                "Could not remove remote peer `{id}` from {}",
                path.display()
            ));
        }
        Ok(())
    })?;
    write_config_text(&path, updated)?;
    Ok(path)
}

fn verify_remote_config_update(
    updated: &str,
    path: &Path,
    check: impl FnOnce(&toml::Value, &super::RemoteConfig) -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    let formatted = format_config_text(updated);
    let raw = toml::from_str::<toml::Value>(&formatted)
        .map_err(|err| format!("Refusing to write invalid config {}: {err}", path.display()))?;
    let loaded = super::load_config_candidate(&formatted, super::InputFrontend::Terminal);
    check(&raw, &loaded.config.remote)
}

fn toml_value_at<'a>(mut value: &'a toml::Value, path: &[&str]) -> Option<&'a toml::Value> {
    for segment in path {
        value = value.as_table()?.get(*segment)?;
    }
    Some(value)
}

pub(crate) fn validate_launcher_label(label: &str) -> Result<(), String> {
    if super::menus::clean_label(label).as_deref() != Some(label) {
        return Err("Use 1–60 printable characters".into());
    }
    Ok(())
}

pub(crate) fn persist_custom_launcher(
    original: Option<&super::CustomAgentLaunch>,
    replacement: Option<&super::CustomAgentLaunch>,
) -> Result<(), String> {
    let _edit = config_edit_lock();
    let text = read_config_text()?;
    let updated = edit_custom_launcher(&text, original, replacement)?;
    write_config_text(&config_path(), updated)
}

/// Keep comments and sibling commands intact, whether custom is an inline array or a series
/// of [[agent_launch.custom]] tables. A label identifies the entry even after a manual reorder.
fn edit_custom_launcher(
    text: &str,
    original: Option<&super::CustomAgentLaunch>,
    replacement: Option<&super::CustomAgentLaunch>,
) -> Result<String, String> {
    use toml::Spanned;

    #[derive(serde::Deserialize)]
    struct Entry {
        label: Spanned<String>,
        command: Spanned<String>,
    }
    #[derive(Default, serde::Deserialize)]
    struct Launch {
        custom: Option<Spanned<Vec<Spanned<Entry>>>>,
    }
    #[derive(serde::Deserialize)]
    struct Document {
        #[serde(default)]
        agent_launch: Launch,
    }

    if let Some(new) = replacement {
        validate_launcher_label(&new.label)?;
        if new.command.trim().is_empty() || new.command.contains(char::is_control) {
            return Err("Enter a single-line shell command".into());
        }
    }
    let doc: Document = toml::from_str(text).map_err(|error| format!("Invalid config: {error}"))?;
    let custom = doc.agent_launch.custom;
    let entries = custom
        .as_ref()
        .map(|a| a.get_ref().as_slice())
        .unwrap_or_default();
    let mut updated = text.to_string();
    let mut expected = toml::from_str::<toml::Value>(text).map_err(|e| e.to_string())?;
    let old_name = original.map(|old| old.label.as_str());
    let mut found = None;
    for (index, entry) in entries.iter().enumerate() {
        let name = super::menus::clean_label(entry.get_ref().label.get_ref());
        if old_name.is_some() && name.as_deref() == old_name {
            if found.replace((index, entry.get_ref())).is_some() {
                return Err("Launcher duplicated. Check your config.".into());
            }
        } else if replacement.is_some_and(|new| name.as_deref() == Some(&new.label)) {
            return Err("A launcher with that name already exists".into());
        }
    }
    if let Some(original) = original {
        let Some((index, entry)) = found else {
            return Err("Launcher removed. Reopen the picker.".into());
        };
        if entry.command.get_ref().trim() != original.command {
            return Err("Launcher changed. Reopen the picker.".into());
        }
        let Some(new) = replacement else {
            // Inline entries span the whole {...}. A [[...]] entry spans its header only.
            let span = entries[index].span();
            let array = expected["agent_launch"]["custom"].as_array_mut().unwrap();
            array.remove(index);
            if text[span.clone()].starts_with('{') {
                // A comma before the last item is a legal trailing comma after deletion.
                // Remove the following comma when present, preserving comments between rows.
                let mut tail = &text[span.end..];
                while let Some(comment) = tail.trim_start().strip_prefix('#') {
                    tail = comment.split_once('\n').map_or("", |(_, rest)| rest);
                }
                let tail = tail.trim_start();
                if tail.starts_with(',') {
                    updated.remove(text.len() - tail.len());
                }
                updated.replace_range(span, "");
            } else {
                let end = entry.label.span().end.max(entry.command.span().end);
                updated.replace_range(span.start..end, "");
                if array.is_empty() {
                    expected["agent_launch"]
                        .as_table_mut()
                        .unwrap()
                        .remove("custom");
                    // Without an explicit [agent_launch] header, the empty parent disappears.
                    if expected["agent_launch"].as_table().unwrap().is_empty()
                        && !has_table_header(text, &["agent_launch"])
                    {
                        expected.as_table_mut().unwrap().remove("agent_launch");
                    }
                }
            }
            return checked_launcher_edit(updated, expected);
        };
        let (label, command) = (new.label.as_str(), new.command.as_str());
        // Replace the later value first so the earlier byte range stays valid in either order.
        let mut changes = [
            ("label", entry.label.span(), original.label.as_str(), label),
            (
                "command",
                entry.command.span(),
                original.command.as_str(),
                command,
            ),
        ];
        changes.sort_by_key(|(_, span, _, _)| std::cmp::Reverse(span.start));
        for (key, span, old, new) in changes {
            if old != new {
                updated.replace_range(span, &toml_string(new));
                expected["agent_launch"]["custom"][index][key] = new.into();
            }
        }
    } else {
        let new = replacement.ok_or("No launcher to add")?;
        let (label, command) = (new.label.as_str(), new.command.as_str());
        if entries.len() >= super::agent_launch::MAX_CUSTOM {
            return Err("Too many custom launchers".into());
        }
        let entry = toml::Value::Table(toml::Table::from_iter([
            ("label".into(), toml::Value::String(label.into())),
            ("command".into(), toml::Value::String(command.into())),
        ]));
        let target = ["agent_launch", "custom"];
        let mut array = toml_value_at(&expected, &target)
            .cloned()
            .unwrap_or(toml::Value::Array(vec![]));
        array
            .as_array_mut()
            .ok_or("Expected an array of launchers")?
            .push(entry.clone());
        set_nested_table_entry(&mut expected, &target.map(String::from), array.clone());
        if let Some(span) = custom.as_ref().map(Spanned::span)
            && text[span.clone()].starts_with('[')
            && !text[span.clone()].starts_with("[[")
        {
            // Insert before a trailing comma or comment, leaving it on the last row.
            let value = format_toml_inline_value(&entry);
            if let Some(last) = entries.last() {
                updated.insert_str(last.span().end, &format!(", {value}"));
            } else {
                updated.insert_str(span.start + 1, &value);
            }
        } else if let Some(inline) = upsert_inline_toml_path(text, &target, &array, false) {
            updated = inline;
        } else {
            updated.push_str(&format!(
                "\n[[agent_launch.custom]]\nlabel = {}\ncommand = {}\n",
                toml_string(label),
                toml_string(command)
            ));
        }
    }
    checked_launcher_edit(updated, expected)
}

fn checked_launcher_edit(updated: String, expected: toml::Value) -> Result<String, String> {
    let after: toml::Value = toml::from_str(&format_config_text(&updated))
        .map_err(|error| format!("Cannot save launcher: {error}"))?;
    if after != expected {
        return Err("Cannot save the launcher without changing other settings".into());
    }
    Ok(updated)
}

/// Save one direct launcher's arguments. A manual edit made while the prompt was open wins.
/// Clearing the field removes the override, including in an inline or dotted table.
pub(crate) fn persist_agent_launch_args(
    id: &str,
    expected: &[String],
    args: &[String],
) -> Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = read_config_text()?;
    let updated = edit_launch_args(&text, id, expected, args)?;
    write_config_text(&path, updated)?;
    Ok(path)
}

fn edit_launch_args(
    text: &str,
    id: &str,
    expected: &[String],
    args: &[String],
) -> Result<String, String> {
    if args.iter().any(|arg| arg.contains('\0')) {
        return Err("Arguments cannot contain NUL characters".into());
    }
    let target = ["agent_launch", "args", id];
    let mut before =
        toml::from_str::<toml::Value>(text).map_err(|e| format!("Invalid config: {e}"))?;
    let array = |args: &[String]| {
        toml::Value::Array(args.iter().cloned().map(toml::Value::String).collect())
    };
    let current = toml_value_at(&before, &target);
    if current.map_or(!expected.is_empty(), |value| *value != array(expected)) {
        return Err(format!(
            "Launch arguments for `{id}` changed. Reopen the menu to edit them."
        ));
    }
    let value = array(args);
    let updated = if args.is_empty() {
        remove_toml_path(text, &target)
    } else if let Some(updated) = upsert_inline_toml_path(text, &target, &value, false) {
        updated
    } else {
        let line = format_toml_inline_value(&value);
        // TOML forbids adding a [table] header for a table defined by dotted keys.
        if toml_value_at(&before, &target[..2]).is_some() && !has_table_header(text, &target[..2]) {
            let key = format!("args.{}", toml_key_name(id));
            if has_table_header(text, &target[..1]) {
                write_table_assignment(text, &target[..1], None, &key, &line)
            } else {
                upsert_top_level_value(text, &format!("agent_launch.{key}"), &line)
            }
        } else {
            upsert_value_in_path(text, &target[..2], id, &line)
        }
    };
    // Compare the entire document with the edited key normalized on both sides. A removal
    // can leave an empty table header in one representation and no parent at all in another.
    let mut after = toml::from_str::<toml::Value>(&format_config_text(&updated))
        .map_err(|e| format!("Cannot save launch arguments: {e}"))?;
    let keys = target.map(String::from);
    if toml_value_at(&after, &target) != (!args.is_empty()).then_some(&value)
        || !set_nested_table_entry(&mut before, &keys, value.clone())
        || !set_nested_table_entry(&mut after, &keys, value)
        || before != after
    {
        return Err("Cannot update launch arguments without changing other settings".into());
    }
    Ok(updated)
}

pub fn persist_pane_string(key: &str, value: &str) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };

    let updated = upsert_value_in_section(&text, "pane", key, &format!("\"{value}\""));
    write_config_text(&path, updated)?;
    Ok(path)
}

pub fn persist_session_string(key: &str, value: &str) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };

    let updated = upsert_value_in_section(&text, "session", key, &format!("\"{value}\""));
    write_config_text(&path, updated)?;
    Ok(path)
}

/// Persist a `[workbar.alert]` string key. The nested section is upserted like any other, so a
/// config that has never mentioned workbar alerts gains the header on first use.
pub fn persist_workbar_alert_string(
    key: &str,
    value: &str,
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };

    let updated = upsert_value_in_section(&text, "workbar.alert", key, &format!("\"{value}\""));
    write_config_text(&path, updated)?;
    Ok(path)
}

pub fn persist_layout_default(
    kind: crate::layout::model::LayoutKind,
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    let updated =
        upsert_value_in_section(&text, "layout", "default", &format!("\"{}\"", kind.label()));
    write_config_text(&path, updated)?;
    Ok(path)
}

/// Save layout without rewriting tab definitions or unrelated settings.
pub fn persist_sidebar_layout(
    layout: &super::schema::SidebarDockLayout,
    startup: bool,
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let mut text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    // A malformed manual edit must never be overwritten by a preference save.
    toml::from_str::<toml::Value>(&text).map_err(|err| format!("Config is invalid: {err}"))?;
    text = remove_layout_sections(&text);
    let value = toml::Value::try_from(layout)
        .map_err(|err| err.to_string())?
        .to_string();
    text = upsert_value_in_section(&text, "sidebar", "layout", &value);
    text = upsert_value_in_section(&text, "sidebar", "startup", &startup.to_string());
    write_config_text(&path, text)?;
    Ok(path)
}

fn remove_layout_sections(text: &str) -> String {
    let mut skip = false;
    let mut multiline = None;
    let mut output = String::new();
    for line in text.lines() {
        if multiline.is_none()
            && let Some(path) = table_header_path(line)
        {
            skip = path.starts_with(&["sidebar".into(), "layout".into()]);
        }
        let _ = toml_comment_with_multiline_state(line, &mut multiline);
        if !skip {
            output.push_str(line);
            output.push('\n');
        }
    }
    output
}

pub fn persist_sidebar_flag(key: &str, value: bool) -> std::result::Result<PathBuf, String> {
    persist_bool("sidebar", key, value)
}

pub fn persist_sidebar_string(key: &str, value: &str) -> std::result::Result<PathBuf, String> {
    persist_sidebar_value(key, &format!("\"{value}\""))
}

fn persist_sidebar_value(key: &str, value: &str) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    let updated = upsert_value_in_section(&text, "sidebar", key, value);
    write_config_text(&path, updated)?;
    Ok(path)
}

pub fn persist_extensions_disabled(ids: &[String]) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    let updated = upsert_extensions_disabled(&text, ids);
    write_config_text(&path, updated)?;
    Ok(path)
}

fn upsert_extensions_disabled(text: &str, ids: &[String]) -> String {
    if ids.is_empty() {
        return remove_value_in_section(text, "extensions", "disabled");
    }
    let value = ids
        .iter()
        .map(|id| toml::Value::String(id.clone()).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    upsert_value_in_section(text, "extensions", "disabled", &format!("[{value}]"))
}

/// Set one setting in the table its owner keeps settings in, or remove it with `None` so it falls
/// back to its default. Every other line of the file is kept as written.
pub fn persist_setting(
    owner: &super::SettingsOwner,
    key: &str,
    value: Option<&SettingValue>,
) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };
    // A malformed manual edit must never be overwritten by a preference save.
    toml::from_str::<toml::Value>(&text).map_err(|err| format!("Config is invalid: {err}"))?;
    write_config_text(&path, apply_setting_edit(&text, owner, key, value))?;
    Ok(path)
}

fn apply_setting_edit(
    text: &str,
    owner: &super::SettingsOwner,
    key: &str,
    value: Option<&SettingValue>,
) -> String {
    let section = owner.table_path().join(".");
    match value {
        Some(value) => upsert_value_in_section(text, &section, key, &value.to_toml()),
        None => remove_value_in_section(text, &section, key),
    }
}

fn upsert_bool_in_section(text: &str, section: &str, key: &str, value: bool) -> String {
    upsert_value_in_section(text, section, key, if value { "true" } else { "false" })
}

/// Insert or replace a root-level `key = <line_value>` assignment. Root keys belong before the
/// first table header; a key already sitting under a table is left alone and a new root copy is
/// written in the prefix instead.
fn upsert_top_level_value(text: &str, key: &str, line_value: &str) -> String {
    let assignment = format!("{key} = {line_value}");
    let mut output = String::new();
    let mut wrote_key = false;
    let mut in_table = false;
    let mut lines = text.lines().peekable();

    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if table_header_path(trimmed).is_some() {
            if !wrote_key {
                output.push_str(&assignment);
                output.push('\n');
                if !output.ends_with("\n\n") {
                    output.push('\n');
                }
                wrote_key = true;
            }
            in_table = true;
        }

        if !in_table
            && let Some((candidate, old_value)) = trimmed.split_once('=')
            && candidate.trim() == key
        {
            if !wrote_key {
                output.push_str(&assignment_with_comment(
                    &assignment,
                    toml_line_comment(old_value),
                ));
                output.push('\n');
                wrote_key = true;
            }
            for comment in consume_toml_value(old_value.trim(), &mut lines) {
                output.push_str(&comment);
                output.push('\n');
            }
            continue;
        }

        output.push_str(line);
        output.push('\n');
    }

    if !wrote_key {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        if !output.is_empty() && !output.ends_with("\n\n") {
            output.push('\n');
        }
        output.push_str(&assignment);
        output.push('\n');
    }

    output
}

/// Insert or replace `key = <line_value>` inside `[section]`, creating the section at the end
/// of the file when it does not exist yet. `line_value` is written verbatim (already quoted for
/// strings, bare for bools/numbers). Replacing a multiline TOML value consumes its complete source
/// assignment rather than leaving continuation lines behind.
fn upsert_value_in_section(text: &str, section: &str, key: &str, line_value: &str) -> String {
    let segments: Vec<&str> = section.split('.').collect();
    upsert_value_in_path(text, &segments, key, line_value)
}

/// Insert or replace `key = <line_value>` inside the table addressed by exact path `target`
/// (quoting any segment that contains `.` or other TOML-special characters).
fn upsert_value_in_path(text: &str, target: &[&str], key: &str, line_value: &str) -> String {
    write_table_assignment(text, target, Some(key), &toml_key_name(key), line_value)
}

/// When adding a missing dotted key, only insert the new assignment. A quoted key
/// containing a literal dot can exist beside it.
fn write_table_assignment(
    text: &str,
    target: &[&str],
    replace: Option<&str>,
    key_source: &str,
    line_value: &str,
) -> String {
    let section_header = format!(
        "[{}]",
        target
            .iter()
            .map(|segment| toml_key_name(segment))
            .collect::<Vec<_>>()
            .join(".")
    );
    let target = target
        .iter()
        .map(|segment| (*segment).to_string())
        .collect::<Vec<_>>();
    let mut output = String::new();
    let mut in_section = false;
    let mut saw_section = false;
    let mut wrote_key = false;
    let mut lines = text.lines().peekable();
    let mut multiline = None;

    while let Some(line) = lines.next() {
        if multiline.is_some() {
            output.push_str(line);
            output.push('\n');
            let _ = toml_comment_with_multiline_state(line, &mut multiline);
            continue;
        }
        let trimmed = line.trim();
        if let Some(current) = table_header_path(trimmed) {
            if !saw_section && current.starts_with(&target) && current.len() > target.len() {
                if !output.is_empty() && !output.ends_with("\n\n") {
                    output.push('\n');
                }
                output.push_str(&section_header);
                output.push('\n');
                output.push_str(&format!("{key_source} = {line_value}\n\n"));
                saw_section = true;
                wrote_key = true;
            }
            if in_section && !wrote_key {
                // Keep the new key with the section body. A trailing blank before the next table
                // is a separator, not a hole to append into; writing after it glues the next
                // `[section]` onto the new assignment.
                trim_trailing_blank_lines(&mut output);
                output.push_str(&format!("{key_source} = {line_value}\n"));
                wrote_key = true;
            }
            in_section = current == target;
            saw_section |= in_section;
        }

        if in_section
            && let Some((candidate, old_value)) = trimmed.split_once('=')
            && replace.is_some()
            && assignment_key(candidate) == replace
        {
            if !wrote_key {
                let assignment = format!("{key_source} = {line_value}");
                output.push_str(&assignment_with_comment(
                    &assignment,
                    toml_line_comment(old_value),
                ));
                output.push('\n');
                wrote_key = true;
            }
            for comment in consume_toml_value(old_value.trim(), &mut lines) {
                output.push_str(&comment);
                output.push('\n');
            }
            continue;
        }

        let _ = toml_comment_with_multiline_state(line, &mut multiline);
        output.push_str(line);
        output.push('\n');
    }

    if in_section && !wrote_key {
        trim_trailing_blank_lines(&mut output);
        output.push_str(&format!("{key_source} = {line_value}\n"));
    } else if !saw_section {
        if !output.is_empty() && !output.ends_with("\n\n") {
            output.push('\n');
        }
        output.push_str(&section_header);
        output.push('\n');
        output.push_str(&format!("{key_source} = {line_value}\n"));
    }

    output
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TableHeaderKind {
    Table(Vec<String>),
    ArrayOfTables,
}

fn table_header_kind(trimmed: &str) -> Option<TableHeaderKind> {
    if !trimmed.starts_with('[') {
        return None;
    }
    let path = table_header_path(trimmed)?;
    if trimmed.starts_with("[[") {
        Some(TableHeaderKind::ArrayOfTables)
    } else {
        Some(TableHeaderKind::Table(path))
    }
}

/// Split a trimmed single-line TOML assignment `key = rhs` outside quotes and comments.
fn split_toml_assignment(trimmed: &str) -> Option<(&str, &str)> {
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut index = 0;
    let mut quoted = None;
    while index < bytes.len() {
        match (quoted, bytes[index]) {
            (None, b'#') => return None,
            (None, b'=') => {
                let key = trimmed[..index].trim_end();
                let rhs = &trimmed[index + 1..];
                return (!key.is_empty()).then_some((key, rhs));
            }
            (None, quote @ (b'"' | b'\'')) => quoted = Some(quote),
            (Some(b'"'), b'\\') => index += 1,
            (Some(quote), candidate) if quote == candidate => quoted = None,
            _ => {}
        }
        index += 1;
    }
    None
}

/// Parse any valid TOML key (bare, quoted, or dotted) into its path segments.
fn parse_toml_key_path(key_part: &str) -> Option<Vec<String>> {
    let parsed = toml::from_str::<toml::Table>(&format!("{key_part} = true")).ok()?;
    let mut path = Vec::new();
    let mut cursor = parsed;
    loop {
        if cursor.len() != 1 {
            return None;
        }
        let (key, value) = cursor.into_iter().next()?;
        path.push(key);
        match value {
            toml::Value::Boolean(true) => return Some(path),
            toml::Value::Table(inner) => cursor = inner,
            _ => return None,
        }
    }
}

fn format_toml_key_path(segments: &[String]) -> String {
    segments
        .iter()
        .map(|segment| toml_key_name(segment))
        .collect::<Vec<_>>()
        .join(".")
}

fn format_toml_inline_value(value: &toml::Value) -> String {
    match value {
        toml::Value::Table(map) => {
            if map.is_empty() {
                "{}".to_string()
            } else {
                let entries = map
                    .iter()
                    .map(|(k, v)| format!("{} = {}", toml_key_name(k), format_toml_inline_value(v)))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{{ {entries} }}")
            }
        }
        toml::Value::Array(items) => {
            let formatted = items
                .iter()
                .map(format_toml_inline_value)
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{formatted}]")
        }
        toml::Value::String(s) => toml_string(s),
        _ => value.to_string(),
    }
}

/// Collect a complete RHS TOML value across continuation lines, returning consumed extra lines,
/// raw RHS text, and any trailing inline comment on the closing line.
fn collect_toml_value<'a>(
    first_rhs: &str,
    lines: &mut std::iter::Peekable<std::str::Lines<'a>>,
) -> (Vec<&'a str>, String, Option<String>) {
    let mut extra_lines = Vec::new();
    let mut raw = first_rhs.trim_start().to_string();
    let mut multiline = None;
    let mut last_comment =
        toml_comment_with_multiline_state(first_rhs, &mut multiline).map(str::to_string);
    while toml::from_str::<toml::Table>(&format!("__v = {raw}")).is_err() {
        let Some(next) = lines.next() else {
            break;
        };
        extra_lines.push(next);
        raw.push('\n');
        raw.push_str(next);
        last_comment = toml_comment_with_multiline_state(next, &mut multiline).map(str::to_string);
    }
    (extra_lines, raw, last_comment)
}

fn remove_nested_table_entry(value: &mut toml::Value, rel_path: &[String]) -> bool {
    if rel_path.is_empty() {
        return false;
    }
    let Some(table) = value.as_table_mut() else {
        return false;
    };
    if rel_path.len() == 1 {
        return table.remove(&rel_path[0]).is_some();
    }
    let Some(child) = table.get_mut(&rel_path[0]) else {
        return false;
    };
    let removed = remove_nested_table_entry(child, &rel_path[1..]);
    if removed && child.as_table().is_some_and(toml::map::Map::is_empty) {
        table.remove(&rel_path[0]);
    }
    removed
}

fn set_nested_table_entry(
    value: &mut toml::Value,
    rel_path: &[String],
    new_val: toml::Value,
) -> bool {
    if rel_path.is_empty() {
        *value = new_val;
        return true;
    }
    let Some(table) = value.as_table_mut() else {
        return false;
    };
    if rel_path.len() == 1 {
        table.insert(rel_path[0].clone(), new_val);
        return true;
    }
    let entry = table
        .entry(rel_path[0].clone())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    if !entry.is_table() {
        return false;
    }
    set_nested_table_entry(entry, &rel_path[1..], new_val)
}

fn peer_toml_value(peer: &super::RemotePeerConfig) -> toml::Value {
    let mut table = toml::map::Map::new();
    table.insert("remote".into(), toml::Value::String(peer.remote.clone()));
    table.insert("bridge".into(), toml::Value::Boolean(peer.bridge));
    toml::Value::Table(table)
}

/// Remove `target` from `text` regardless of whether it was declared as a `[table]`, dotted key,
/// or inline table entry, preserving comments and unrelated keys.
fn remove_toml_path(text: &str, target: &[&str]) -> String {
    let target: Vec<String> = target
        .iter()
        .map(|segment| (*segment).to_string())
        .collect();
    let mut output = String::new();
    let mut current_section: Option<Vec<String>> = Some(Vec::new());
    let mut skipping_section = false;
    let mut multiline = None;
    let mut lines = text.lines().peekable();

    while let Some(line) = lines.next() {
        if multiline.is_some() {
            let _ = toml_comment_with_multiline_state(line, &mut multiline);
            if !skipping_section {
                output.push_str(line);
                output.push('\n');
            }
            continue;
        }
        let trimmed = line.trim();
        if let Some(kind) = table_header_kind(trimmed) {
            match kind {
                TableHeaderKind::ArrayOfTables => {
                    current_section = None;
                    skipping_section = false;
                }
                TableHeaderKind::Table(path) => {
                    current_section = Some(path.clone());
                    skipping_section = path == target || path.starts_with(&target);
                    if skipping_section {
                        continue;
                    }
                }
            }
        }
        if skipping_section {
            let _ = toml_comment_with_multiline_state(line, &mut multiline);
            continue;
        }
        if let Some(section) = current_section.as_ref()
            && let Some((key_part, rhs)) = split_toml_assignment(trimmed)
            && let Some(rel_path) = parse_toml_key_path(key_part)
        {
            let full_path: Vec<String> = section.iter().chain(rel_path.iter()).cloned().collect();
            if full_path == target || full_path.starts_with(&target) {
                if let Some(comment) = toml_line_comment(rhs) {
                    output.push_str(comment);
                    output.push('\n');
                }
                for comment in consume_toml_value(rhs.trim(), &mut lines) {
                    output.push_str(&comment);
                    output.push('\n');
                }
                continue;
            }
            if target.starts_with(&full_path) {
                let indent_len = line.len() - line.trim_start().len();
                let indent = &line[..indent_len];
                let (extra_lines, raw, trailing_comment) = collect_toml_value(rhs, &mut lines);
                if let Ok(mut wrapper) = toml::from_str::<toml::Table>(&format!("__v = {raw}"))
                    && let Some(mut val) = wrapper.remove("__v")
                    && remove_nested_table_entry(&mut val, &target[full_path.len()..])
                {
                    if val.as_table().is_some_and(toml::map::Map::is_empty) {
                        if let Some(comment) = trailing_comment {
                            output.push_str(indent);
                            output.push_str(&comment);
                            output.push('\n');
                        }
                    } else {
                        let assignment =
                            format!("{indent}{key_part} = {}", format_toml_inline_value(&val));
                        output.push_str(&assignment_with_comment(
                            &assignment,
                            trailing_comment.as_deref(),
                        ));
                        output.push('\n');
                    }
                    continue;
                }
                output.push_str(line);
                output.push('\n');
                for extra in extra_lines {
                    output.push_str(extra);
                    output.push('\n');
                }
                continue;
            }
        }
        let _ = toml_comment_with_multiline_state(line, &mut multiline);
        output.push_str(line);
        output.push('\n');
    }
    output
}

fn upsert_inline_toml_path(
    text: &str,
    target: &[&str],
    new_val: &toml::Value,
    preserve_extra_keys: bool,
) -> Option<String> {
    let target: Vec<String> = target
        .iter()
        .map(|segment| (*segment).to_string())
        .collect();
    let mut output = String::new();
    let mut current_section: Option<Vec<String>> = Some(Vec::new());
    let mut multiline = None;
    let mut lines = text.lines().peekable();
    let mut updated = false;

    while let Some(line) = lines.next() {
        if multiline.is_some() {
            let _ = toml_comment_with_multiline_state(line, &mut multiline);
            output.push_str(line);
            output.push('\n');
            continue;
        }
        let trimmed = line.trim();
        if let Some(kind) = table_header_kind(trimmed) {
            current_section = match kind {
                TableHeaderKind::ArrayOfTables => None,
                TableHeaderKind::Table(path) => Some(path),
            };
        } else if !updated
            && let Some(section) = current_section.as_ref()
            && let Some((key_part, rhs)) = split_toml_assignment(trimmed)
            && let Some(rel_path) = parse_toml_key_path(key_part)
        {
            let full_path: Vec<String> = section.iter().chain(rel_path.iter()).cloned().collect();
            if full_path == target || target.starts_with(&full_path) {
                let indent_len = line.len() - line.trim_start().len();
                let indent = &line[..indent_len];
                let (extra_lines, raw, trailing_comment) = collect_toml_value(rhs, &mut lines);
                if let Ok(mut wrapper) = toml::from_str::<toml::Table>(&format!("__v = {raw}"))
                    && let Some(mut val) = wrapper.remove("__v")
                {
                    let rel_tail = &target[full_path.len()..];
                    let merged = if rel_tail.is_empty() && preserve_extra_keys {
                        if let (Some(existing), Some(incoming)) =
                            (val.as_table_mut(), new_val.as_table())
                        {
                            for (k, v) in incoming {
                                existing.insert(k.clone(), v.clone());
                            }
                            true
                        } else {
                            val = new_val.clone();
                            true
                        }
                    } else {
                        set_nested_table_entry(&mut val, rel_tail, new_val.clone())
                    };
                    if merged {
                        let assignment =
                            format!("{indent}{key_part} = {}", format_toml_inline_value(&val));
                        output.push_str(&assignment_with_comment(
                            &assignment,
                            trailing_comment.as_deref(),
                        ));
                        output.push('\n');
                        updated = true;
                        continue;
                    }
                }
                output.push_str(line);
                output.push('\n');
                for extra in extra_lines {
                    output.push_str(extra);
                    output.push('\n');
                }
                continue;
            }
        }
        let _ = toml_comment_with_multiline_state(line, &mut multiline);
        output.push_str(line);
        output.push('\n');
    }

    updated.then_some(output)
}

fn has_table_header(text: &str, target: &[&str]) -> bool {
    let target: Vec<String> = target
        .iter()
        .map(|segment| (*segment).to_string())
        .collect();
    let mut multiline = None;
    for line in text.lines() {
        if multiline.is_some() {
            let _ = toml_comment_with_multiline_state(line, &mut multiline);
            continue;
        }
        if let Some(TableHeaderKind::Table(path)) = table_header_kind(line.trim())
            && path == target
        {
            return true;
        }
        let _ = toml_comment_with_multiline_state(line, &mut multiline);
    }
    false
}

fn has_root_dotted_prefix(text: &str, prefix: &str) -> bool {
    let mut multiline = None;
    for line in text.lines() {
        if multiline.is_some() {
            let _ = toml_comment_with_multiline_state(line, &mut multiline);
            continue;
        }
        let trimmed = line.trim();
        if table_header_kind(trimmed).is_some() {
            break;
        }
        if let Some((key_part, _)) = split_toml_assignment(trimmed)
            && let Some(rel_path) = parse_toml_key_path(key_part)
            && rel_path.first().map(String::as_str) == Some(prefix)
        {
            return true;
        }
        let _ = toml_comment_with_multiline_state(line, &mut multiline);
    }
    false
}

fn upsert_remote_identity_text(text: &str, value: &str) -> String {
    let quoted = toml_string(value);
    if has_table_header(text, &["remote"]) {
        return upsert_value_in_path(text, &["remote"], "identity", &quoted);
    }
    if let Some(updated) = upsert_inline_toml_path(
        text,
        &["remote", "identity"],
        &toml::Value::String(value.to_string()),
        false,
    ) {
        return updated;
    }
    if has_root_dotted_prefix(text, "remote") {
        return upsert_top_level_value(text, "remote.identity", &quoted);
    }
    upsert_value_in_path(text, &["remote"], "identity", &quoted)
}

fn upsert_dotted_peer_fields(
    text: &str,
    id: &str,
    peer: &super::RemotePeerConfig,
) -> Option<String> {
    let target = ["remote", "peers", id];
    let target_vec: Vec<String> = target.iter().map(|s| (*s).to_string()).collect();
    let mut output = String::new();
    let mut current_section: Option<Vec<String>> = Some(Vec::new());
    let mut multiline = None;
    let mut lines = text.lines().peekable();
    let mut matched_prefix: Option<(String, String)> = None;
    let mut wrote_remote = false;
    let mut wrote_bridge = false;
    let bridge_str = if peer.bridge { "true" } else { "false" };
    let remote_str = toml_string(&peer.remote);

    while let Some(line) = lines.next() {
        if multiline.is_some() {
            let _ = toml_comment_with_multiline_state(line, &mut multiline);
            output.push_str(line);
            output.push('\n');
            continue;
        }
        let trimmed = line.trim();
        if let Some(kind) = table_header_kind(trimmed) {
            if let Some((indent, prefix)) = matched_prefix.take() {
                if !wrote_remote {
                    output.push_str(&format!("{indent}{prefix}.remote = {remote_str}\n"));
                    wrote_remote = true;
                }
                if !wrote_bridge {
                    output.push_str(&format!("{indent}{prefix}.bridge = {bridge_str}\n"));
                    wrote_bridge = true;
                }
            }
            current_section = match kind {
                TableHeaderKind::ArrayOfTables => None,
                TableHeaderKind::Table(path) => Some(path),
            };
        } else if let Some(section) = current_section.as_ref()
            && let Some((key_part, rhs)) = split_toml_assignment(trimmed)
            && let Some(rel_path) = parse_toml_key_path(key_part)
        {
            let full_path: Vec<String> = section.iter().chain(rel_path.iter()).cloned().collect();
            if full_path.len() == target_vec.len() + 1
                && full_path.starts_with(&target_vec)
                && matches!(
                    full_path.last().map(String::as_str),
                    Some("remote" | "bridge")
                )
                && rel_path.len() >= 2
            {
                let indent_len = line.len() - line.trim_start().len();
                let indent = line[..indent_len].to_string();
                let prefix = format_toml_key_path(&rel_path[..rel_path.len() - 1]);
                let field = rel_path.last().unwrap().as_str();
                matched_prefix.get_or_insert((indent.clone(), prefix));
                let val_str = if field == "remote" {
                    wrote_remote = true;
                    &remote_str
                } else {
                    wrote_bridge = true;
                    bridge_str
                };
                let assignment = format!("{indent}{key_part} = {val_str}");
                output.push_str(&assignment_with_comment(
                    &assignment,
                    toml_line_comment(rhs),
                ));
                output.push('\n');
                for comment in consume_toml_value(rhs.trim(), &mut lines) {
                    output.push_str(&comment);
                    output.push('\n');
                }
                continue;
            }
        }
        let _ = toml_comment_with_multiline_state(line, &mut multiline);
        output.push_str(line);
        output.push('\n');
    }

    if let Some((indent, prefix)) = matched_prefix.take() {
        if !wrote_remote {
            output.push_str(&format!("{indent}{prefix}.remote = {remote_str}\n"));
            wrote_remote = true;
        }
        if !wrote_bridge {
            output.push_str(&format!("{indent}{prefix}.bridge = {bridge_str}\n"));
            wrote_bridge = true;
        }
    }

    (wrote_remote || wrote_bridge).then_some(output)
}

fn upsert_remote_peer_text(text: &str, id: &str, peer: &super::RemotePeerConfig) -> String {
    let target = ["remote", "peers", id];
    if has_table_header(text, &target) {
        let updated = upsert_value_in_path(text, &target, "remote", &toml_string(&peer.remote));
        return upsert_value_in_path(
            &updated,
            &target,
            "bridge",
            if peer.bridge { "true" } else { "false" },
        );
    }
    if let Some(updated) = upsert_dotted_peer_fields(text, id, peer) {
        return updated;
    }
    if let Some(updated) = upsert_inline_toml_path(text, &target, &peer_toml_value(peer), true) {
        return updated;
    }
    let updated = upsert_value_in_path(text, &target, "remote", &toml_string(&peer.remote));
    let updated = upsert_value_in_path(
        &updated,
        &target,
        "bridge",
        if peer.bridge { "true" } else { "false" },
    );
    if toml::from_str::<toml::Value>(&updated).is_ok() {
        updated
    } else {
        let key = format!("remote.peers.{}", toml_key_name(id));
        let val = format_toml_inline_value(&peer_toml_value(peer));
        upsert_top_level_value(text, &key, &val)
    }
}

fn trim_trailing_blank_lines(output: &mut String) {
    while output.ends_with("\n\n") {
        output.pop();
    }
}

fn remove_value_in_section(text: &str, section: &str, key: &str) -> String {
    let target = section.split('.').map(str::to_string).collect::<Vec<_>>();
    let mut output = String::new();
    let mut in_section = false;
    let mut lines = text.lines().peekable();
    let mut multiline = None;

    while let Some(line) = lines.next() {
        if multiline.is_some() {
            output.push_str(line);
            output.push('\n');
            let _ = toml_comment_with_multiline_state(line, &mut multiline);
            continue;
        }
        let trimmed = line.trim();
        if let Some(current) = table_header_path(trimmed) {
            in_section = current == target;
        }

        if in_section
            && let Some((candidate, old_value)) = trimmed.split_once('=')
            && assignment_key(candidate) == Some(key)
        {
            if let Some(comment) = toml_line_comment(old_value) {
                output.push_str(comment);
                output.push('\n');
            }
            for comment in consume_toml_value(old_value.trim(), &mut lines) {
                output.push_str(&comment);
                output.push('\n');
            }
            continue;
        }

        let _ = toml_comment_with_multiline_state(line, &mut multiline);
        output.push_str(line);
        output.push('\n');
    }

    output
}

fn assignment_with_comment(assignment: &str, comment: Option<&str>) -> String {
    match comment {
        Some(comment) => format!("{assignment} {comment}"),
        None => assignment.to_string(),
    }
}

fn toml_line_comment(source: &str) -> Option<&str> {
    toml_comment_with_multiline_state(source, &mut None)
}

fn toml_comment_with_multiline_state<'a>(
    source: &'a str,
    multiline: &mut Option<MultilineQuote>,
) -> Option<&'a str> {
    if let Some(quote) = *multiline {
        let end = multiline_string_close_end(source, quote)?;
        *multiline = None;
        return toml_comment_with_multiline_state(&source[end..], multiline);
    }
    let Some((quote, opening)) = open_multiline_string(source) else {
        return toml_inline_comment(source);
    };
    let content = opening + quote.delimiter().len();
    match multiline_string_close_end(&source[content..], quote) {
        Some(relative_end) => {
            toml_comment_with_multiline_state(&source[content + relative_end..], multiline)
        }
        None => {
            *multiline = Some(quote);
            None
        }
    }
}

/// Find a TOML comment outside an ordinary quoted string.
fn toml_inline_comment(source: &str) -> Option<&str> {
    let bytes = source.as_bytes();
    let mut index = 0;
    let mut quoted = None;
    while index < bytes.len() {
        match (quoted, bytes[index]) {
            (None, b'#') => return Some(source[index..].trim_end()),
            (None, quote @ (b'"' | b'\'')) => quoted = Some(quote),
            (Some(b'"'), b'\\') => index += 1,
            (Some(quote), candidate) if quote == candidate => quoted = None,
            _ => {}
        }
        index += 1;
    }
    None
}

fn assignment_key(source: &str) -> Option<&str> {
    let source = source.trim();
    if source
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return Some(source);
    }
    let quote = source.chars().next()?;
    if !matches!(quote, '"' | '\'') || !source.ends_with(quote) {
        return None;
    }
    let parsed = toml::from_str::<toml::Table>(&format!("{source} = true")).ok()?;
    let (key, _) = parsed.into_iter().next()?;
    // Quoted ids written by this module contain no escapes today. Returning a borrowed value keeps
    // the common path allocation-free; escaped hand-written ids simply do not match an action id.
    source
        .strip_prefix(quote)?
        .strip_suffix(quote)
        .filter(|candidate| *candidate == key)
}

fn table_header_path(line: &str) -> Option<Vec<String>> {
    const PROBE: &str = "__rozi_persist_section_probe__";

    if !line.trim_start().starts_with('[') {
        return None;
    }
    let parsed = toml::from_str::<toml::Value>(&format!("{line}\n{PROBE} = true")).ok()?;
    find_table_probe(&parsed, PROBE, &mut Vec::new())
}

fn find_table_probe(
    value: &toml::Value,
    probe: &str,
    path: &mut Vec<String>,
) -> Option<Vec<String>> {
    match value {
        toml::Value::Table(table) => {
            if table.contains_key(probe) {
                return Some(path.clone());
            }
            for (key, child) in table {
                path.push(key.clone());
                if let Some(found) = find_table_probe(child, probe, path) {
                    return Some(found);
                }
                path.pop();
            }
            None
        }
        toml::Value::Array(values) => values
            .iter()
            .find_map(|value| find_table_probe(value, probe, path)),
        _ => None,
    }
}

fn consume_toml_value<'a>(
    first_line: &str,
    lines: &mut std::iter::Peekable<std::str::Lines<'a>>,
) -> Vec<String> {
    let mut assignment = format!("value = {first_line}");
    let mut consumed_continuation = false;
    let mut comments = Vec::new();
    let mut multiline = None;
    toml_comment_with_multiline_state(first_line, &mut multiline);
    while toml::from_str::<toml::Value>(&assignment).is_err() {
        let Some(line) = lines.next() else {
            break;
        };
        consumed_continuation = true;
        if let Some(comment) = toml_comment_with_multiline_state(line, &mut multiline) {
            comments.push(comment.to_string());
        }
        assignment.push('\n');
        assignment.push_str(line);
    }

    // Older rozi builds replaced only the first line of a multiline array, producing a complete
    // inline assignment followed by the orphaned old array rows. Recognize that tail as an array
    // body and consume it too, allowing the next preference write to repair affected configs.
    let starts_orphaned_array = lines.peek().is_some_and(|line| {
        line.len() != line.trim_start().len() && line.trim_start().starts_with('[')
    });
    if !consumed_continuation && starts_orphaned_array {
        let probe = lines.clone();
        let mut orphaned = String::from("value = [");
        for (index, line) in probe.enumerate() {
            orphaned.push('\n');
            orphaned.push_str(line);
            if toml::from_str::<toml::Value>(&orphaned).is_ok() {
                for _ in 0..=index {
                    if let Some(line) = lines.next()
                        && let Some(comment) =
                            toml_comment_with_multiline_state(line, &mut multiline)
                    {
                        comments.push(comment.to_string());
                    }
                }
                break;
            }
        }
    }
    comments
}

#[cfg(test)]
mod padding_persistence_tests {
    use super::*;

    #[test]
    fn pane_padding_upsert_replaces_every_source_form_and_creates_pane_section() {
        for source in [
            "[pane]\npadding = 2\n",
            "[pane]\npadding = [1, 2]\n",
            "[pane]\npadding = [1, 2, 3, 4]\n",
        ] {
            assert_eq!(
                upsert_pane_padding(source, 3, 4),
                "[pane]\npadding = [3, 4]\n"
            );
        }
        assert_eq!(
            upsert_pane_padding("[theme]\nname = \"dark\"\n", 3, 4),
            "[theme]\nname = \"dark\"\n\n[pane]\npadding = [3, 4]\n"
        );
    }
}

#[cfg(test)]
mod sidebar_persistence_tests {
    use super::*;

    #[test]
    fn panel_layout_replaces_the_complete_multiline_value() {
        let source = "[sidebar]\npanels = [\n [\"panes\"],\n [\"sessions\"],\n]\nsplit_ratio = 0.62\n[workbar]\nright = [\"session\"]\n";
        let updated = upsert_value_in_section(
            source,
            "sidebar",
            "panels",
            r#"[["activity"], ["sessions"]]"#,
        );
        assert_eq!(updated.matches("panels =").count(), 1, "{updated}");
        let parsed: toml::Value = toml::from_str(&updated).unwrap();
        assert_eq!(parsed["sidebar"]["panels"][0][0].as_str(), Some("activity"));
        assert_eq!(parsed["sidebar"]["split_ratio"].as_float(), Some(0.62));
        assert_eq!(parsed["workbar"]["right"][0].as_str(), Some("session"));
    }

    #[test]
    fn panel_layout_repairs_an_orphaned_multiline_array_tail() {
        let source = r#"[sidebar]
panels = [["agents", "panes", "files", "git"], ["dev", "branches", "sessions"]]
  ["agents", "panes", "files", "git"],
  ["sessions", "dev", "branches"],
]
split_ratio = 0.62
"#;
        let updated = upsert_value_in_section(
            source,
            "sidebar",
            "panels",
            r#"[["agents", "files"], ["panes", "sessions", "dev", "branches"]]"#,
        );

        let parsed: toml::Value = toml::from_str(&updated).expect("corrupt config is repaired");
        assert_eq!(updated.matches("panels =").count(), 1, "{updated}");
        assert_eq!(parsed["sidebar"]["panels"][0][1].as_str(), Some("files"));
        assert_eq!(parsed["sidebar"]["panels"][1][3].as_str(), Some("branches"));
        assert_eq!(parsed["sidebar"]["split_ratio"].as_float(), Some(0.62));
    }
}

pub fn profiles_dir() -> PathBuf {
    config_home().join("profiles")
}

pub fn profile_path_for_name(name: &str) -> PathBuf {
    profiles_dir().join(format!("{name}.toml"))
}

pub fn list_profiles() -> Vec<ProfileEntry> {
    list_profiles_in(&profiles_dir())
}

/// The listing itself: `*.toml` stems, sorted, from one directory.
fn list_profiles_in(dir: &Path) -> Vec<ProfileEntry> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut entries = read_dir
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "toml"))
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_stem()?.to_string_lossy().into_owned();
            Some(ProfileEntry { name, path })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    entries
}

pub fn persist_default_profile(name: &str) -> std::result::Result<PathBuf, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };

    let updated = upsert_default_profile(&text, name);
    write_config_text(&path, updated)?;
    Ok(path)
}

pub fn delete_profile_file(path: &Path) -> std::result::Result<(), String> {
    match fs::metadata(path) {
        Ok(meta) if !meta.is_file() => {
            return Err(format!("Not a profile file: {}", path.display()));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(format!(
                "Could not inspect profile {}: {err}",
                path.display()
            ));
        }
        Ok(_) => {}
    }

    fs::remove_file(path)
        .map_err(|err| format!("Could not delete profile {}: {err}", path.display()))
}

pub fn clear_default_profile(name: &str) -> std::result::Result<Option<PathBuf>, String> {
    let _edit = config_edit_lock();
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("Could not read config {}: {err}", path.display())),
    };

    let updated = remove_default_profile(&text, name);
    if updated == text {
        return Ok(None);
    }

    write_config_text(&path, updated)?;
    Ok(Some(path))
}

/// The key of a `key = value` line, if it is one.
fn toml_key(line: &str) -> Option<&str> {
    line.split_once('=').map(|(key, _)| key.trim())
}

/// The unquoted string value of a `key = value` line, accepting either TOML quote style and
/// tolerating a trailing comment on a bare value.
fn toml_string_value(line: &str) -> Option<String> {
    let value = line.split_once('=')?.1.trim();
    match value.chars().next() {
        Some(quote @ ('"' | '\'')) => {
            let rest = &value[quote.len_utf8()..];
            let end = rest.find(quote)?;
            Some(rest[..end].to_string())
        }
        _ => Some(value.split('#').next()?.trim().to_string()),
    }
}

fn remove_default_profile(text: &str, name: &str) -> String {
    let mut output = String::new();
    let mut in_profile = false;

    for line in text.lines() {
        let trimmed = line.trim();
        let section_starts = trimmed.starts_with('[') && trimmed.ends_with(']');
        if section_starts {
            in_profile = trimmed == "[profile]";
        }

        // Match the parsed key and value, not one rendered spelling: a hand-written `default='dev'`
        // has to clear too, or the picker reports the default gone while the file puts it back on
        // the next launch. The value still has to match, so clearing `dev` leaves another default.
        if in_profile
            && toml_key(trimmed) == Some("default")
            && toml_string_value(trimmed).as_deref() == Some(name)
        {
            continue;
        }

        output.push_str(line);
        output.push('\n');
    }

    output
}

fn upsert_default_profile(text: &str, name: &str) -> String {
    let mut output = String::new();
    let mut in_profile = false;
    let mut saw_profile = false;
    let mut wrote_default = false;

    for line in text.lines() {
        let trimmed = line.trim();
        let section_starts = trimmed.starts_with('[') && trimmed.ends_with(']');
        if section_starts {
            if in_profile && !wrote_default {
                output.push_str(&format!("default = \"{name}\"\n"));
                wrote_default = true;
            }
            in_profile = trimmed == "[profile]";
            saw_profile |= in_profile;
        }

        // Rewrite any existing `default` in place, whatever its spelling, and drop later duplicates.
        // Only that key is touched: every other line in `[profile]` is the user's and is preserved.
        if in_profile && toml_key(trimmed) == Some("default") {
            if !wrote_default {
                output.push_str(&format!("default = \"{name}\"\n"));
                wrote_default = true;
            }
            continue;
        }

        output.push_str(line);
        output.push('\n');
    }

    if in_profile && !wrote_default {
        output.push_str(&format!("default = \"{name}\"\n"));
    } else if !saw_profile {
        if !output.is_empty() && !output.ends_with("\n\n") {
            output.push('\n');
        }
        output.push_str("[profile]\n");
        output.push_str(&format!("default = \"{name}\"\n"));
    }

    output
}

#[cfg(test)]
mod tests {
    #[test]
    fn custom_launcher_edits_keep_comments_and_refuse_stale_commands() {
        let edit = |text: &str,
                    label: &str,
                    original: Option<&crate::config::CustomAgentLaunch>,
                    command: &str| {
            super::edit_custom_launcher(
                text,
                original,
                Some(&crate::config::CustomAgentLaunch {
                    label: label.into(),
                    command: command.into(),
                }),
            )
        };
        for original in [
            "# keep\n",
            "agent_launch = { agents = ['codex'] } # keep\n",
            "[agent_launch]\ncustom = [] # keep\n",
            "agent_launch.custom = [{label='Old',command='old'}] # keep\n",
            "[agent_launch]\ncustom = [\n {label='Old',command='old'}, # keep\n]\n",
            "[[agent_launch.custom]]\nlabel = 'Old'\ncommand = 'old' # keep\n[theme]\nname = 'nord'\n",
        ] {
            let cmd = r#"claude --model opus "/review""#;
            let added = edit(original, "Review", None, cmd).unwrap();
            assert!(edit(&added, "Review", None, "duplicate").is_err());
            let review = |command: &str| crate::config::CustomAgentLaunch {
                label: "Review".into(),
                command: command.into(),
            };
            assert!(edit(&added, "Renamed", Some(&review("stale")), "changed").is_err());
            assert!(super::edit_custom_launcher(&added, Some(&review("stale")), None).is_err());
            let removed = super::edit_custom_launcher(&added, Some(&review(cmd)), None).unwrap();
            assert!(removed.contains("# keep"));
            assert!(!removed.contains("Review"));
            let second = edit(&added, "Other", None, "codex").unwrap();
            assert!(edit(&second, "Other", Some(&review(cmd)), "changed").is_err());
            let removed = super::edit_custom_launcher(&second, Some(&review(cmd)), None).unwrap();
            assert!(removed.contains("Other"));
            assert!(removed.contains("# keep"));
            assert!(!removed.contains("Review"));
            let edited = edit(&second, "Deep review", Some(&review(cmd)), "echo '$HOME'").unwrap();
            assert!(edited.contains("# keep"));
            let doc: toml::Value = toml::from_str(&edited).unwrap();
            let entries = doc["agent_launch"]["custom"].as_array().unwrap();
            assert_eq!(
                entries[entries.len() - 2]["command"].as_str(),
                Some("echo '$HOME'")
            );
            assert_eq!(
                entries[entries.len() - 2]["label"].as_str(),
                Some("Deep review")
            );
            assert_eq!(entries.last().unwrap()["label"].as_str(), Some("Other"));
        }
    }

    #[test]
    fn launcher_edits_preserve_sibling_args_and_reject_stale_saves() {
        let id = "tool.agent";
        let target = ["agent_launch", "args", id];
        let first = ["--model".into(), "one".into()];
        let second = ["--model".into(), "a b".into(), "".into()];
        for original in [
            "[agent_launch.args]\ncodex = ['--quiet'] # keep\n",
            "[agent_launch]\nargs.codex = ['--quiet'] # keep\n",
            "agent_launch.args.codex = ['--quiet'] # keep\n[theme]\nname = 'nord'\n",
            "[agent_launch]\nargs = { codex = ['--quiet'] } # keep\n",
            "agent_launch = { args = { codex = ['--quiet'] } } # keep\n",
        ] {
            let added = super::edit_launch_args(original, id, &[], &first).unwrap();
            let updated = super::edit_launch_args(&added, id, &first, &second).unwrap();
            let doc: toml::Value = toml::from_str(&updated).unwrap();
            assert_eq!(doc["agent_launch"]["args"][id][1].as_str(), Some("a b"));
            assert!(super::edit_launch_args(&updated, id, &first, &[]).is_err());
            let removed = super::edit_launch_args(&updated, id, &second, &[]).unwrap();
            let doc: toml::Value = toml::from_str(&removed).unwrap();
            assert!(super::toml_value_at(&doc, &target).is_none());
            assert_eq!(
                doc["agent_launch"]["args"]["codex"][0].as_str(),
                Some("--quiet")
            );
            assert!(removed.contains("# keep"));
        }
    }

    #[test]
    fn pane_animation_migration_preserves_other_settings_and_comments() {
        let source = "# personal config\n[animations]\npane_style = \"portal\" # legacy comment\ngeometry_ms = 330\n[theme]\nname = \"nord\"\n";
        let migrated = super::pane_animation_styles_text(source, "slide", "portal");
        let parsed: toml::Value = toml::from_str(&migrated).unwrap();
        assert!(parsed["animations"].get("pane_style").is_none());
        assert_eq!(
            parsed["animations"]["pane_open_style"].as_str(),
            Some("slide")
        );
        assert_eq!(
            parsed["animations"]["pane_close_style"].as_str(),
            Some("portal")
        );
        assert_eq!(parsed["animations"]["geometry_ms"].as_integer(), Some(330));
        assert_eq!(parsed["theme"]["name"].as_str(), Some("nord"));
        assert!(migrated.contains("# personal config"));
    }

    use super::*;

    #[test]
    fn list_profiles_reads_sorted_toml_stems() {
        let profiles =
            std::env::temp_dir().join(format!("rozi-profiles-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&profiles);
        std::fs::create_dir_all(&profiles).expect("profiles dir");
        std::fs::write(profiles.join("beta.toml"), "version = 1\n").expect("beta");
        std::fs::write(profiles.join("alpha.toml"), "version = 1\n").expect("alpha");
        std::fs::write(profiles.join("notes.txt"), "skip").expect("txt");

        let listed = list_profiles_in(&profiles);
        assert_eq!(
            listed
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "beta"]
        );

        let _ = std::fs::remove_dir_all(&profiles);
    }

    #[test]
    fn profile_upsert_replaces_default_in_place() {
        let updated = upsert_default_profile(
            "[profile]\ndefault = \"old\"\n\n[session]\nautosave = true\n",
            "dev",
        );
        assert_eq!(
            updated,
            "[profile]\ndefault = \"dev\"\n\n[session]\nautosave = true\n"
        );

        assert_eq!(
            upsert_default_profile("scrollback = 100\n", "dev"),
            "scrollback = 100\n\n[profile]\ndefault = \"dev\"\n"
        );

        assert_eq!(
            upsert_default_profile("[profile]\ndefault='old'  # pinned\n", "dev"),
            "[profile]\ndefault = \"dev\"\n"
        );

        // Anything else under `[profile]` is a key this build does not own yet - rewriting the
        // default must not quietly delete it.
        assert_eq!(
            upsert_default_profile("[profile]\n# keep me\npath = \"~/old.toml\"\n", "dev"),
            "[profile]\n# keep me\npath = \"~/old.toml\"\ndefault = \"dev\"\n"
        );
    }

    #[test]
    fn remove_default_profile_strips_matching_entry() {
        let text = "[profile]\ndefault = \"dev\"\n\n[session]\nautosave = true\n";
        assert_eq!(
            remove_default_profile(text, "dev"),
            "[profile]\n\n[session]\nautosave = true\n"
        );

        let other = "[profile]\ndefault = \"work\"\n";
        assert_eq!(remove_default_profile(other, "dev"), other);

        let commented = "[profile]\n# default = \"dev\"\n";
        assert_eq!(remove_default_profile(commented, "dev"), commented);

        // A hand-written default has to clear, or unsetting it in the picker leaves the file
        // saying otherwise and the default returns on the next launch.
        for text in [
            "[profile]\ndefault='dev'\n",
            "[profile]\ndefault=\"dev\"\n",
            "[profile]\n  default   =   \"dev\"   \n",
            "[profile]\ndefault = \"dev\" # pinned\n",
        ] {
            assert_eq!(remove_default_profile(text, "dev"), "[profile]\n", "{text}");
        }
    }

    #[test]
    fn delete_profile_file_treats_missing_as_success() {
        let path =
            std::env::temp_dir().join(format!("rozi-missing-profile-{}.toml", std::process::id()));
        delete_profile_file(&path).expect("missing profile delete succeeds");
    }

    #[test]
    fn upsert_bool_in_section_replaces_and_preserves_comments() {
        let text = "# chrome prefs\n[pane]\nfocus_on_hover = true\n# keep\n";
        let updated = upsert_bool_in_section(text, "pane", "focus_on_hover", false);
        assert!(updated.contains("# chrome prefs"));
        assert!(updated.contains("focus_on_hover = false"));
        assert!(updated.contains("# keep"));
        assert!(!updated.contains("focus_on_hover = true"));

        let created = upsert_bool_in_section("", "pane", "show_workbar", true);
        assert_eq!(created, "[pane]\nshow_workbar = true\n");
    }

    #[test]
    fn section_values_update_every_key_in_one_pass() {
        let text = "[pane]\nshow_titles = false\ntitlebar = \"inset\"\n# keep\n";
        let updated = apply_section_values(
            text,
            "pane",
            &[("show_titles", "true"), ("titlebar", "\"integrated\"")],
        );
        assert!(updated.contains("show_titles = true"));
        assert!(updated.contains("titlebar = \"integrated\""));
        assert!(updated.contains("# keep"));
        assert!(!updated.contains("show_titles = false"));
        assert!(!updated.contains("titlebar = \"inset\""));
    }

    #[test]
    fn config_formatter_keeps_source_content_but_cleans_blank_and_trailing_space() {
        let source = "\n\n# keep this   \n\n\n[pane]  \nshow_titles = true   \n\n\n";
        assert_eq!(
            format_config_text(source),
            "# keep this\n\n[pane]\nshow_titles = true\n"
        );
    }

    #[test]
    fn config_formatter_does_not_change_multiline_string_content() {
        let source = "\nmessage = \"\"\"\nkeep trailing spaces   \n\n\nkeep blank rows\n\"\"\"   \n\n\n# ''' is only a comment   \nvalue = true   \n";
        assert_eq!(
            format_config_text(source),
            "message = \"\"\"\nkeep trailing spaces   \n\n\nkeep blank rows\n\"\"\"   \n\n# ''' is only a comment\nvalue = true\n"
        );
    }

    #[test]
    fn config_formatter_tracks_adjacent_multiline_strings() {
        let source = "\nvalue = [\"\"\"first\"\"\", \"\"\"second\n# string content   \nend\"\"\"]   \nnext = true   \n";
        assert_eq!(
            format_config_text(source),
            "value = [\"\"\"first\"\"\", \"\"\"second\n# string content   \nend\"\"\"]   \nnext = true\n"
        );
        toml::from_str::<toml::Value>(source).expect("fixture is valid TOML");
    }

    #[test]
    fn config_formatter_inserts_one_blank_line_before_table_headers() {
        let source = "\
nerd_icons = true
[sidebar]
gap = true

background = true
tab_style = \"arrow\"
[animations]
enabled = true
curve = [0.16, 1.0, 0.3, 1.0]

[pane]
show_titles = false

workbar_gap = false
[theme]
name = \"rozi\"
[[commands]]
name = \"one\"
[[commands]]
name = \"two\"
";
        assert_eq!(
            format_config_text(source),
            "\
nerd_icons = true

[sidebar]
gap = true

background = true
tab_style = \"arrow\"

[animations]
enabled = true
curve = [0.16, 1.0, 0.3, 1.0]

[pane]
show_titles = false

workbar_gap = false

[theme]
name = \"rozi\"

[[commands]]
name = \"one\"

[[commands]]
name = \"two\"
"
        );
    }

    #[test]
    fn appending_a_missing_key_keeps_the_blank_before_the_next_table() {
        let sidebar = "\
[sidebar]
gap = true

[animations]
enabled = true
";
        let sidebar_updated = format_config_text(&upsert_value_in_section(
            sidebar,
            "sidebar",
            "background",
            "true",
        ));
        assert_eq!(
            sidebar_updated,
            "\
[sidebar]
gap = true
background = true

[animations]
enabled = true
"
        );

        let pane = "\
[pane]
show_titles = false

[theme]
name = \"rozi\"
";
        let pane_updated = format_config_text(&upsert_value_in_section(
            pane,
            "pane",
            "workbar_gap",
            "false",
        ));
        assert_eq!(
            pane_updated,
            "\
[pane]
show_titles = false
workbar_gap = false

[theme]
name = \"rozi\"
"
        );
    }

    #[test]
    fn key_override_upsert_quotes_dotted_ids_and_preserves_inline_commands() {
        let source = "[keys]\n\
                      \"ctrl-a g\" = { run = \"lazygit\" }\n\
                      \"tasks.run\" = \"ctrl-a t\" # keep task note\n";
        let spec = crate::config::KeyOverrideSpec::replace(vec![
            crate::config::BindingExpr::parse("ctrl-p").unwrap(),
        ]);
        let updated = upsert_value_in_section(source, "keys", "tasks.run", &spec.toml_value());
        assert!(updated.contains("\"ctrl-a g\" = { run = \"lazygit\" }"));
        assert!(updated.contains("\"tasks.run\" = \"ctrl-p\" # keep task note"));
        let parsed: toml::Value = toml::from_str(&updated).expect("updated keys remain valid");
        assert_eq!(parsed["keys"]["tasks.run"].as_str(), Some("ctrl-p"));
    }

    #[test]
    fn reset_removes_quoted_key_override_only() {
        let source = "[keys]\n\
                      \"tasks.run\" = \"ctrl-p\" # keep task note\n\
                      close = \"w\"\n";
        let updated = remove_value_in_section(source, "keys", "tasks.run");
        assert!(!updated.contains("tasks.run"));
        assert!(updated.contains("# keep task note"));
        assert!(updated.contains("close = \"w\""));
    }

    #[test]
    fn replacing_multiline_binding_preserves_its_comments() {
        let source = "[keys]\nclose = [\n  # prefix form\n  \"ctrl+a w\",\n  \"alt+w\", # held form\n]\nspawn = \"enter\"\n";
        let updated = upsert_value_in_section(source, "keys", "close", "\"x\"");
        assert!(updated.contains("close = \"x\""));
        assert!(updated.contains("# prefix form"));
        assert!(updated.contains("# held form"));
        assert!(updated.contains("spawn = \"enter\""));
        toml::from_str::<toml::Value>(&updated).expect("comments remain valid TOML");
    }

    #[test]
    fn replacing_multiline_string_does_not_turn_content_into_comments() {
        let source = "[pane]\nlabel = \"\"\"\n# string content\ntext\n\"\"\" # setting note\n";
        let updated = upsert_value_in_section(source, "pane", "label", "\"new\"");
        assert!(!updated.contains("# string content"));
        assert!(updated.contains("# setting note"));
        toml::from_str::<toml::Value>(&updated).expect("replacement remains valid TOML");
    }

    #[test]
    fn multiline_string_quote_before_terminator_keeps_following_comment() {
        let source = "[pane]\nlabel = \"\"\"text\"\"\"\" # setting note\n";
        toml::from_str::<toml::Value>(source).expect("fixture is valid TOML");
        let updated = upsert_value_in_section(source, "pane", "label", "\"new\"");
        assert!(updated.contains("# setting note"));
    }

    #[test]
    fn animation_selection_serializes_as_a_toml_string() {
        let value = "recipe\\\"name";
        let serialized = toml_string(value);
        let parsed: toml::Table = toml::from_str(&format!("value = {serialized}"))
            .expect("serialized animation ID remains valid TOML");
        assert_eq!(parsed["value"].as_str(), Some(value));
    }

    #[test]
    fn upsert_top_level_value_writes_before_the_first_table() {
        assert_eq!(
            upsert_top_level_value("", "nerd_icons", "false"),
            "nerd_icons = false\n"
        );
        assert_eq!(
            upsert_top_level_value("[pane]\nshow_titles = true\n", "nerd_icons", "false"),
            "nerd_icons = false\n\n[pane]\nshow_titles = true\n"
        );
        assert_eq!(
            upsert_top_level_value(
                "scrollback = 5000\n\n[pane]\nshow_titles = true\n",
                "nerd_icons",
                "false"
            ),
            "scrollback = 5000\n\nnerd_icons = false\n\n[pane]\nshow_titles = true\n"
        );
        assert_eq!(
            upsert_top_level_value("nerd_icons = true\n[pane]\n", "nerd_icons", "false"),
            "nerd_icons = false\n[pane]\n"
        );
        let nested = upsert_top_level_value("[pane]\nnerd_icons = true\n", "nerd_icons", "false");
        assert!(nested.starts_with("nerd_icons = false\n"));
        assert!(nested.contains("[pane]\nnerd_icons = true\n"));
    }

    /// `[workbar.alert]` is the first nested section anything persists into, so pin that the
    /// dotted header is matched as a section of its own rather than folded into `[workbar]`.
    #[test]
    fn upsert_value_in_section_handles_the_nested_workbar_alert_table() {
        let created = upsert_value_in_section("", "workbar.alert", "mode", "\"static\"");
        assert_eq!(created, "[workbar.alert]\nmode = \"static\"\n");

        let text = "[workbar]\nclock_format = \"%H:%M\"\n\n[workbar.alert]\nbell = true\nmode = \"pulse\"\n";
        let updated = upsert_value_in_section(text, "workbar.alert", "mode", "\"off\"");
        assert!(updated.contains("clock_format = \"%H:%M\""));
        assert!(updated.contains("bell = true"));
        assert!(updated.contains("mode = \"off\""));
        assert!(!updated.contains("mode = \"pulse\""));

        // A `[workbar]` that has never mentioned alerts must not have the key spliced into it.
        let bare = upsert_value_in_section(
            "[workbar]\nclock_format = \"%H:%M\"\n",
            "workbar.alert",
            "mode",
            "\"off\"",
        );
        assert!(bare.contains("[workbar.alert]\nmode = \"off\""));
    }

    #[test]
    fn extensions_disabled_uses_toml_strings_and_preserves_comments_and_subtables() {
        let source = "# extension choices\n\
                      [ \"extensions\" ] # inline table comment\n\
                      disabled = [\"old\"] # replaced\n\
                      # task settings survive\n\
                      [extensions.\"tasks\"]\n\
                      runner = \"just\"\n";
        let updated = upsert_extensions_disabled(
            source,
            &["quote\"slash\\newline\n".to_string(), "tasks".to_string()],
        );
        let parsed: toml::Value = toml::from_str(&updated).expect("updated config remains valid");
        assert_eq!(
            parsed["extensions"]["disabled"][0].as_str(),
            Some("quote\"slash\\newline\n")
        );
        assert_eq!(parsed["extensions"]["disabled"][1].as_str(), Some("tasks"));
        assert_eq!(
            parsed["extensions"]["tasks"]["runner"].as_str(),
            Some("just")
        );
        assert!(updated.contains("# extension choices"));
        assert!(updated.contains("# task settings survive"));
    }

    #[test]
    fn empty_extensions_disabled_removes_only_that_key() {
        let source = "[extensions]\n\
                      # keep this comment\n\
                      disabled = [\n\
                        \"tasks\",\n\
                        \"git-tools\",\n\
                      ]\n\
                      [extensions.tasks]\n\
                      rows = 50\n";
        let updated = upsert_extensions_disabled(source, &[]);
        let parsed: toml::Value = toml::from_str(&updated).expect("updated config remains valid");
        assert!(parsed["extensions"].get("disabled").is_none());
        assert_eq!(parsed["extensions"]["tasks"]["rows"].as_integer(), Some(50));
        assert!(updated.contains("# keep this comment"));
    }

    #[test]
    fn missing_extensions_parent_is_inserted_before_its_first_subtable() {
        let source = "# user settings\n[extensions.tasks]\nrows = 50\n";
        let updated = upsert_extensions_disabled(source, &["tasks".to_string()]);
        let parent = updated.find("[extensions]").expect("parent table");
        let child = updated.find("[extensions.tasks]").expect("child table");
        assert!(parent < child, "{updated}");
        let parsed: toml::Value = toml::from_str(&updated).expect("updated config remains valid");
        assert_eq!(parsed["extensions"]["disabled"][0].as_str(), Some("tasks"));
        assert_eq!(parsed["extensions"]["tasks"]["rows"].as_integer(), Some(50));
    }

    #[test]
    fn extension_setting_values_are_safe_toml_and_preserve_neighboring_tables() {
        let source = "[extensions]\ndisabled = []\n\n\
                      [extensions.tasks]\n# keep\nrows = 20\n\n\
                      [extensions.other]\nenabled = true\n";
        let cases = [
            (
                "runner",
                SettingValue::String("a \"quoted\" \\ path\nnext".to_string()),
            ),
            (
                "ignore",
                SettingValue::List(vec!["target".to_string(), "a\"b\\c".to_string()]),
            ),
            ("rows", SettingValue::Integer(50)),
            ("notify", SettingValue::Bool(true)),
        ];
        let owner = super::super::SettingsOwner::Extension("tasks".into());
        let updated = cases.iter().fold(source.to_string(), |text, (key, value)| {
            apply_setting_edit(&text, &owner, key, Some(value))
        });
        let parsed: toml::Value = toml::from_str(&updated).expect("updated config remains valid");
        let tasks = &parsed["extensions"]["tasks"];
        assert_eq!(tasks["runner"].as_str(), Some("a \"quoted\" \\ path\nnext"));
        assert_eq!(tasks["ignore"][1].as_str(), Some("a\"b\\c"));
        assert_eq!(tasks["rows"].as_integer(), Some(50));
        assert_eq!(tasks["notify"].as_bool(), Some(true));
        assert_eq!(
            parsed["extensions"]["other"]["enabled"].as_bool(),
            Some(true)
        );
        assert!(updated.contains("# keep"));

        let reset = apply_setting_edit(&updated, &owner, "rows", None);
        let parsed: toml::Value = toml::from_str(&reset).expect("reset config remains valid");
        assert!(parsed["extensions"]["tasks"].get("rows").is_none());
        assert_eq!(
            parsed["extensions"]["tasks"]["notify"].as_bool(),
            Some(true)
        );
    }

    /// A built-in tab's settings get a table of their own under `[sidebar]`, created on first use
    /// beside a `[sidebar]` whose custom tab definitions it never touches.
    #[test]
    fn sidebar_tab_settings_are_written_to_their_own_table() {
        let source = "[sidebar]\ntabs = [\"files\", { name = \"x\", label = \"X\", command = \"ls\" }]\n\n[workbar]\nleft = []\n";
        let owner = super::super::SettingsOwner::SidebarTab("files".into());
        let updated =
            apply_setting_edit(source, &owner, "explorer", Some(&SettingValue::Bool(true)));
        let updated = apply_setting_edit(
            &updated,
            &owner,
            "root",
            Some(&SettingValue::String("repo".into())),
        );
        let parsed: toml::Value = toml::from_str(&updated).expect("updated config remains valid");
        assert_eq!(
            parsed["sidebar"]["settings"]["files"]["explorer"].as_bool(),
            Some(true)
        );
        assert_eq!(
            parsed["sidebar"]["settings"]["files"]["root"].as_str(),
            Some("repo")
        );
        assert_eq!(parsed["sidebar"]["tabs"].as_array().map(Vec::len), Some(2));
        assert!(parsed["workbar"]["left"].as_array().is_some());

        let reset = apply_setting_edit(&updated, &owner, "explorer", None);
        let parsed: toml::Value = toml::from_str(&reset).expect("reset config remains valid");
        assert!(
            parsed["sidebar"]["settings"]["files"]
                .get("explorer")
                .is_none()
        );
    }

    #[test]
    fn theme_upsert_adds_missing_section() {
        assert_eq!(
            upsert_theme_key("scrollback = 100\n", "name", "lipan"),
            "scrollback = 100\n\n[theme]\nname = \"lipan\"\n"
        );

        let updated = upsert_theme_key(
            "[theme]\nname = \"dracula\"\n\n[session]\nautosave = true\n",
            "name",
            "my-nord",
        );
        assert_eq!(
            updated,
            "[theme]\nname = \"my-nord\"\n\n[session]\nautosave = true\n"
        );

        let paired = upsert_theme_key(
            "[theme]\nname = \"system\"\n\n[session]\nautosave = true\n",
            "light",
            "rozi-light",
        );
        assert_eq!(
            paired,
            "[theme]\nname = \"system\"\nlight = \"rozi-light\"\n\n[session]\nautosave = true\n"
        );
    }
}

#[cfg(test)]
mod docking_persistence_tests {
    use super::*;
    use crate::config::{SidebarDockLayout, SidebarPosition};

    #[test]
    fn layout_round_trip_preserves_definitions_unrelated_tables_and_unavailable_ids() {
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let source = r#"# custom definitions remain owned by the user
[sidebar]
tabs = [{ name = "jobs", label = "Jobs", command = '''printf '%s' '
[sidebar.layout.right]
' ''' }]
[sidebar.layout.left]
[[sidebar.layout.left.panels]]
weight = 0.8
tabs = ["jobs", "missing.tasks"]
[keys]
help = "?"
[theme]
name = "nord"
"#;
        let original: toml::Value = toml::from_str(source).unwrap();
        fs::write(&path, source).unwrap();
        let mut layout = SidebarDockLayout::default();
        layout.place("missing.tasks", SidebarPosition::Right, 2);
        layout.hidden = vec!["missing.tasks".into()];
        persist_sidebar_layout(&layout, false).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let saved: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(saved["sidebar"]["tabs"], original["sidebar"]["tabs"]);
        assert_eq!(saved["keys"], original["keys"]);
        assert_eq!(saved["theme"], original["theme"]);
        let loaded: SidebarDockLayout = saved["sidebar"]["layout"].clone().try_into().unwrap();
        assert_eq!(loaded, layout);
        persist_sidebar_layout(&loaded, false).unwrap();
        assert_eq!(text, fs::read_to_string(&path).unwrap());
    }

    #[test]
    fn invalid_manual_edit_survives_failed_save_and_a_later_save_recovers() {
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let invalid = "[sidebar]\nlayout = { broken";
        fs::write(&path, invalid).unwrap();
        assert!(persist_sidebar_layout(&SidebarDockLayout::default(), false).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        fs::write(&path, "[sidebar]\ngap = false\n").unwrap();
        persist_sidebar_layout(&SidebarDockLayout::default(), false).unwrap();
        let saved: toml::Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["sidebar"]["gap"].as_bool(), Some(false));
        assert!(saved["sidebar"].get("layout").is_some());
    }
}

#[cfg(test)]
mod peer_persistence_tests {
    use super::*;
    use crate::config::{InputFrontend, RemotePeerConfig, load_config_candidate};

    struct RestoreConfigFile {
        path: PathBuf,
        previous: Option<Vec<u8>>,
    }

    impl RestoreConfigFile {
        fn capture(path: PathBuf) -> Self {
            let previous = fs::read(&path).ok();
            Self { path, previous }
        }
    }

    impl Drop for RestoreConfigFile {
        fn drop(&mut self) {
            match &self.previous {
                Some(bytes) => {
                    let _ = fs::write(&self.path, bytes);
                }
                None => {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }
    }

    #[test]
    fn peer_and_identity_round_trip_preserves_comments_and_handles_dotted_ids() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());
        let initial = "# keep top comment\n[remote]\n# keep remote comment\ndefault_host = \"workbox\"\n\n[theme]\nname = \"nord\"\n";
        fs::write(&path, initial).unwrap();

        persist_remote_identity(Some("laptop")).unwrap();
        persist_remote_peer(
            "workstation",
            &RemotePeerConfig {
                remote: "workbox".into(),
                bridge: true,
            },
        )
        .unwrap();
        persist_remote_peer(
            "dev.box",
            &RemotePeerConfig {
                remote: "ssh://dev@dev.example.com:2222".into(),
                bridge: false,
            },
        )
        .unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep top comment"), "{text}");
        assert!(text.contains("# keep remote comment"), "{text}");
        let loaded = load_config_candidate(&text, InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.remote.identity.as_deref(), Some("laptop"));
        assert_eq!(
            loaded.config.remote.default_host.as_deref(),
            Some("workbox")
        );
        assert_eq!(
            loaded.config.remote.peers.get("workstation"),
            Some(&RemotePeerConfig {
                remote: "workbox".into(),
                bridge: true,
            })
        );
        assert_eq!(
            loaded.config.remote.peers.get("dev.box"),
            Some(&RemotePeerConfig {
                remote: "ssh://dev@dev.example.com:2222".into(),
                bridge: false,
            })
        );

        // Updating in place flips bridge without duplicating tables.
        persist_remote_peer(
            "workstation",
            &RemotePeerConfig {
                remote: "workbox".into(),
                bridge: false,
            },
        )
        .unwrap();
        let updated = fs::read_to_string(&path).unwrap();
        assert_eq!(
            updated.matches("[remote.peers.workstation]").count(),
            1,
            "{updated}"
        );
        let loaded = load_config_candidate(&updated, InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!loaded.config.remote.peers["workstation"].bridge);

        // Removing the dotted peer leaves workstation and comments intact.
        remove_remote_peer("dev.box").unwrap();
        persist_remote_identity(None).unwrap();
        let after = fs::read_to_string(&path).unwrap();
        let loaded = load_config_candidate(&after, InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.remote.identity, None);
        assert!(!loaded.config.remote.peers.contains_key("dev.box"));
        assert!(loaded.config.remote.peers.contains_key("workstation"));
        assert!(after.contains("# keep top comment"), "{after}");
    }

    #[test]
    fn peer_and_identity_persistence_supports_inline_tables_and_dotted_keys() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());

        // 1. Inline peer tables under `[remote.peers]` + root dotted `remote.identity`.
        let inline_source = "\
remote.identity = \"laptop\"

[remote.peers]
workstation = { remote = \"workbox\", bridge = true }
\"dev.box\" = { remote = \"devhost\", bridge = true }
builder = { remote = \"build-host\", bridge = false }
";
        fs::write(&path, inline_source).unwrap();

        // Update inline peer in place.
        persist_remote_peer(
            "workstation",
            &RemotePeerConfig {
                remote: "workbox".into(),
                bridge: false,
            },
        )
        .unwrap();
        let loaded =
            load_config_candidate(&fs::read_to_string(&path).unwrap(), InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!loaded.config.remote.peers["workstation"].bridge);

        // Remove inline peers (plain and quoted dotted) and clear dotted identity.
        remove_remote_peer("workstation").unwrap();
        remove_remote_peer("dev.box").unwrap();
        persist_remote_identity(None).unwrap();
        let after_remove = fs::read_to_string(&path).unwrap();
        let loaded = load_config_candidate(&after_remove, InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.remote.identity, None);
        assert!(!loaded.config.remote.peers.contains_key("workstation"));
        assert!(!loaded.config.remote.peers.contains_key("dev.box"));
        assert_eq!(
            loaded.config.remote.peers.get("builder"),
            Some(&RemotePeerConfig {
                remote: "build-host".into(),
                bridge: false,
            })
        );

        // 2. Dotted peer keys under `[remote.peers]` with root dotted `remote.identity`,
        //    plus root inline `remote = { ... }`.
        let dotted_peers = "\
remote.identity = \"laptop\"

[remote.peers]
workstation.remote = \"workbox\"
builder.remote = \"build-host\"
builder.bridge = true
";
        fs::write(&path, dotted_peers).unwrap();
        persist_remote_peer(
            "workstation",
            &RemotePeerConfig {
                remote: "workbox-2".into(),
                bridge: false,
            },
        )
        .unwrap();
        persist_remote_identity(Some("thinkpad")).unwrap();
        let loaded =
            load_config_candidate(&fs::read_to_string(&path).unwrap(), InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.remote.identity.as_deref(), Some("thinkpad"));
        assert_eq!(
            loaded.config.remote.peers.get("workstation"),
            Some(&RemotePeerConfig {
                remote: "workbox-2".into(),
                bridge: false,
            })
        );

        remove_remote_peer("workstation").unwrap();
        persist_remote_identity(None).unwrap();
        let loaded =
            load_config_candidate(&fs::read_to_string(&path).unwrap(), InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.remote.identity, None);
        assert!(!loaded.config.remote.peers.contains_key("workstation"));
        assert!(loaded.config.remote.peers.contains_key("builder"));

        // 2b. Root inline `remote = { ... }` containing both identity and peers.
        let root_inline = "\
remote = { identity = \"laptop\", default_host = \"workbox\", peers = { workstation = { remote = \"workbox\", bridge = true } } }
";
        fs::write(&path, root_inline).unwrap();
        persist_remote_peer(
            "workstation",
            &RemotePeerConfig {
                remote: "workbox-3".into(),
                bridge: false,
            },
        )
        .unwrap();
        persist_remote_identity(Some("desktop")).unwrap();
        let loaded =
            load_config_candidate(&fs::read_to_string(&path).unwrap(), InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.remote.identity.as_deref(), Some("desktop"));
        assert_eq!(
            loaded.config.remote.default_host.as_deref(),
            Some("workbox")
        );
        assert_eq!(
            loaded.config.remote.peers.get("workstation"),
            Some(&RemotePeerConfig {
                remote: "workbox-3".into(),
                bridge: false,
            })
        );
        remove_remote_peer("workstation").unwrap();
        persist_remote_identity(None).unwrap();
        let loaded =
            load_config_candidate(&fs::read_to_string(&path).unwrap(), InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.config.remote.identity, None);
        assert_eq!(
            loaded.config.remote.default_host.as_deref(),
            Some("workbox")
        );
        assert!(!loaded.config.remote.peers.contains_key("workstation"));

        // 3. Inline `[remote] peers = { ... }` and root `remote.peers.x = { ... }`.
        let nested_inline = "\
[remote]
peers = { workstation = { remote = \"workbox\", bridge = true }, builder = { remote = \"build-host\", bridge = false } }
";
        fs::write(&path, nested_inline).unwrap();
        rename_remote_peer(
            "workstation",
            "office",
            &RemotePeerConfig {
                remote: "office-box".into(),
                bridge: false,
            },
        )
        .unwrap();
        let loaded =
            load_config_candidate(&fs::read_to_string(&path).unwrap(), InputFrontend::Terminal);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!loaded.config.remote.peers.contains_key("workstation"));
        assert_eq!(
            loaded.config.remote.peers.get("office"),
            Some(&RemotePeerConfig {
                remote: "office-box".into(),
                bridge: false,
            })
        );
        assert!(loaded.config.remote.peers.contains_key("builder"));
    }

    #[test]
    fn atomic_rename_leaves_config_untouched_when_verification_rejects_invalid_target() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());
        let source = "[remote.peers]\nworkstation = { remote = \"workbox\", bridge = true }\n";
        fs::write(&path, source).unwrap();

        let err = rename_remote_peer(
            "workstation",
            "-invalid",
            &RemotePeerConfig {
                remote: "workbox".into(),
                bridge: true,
            },
        )
        .unwrap_err();
        assert!(err.contains("-invalid"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
    }

    #[test]
    fn checked_peer_edit_rejects_stale_disk_state_without_overwriting() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());

        let original = RemotePeerConfig {
            remote: "workbox".into(),
            bridge: true,
        };
        let modified_on_disk = "\
[remote.peers.workstation]
remote = \"workbox\"
bridge = false
";
        fs::write(&path, modified_on_disk).unwrap();
        let err = persist_remote_peer_checked(
            Some("workstation"),
            "office",
            &RemotePeerConfig {
                remote: "office-box".into(),
                bridge: true,
            },
            RemotePeerExpectation::Matches("workstation", &original),
        )
        .unwrap_err();
        assert!(err.contains("changed or was removed"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), modified_on_disk);

        // Removing the peer on disk rejects an edit trying to save/rename it.
        fs::write(&path, "[remote.peers]\n").unwrap();
        let err = persist_remote_peer_checked(
            Some("workstation"),
            "workstation",
            &RemotePeerConfig {
                remote: "workbox".into(),
                bridge: true,
            },
            RemotePeerExpectation::Matches("workstation", &original),
        )
        .unwrap_err();
        assert!(err.contains("changed or was removed"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "[remote.peers]\n");

        // Adding a peer that already appeared on disk rejects the add.
        fs::write(&path, modified_on_disk).unwrap();
        let err = persist_remote_peer_checked(
            None,
            "workstation",
            &original,
            RemotePeerExpectation::Absent,
        )
        .unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), modified_on_disk);

        // Removing a peer whose config changed on disk rejects the deletion.
        let err = remove_remote_peer_checked("workstation", &original).unwrap_err();
        assert!(err.contains("changed or was removed"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), modified_on_disk);

        // Saving an identity prompt after identity was cleared on disk rejects without restoring it.
        let err = persist_remote_identity_checked(Some("laptop"), Some("laptop")).unwrap_err();
        assert!(err.contains("changed or was cleared"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), modified_on_disk);
    }

    #[test]
    fn peer_persistence_refuses_to_overwrite_invalid_config() {
        crate::test_support::isolate_user_dirs();
        let _config = crate::test_support::lock_config_file();
        let path = config_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _restore = RestoreConfigFile::capture(path.clone());
        let broken = "[remote\nidentity = \"broken";
        fs::write(&path, broken).unwrap();

        assert!(persist_remote_identity(Some("laptop")).is_err());
        assert!(
            persist_remote_peer(
                "workstation",
                &RemotePeerConfig {
                    remote: "workbox".into(),
                    bridge: true,
                },
            )
            .is_err()
        );
        assert!(
            rename_remote_peer(
                "workstation",
                "office",
                &RemotePeerConfig {
                    remote: "workbox".into(),
                    bridge: true,
                },
            )
            .is_err()
        );
        assert!(remove_remote_peer("workstation").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }
}
