//! User-selected opening policy shared by terminal clicks and hint mode.
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use tui_lipan::prelude::*;
use tui_lipan::utils::hints::PathPosition;
use tui_lipan::{TerminalLinkKind, TerminalLinkPattern};

use crate::AppRoot;
use crate::config::{LinkAction, LinkHandler, UserCommandAction};
use crate::pane::id::PaneId;
use crate::platform::paths::absolute_shown_path as local_path;
use crate::session::remote::RemoteTarget;
use crate::session::remote::files::Request as FileRequest;
use crate::state::State;

/// The first handler that opens a `scheme` link, and for a `file` link, the file at `path`.
pub(crate) fn handler<'a>(
    handlers: &'a [LinkHandler],
    scheme: &str,
    path: Option<&str>,
) -> Option<&'a LinkAction> {
    handlers
        .iter()
        .find(|handler| handler.opens(scheme, path))
        .map(|handler| &handler.action)
}

pub(crate) fn open(ctx: &mut Context<AppRoot>, source: PaneId, text: &str) -> Update {
    if let Ok(url) = url::Url::parse(text) {
        let file = if url.scheme() == "file" {
            let links = PathLinks::for_pane(&ctx.state, source);
            if let Some(opener) = links.remote_url(&url) {
                return match opener {
                    Ok(opener) => open_with(ctx, source, text, opener, None, None),
                    Err(error) => failed(ctx, error),
                };
            }
            // Only compare against the client's hostname for a local pane.
            let path = match links.place {
                PathPlace::Local { .. } => crate::platform::paths::local_file_url_path(&url),
                _ => url.to_file_path().ok(),
            };
            match path.and_then(|path| path.into_os_string().into_string().ok()) {
                Some(path) => Some(path),
                None => {
                    return failed(ctx, "File URL cannot be represented as a path on this host");
                }
            }
        } else {
            None
        };
        let destination = match handler(
            &ctx.state.config.link_handlers,
            url.scheme(),
            file.as_deref(),
        )
        .cloned()
        {
            Some(action) => crate::state::OpenDestination::Handler(action),
            None => match &file {
                // A file no handler takes opens as a path does.
                Some(path) => return open_file(ctx, source, text, path, None, None),
                None => crate::state::OpenDestination::System,
            },
        };
        if let Some(request) =
            super::ports::forward_request_for_link(&ctx.state, source, &url, &destination)
        {
            return super::ports::open_forwarded_link(ctx, source, text, request, destination);
        }
        return open_destination_with_file(
            ctx,
            source,
            &destination,
            text,
            text,
            file.as_deref().unwrap_or_default(),
        );
    }
    open_pane_url(ctx, text)
}

pub(crate) fn open_pane_url(ctx: &mut Context<AppRoot>, url: &str) -> Update {
    let result = ctx
        .host()
        .for_pane()
        .on_done(ctx.link().callback(crate::Msg::PaneUrlOpened))
        .open_url(url);
    url_opened(ctx, result)
}

pub(crate) fn url_opened(
    ctx: &mut Context<AppRoot>,
    result: tui_lipan::host::ServiceResult,
) -> Update {
    match result {
        Ok(()) => Update::none(),
        Err(error) => failed(ctx, error.to_string()),
    }
}

fn open_destination_with_file(
    ctx: &mut Context<AppRoot>,
    source: PaneId,
    destination: &crate::state::OpenDestination,
    hint_text: &str,
    url_to_open: &str,
    file: &str,
) -> Update {
    match destination {
        crate::state::OpenDestination::Handler(action) => {
            let target = LinkTarget {
                uri: url_to_open,
                file,
                ..LinkTarget::default()
            };
            execute(ctx, source, action, hint_text, target)
        }
        crate::state::OpenDestination::System => open_pane_url(ctx, url_to_open),
    }
}

/// Custom terminal link tag for `rozi:<handle>` agent handles.
pub(crate) const AGENT_HANDLE_LINK_TAG: u16 = 1;
/// Custom terminal link tag for `rq_<hex>` agent request ids.
pub(crate) const AGENT_REQUEST_LINK_TAG: u16 = 2;

const REQUEST_ID_PREFIX: &str = "rq_";
const REQUEST_ID_HEX_LEN: usize = crate::control::AGENT_REQUEST_ID_HEX_LEN;

/// Custom terminal link patterns registered on every pane terminal.
pub(crate) fn agent_link_patterns() -> Vec<TerminalLinkPattern> {
    vec![
        TerminalLinkPattern::new(AGENT_HANDLE_LINK_TAG, scan_agent_handle_links),
        TerminalLinkPattern::new(AGENT_REQUEST_LINK_TAG, scan_agent_request_links),
    ]
}

fn is_handle_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn is_request_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Scan one rejoined logical terminal line for `rozi:<handle>` agent handles.
pub(crate) fn scan_agent_handle_links(line: &str, out: &mut Vec<std::ops::Range<usize>>) {
    use crate::session::protocol::{AGENT_HANDLE_PREFIX, parse_agent_handle};

    let bytes = line.as_bytes();
    let mut cursor = 0usize;
    while let Some(rel) = line[cursor..].find(AGENT_HANDLE_PREFIX) {
        let start = cursor + rel;
        let prefix_end = start + AGENT_HANDLE_PREFIX.len();
        if start > 0 && is_handle_word_byte(bytes[start - 1]) {
            cursor = prefix_end;
            continue;
        }
        let mut end = prefix_end;
        while end < bytes.len() && is_handle_word_byte(bytes[end]) {
            end += 1;
        }
        if end > prefix_end && parse_agent_handle(&line[start..end]).is_some() {
            out.push(start..end);
        }
        cursor = end.max(prefix_end);
    }
}

/// Scan one rejoined logical terminal line for `rq_<lowercase hex>` request ids.
pub(crate) fn scan_agent_request_links(line: &str, out: &mut Vec<std::ops::Range<usize>>) {
    let bytes = line.as_bytes();
    let mut cursor = 0usize;
    while let Some(rel) = line[cursor..].find(REQUEST_ID_PREFIX) {
        let start = cursor + rel;
        let hex_start = start + REQUEST_ID_PREFIX.len();
        let end = hex_start + REQUEST_ID_HEX_LEN;
        let left_ok = start == 0 || !is_request_word_byte(bytes[start - 1]);
        let right_ok =
            end <= bytes.len() && (end == bytes.len() || !is_request_word_byte(bytes[end]));
        if left_ok
            && right_ok
            && bytes[hex_start..end]
                .iter()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        {
            out.push(start..end);
            cursor = end;
        } else {
            cursor = hex_start;
        }
    }
}

fn live_panes(state: &State) -> impl Iterator<Item = &crate::state::Pane> {
    state
        .current()
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.panes.iter())
        .filter(|pane| !pane.closing && pane.id != crate::pane::id::POPUP_PANE_ID)
}

/// The live pane in the current session running an agent with `handle` (on screen or in the
/// background).
pub(crate) fn pane_for_agent_handle(state: &State, text: &str) -> Option<PaneId> {
    let handle = crate::session::protocol::parse_agent_handle(text)?;
    live_panes(state)
        .find(|pane| {
            pane.agent_runtimes()
                .iter()
                .any(|runtime| runtime.handle.as_deref() == Some(handle))
        })
        .map(|pane| pane.id)
}

/// The live pane of the agent that request `id` went to.
pub(crate) fn pane_for_agent_request(state: &State, id: &str) -> Option<PaneId> {
    let request = crate::view::agent_requests::requests(state)
        .iter()
        .find(|request| request.id == id)?;
    let target = request.to.instance();
    live_panes(state)
        .find(|pane| {
            pane.agent_runtimes()
                .iter()
                .any(|runtime| runtime.reference.instance() == target)
        })
        .map(|pane| pane.id)
}

/// The most recent request touching any agent in `pane`, for clicking the title marks.
pub(crate) fn most_recent_request_for_pane(
    state: &State,
    pane: &crate::state::Pane,
) -> Option<String> {
    let instances: Vec<_> = pane
        .agent_runtimes()
        .into_iter()
        .map(|runtime| runtime.reference.instance())
        .collect();
    if instances.is_empty() {
        return None;
    }
    crate::view::agent_requests::requests(state)
        .iter()
        .filter(|request| {
            instances.contains(&request.to.instance())
                || request
                    .from
                    .as_ref()
                    .is_some_and(|from| instances.contains(&from.instance()))
        })
        .max_by_key(|request| request.created_at_unix_ms)
        .map(|request| request.id.clone())
}

/// Update which pane breathes while the pointer hovers an agent handle or request id link.
pub(crate) fn hover(
    ctx: &mut Context<AppRoot>,
    source: PaneId,
    link: Option<(TerminalLinkKind, std::sync::Arc<str>)>,
) -> Update {
    let target = link.and_then(|(kind, text)| match kind {
        TerminalLinkKind::Custom(AGENT_HANDLE_LINK_TAG) => pane_for_agent_handle(&ctx.state, &text),
        TerminalLinkKind::Custom(AGENT_REQUEST_LINK_TAG) => {
            pane_for_agent_request(&ctx.state, &text)
        }
        _ => None,
    });
    let next = match target {
        Some(target) => Some((source, target)),
        None => ctx
            .state
            .link_hover_pane
            .filter(|(owner, _)| *owner != source),
    };
    if ctx.state.link_hover_pane == next {
        return Update::none();
    }
    ctx.state.link_hover_pane = next;
    Update::full()
}

fn open_agent_handle(ctx: &mut Context<AppRoot>, text: &str) -> Update {
    let Some(handle) = crate::session::protocol::parse_agent_handle(text) else {
        return Update::none();
    };
    if let Some(target) = pane_for_agent_handle(&ctx.state, text) {
        crate::ops::focus::focus_pane_anywhere(ctx, target);
        return Update::full();
    }
    crate::pane::pty_events::notify_info(ctx, format!("`{handle}` is no longer running"));
    Update::full()
}

/// Open a link a pane activated, by what the terminal recognized it as.
pub(crate) fn activate(
    ctx: &mut Context<AppRoot>,
    source: PaneId,
    kind: TerminalLinkKind,
    text: &str,
) -> Update {
    match kind {
        TerminalLinkKind::Path => open_path(ctx, source, text),
        TerminalLinkKind::Custom(AGENT_HANDLE_LINK_TAG) => open_agent_handle(ctx, text),
        TerminalLinkKind::Custom(AGENT_REQUEST_LINK_TAG) => {
            crate::ops::agent_conversations::open_request(ctx, text.to_string())
        }
        _ => open(ctx, source, text),
    }
}

pub(crate) fn open_path(ctx: &mut Context<AppRoot>, source: PaneId, text: &str) -> Update {
    let position = PathPosition::parse(text);
    open_file(
        ctx,
        source,
        text,
        position.path,
        position.line,
        position.column,
    )
}

/// Open the file at `path`, which the pane `source` showed as `text`.
fn open_file(
    ctx: &mut Context<AppRoot>,
    source: PaneId,
    text: &str,
    path: &str,
    line: Option<u32>,
    column: Option<u32>,
) -> Update {
    match PathLinks::for_pane(&ctx.state, source).open(path) {
        Ok(opener) => open_with(ctx, source, text, opener, line, column),
        Err(error) => failed(ctx, error),
    }
}

fn open_with(
    ctx: &mut Context<AppRoot>,
    source: PaneId,
    text: &str,
    opener: PathOpener,
    line: Option<u32>,
    column: Option<u32>,
) -> Update {
    match opener {
        PathOpener::Handler { action, file } => {
            let target = LinkTarget {
                file: &file,
                line,
                column,
                ..LinkTarget::default()
            };
            execute(ctx, source, &action, text, target)
        }
        PathOpener::System(path) => open_with_system(ctx, &path),
        PathOpener::Fetch { target, request } => fetch_and_open(ctx, target, request),
    }
}

fn open_with_system(ctx: &mut Context<AppRoot>, path: &Path) -> Update {
    match crate::platform::open_file(path) {
        Ok(()) => Update::none(),
        Err(error) => failed(ctx, error.to_string()),
    }
}

/// Copy a file from the session host, off the UI thread, and open the copy here.
fn fetch_and_open(
    ctx: &mut Context<AppRoot>,
    target: RemoteTarget,
    request: FileRequest,
) -> Update {
    let Some(link) = ctx.state.command_link.clone() else {
        return failed(ctx, "rozi is still starting");
    };
    let config = ctx.state.config.remote.clone();
    let message = format!("Opening {} from {}", request.path, target.display_label());
    let fetch = move || {
        let result =
            crate::session::remote::files::fetch(&target, &request, &config).and_then(|file| {
                if crate::platform::runs_when_opened(Path::new(&file.name)) {
                    return Err(is_a_program(&request.path));
                }
                let env = crate::platform::paths::PlatformEnv::from_process();
                crate::platform::paths::write_remote_file_copy(&env, &file.name, &file.bytes)
                    .map_err(|error| format!("could not keep a copy of {}: {error}", request.path))
            });
        link.send(crate::Msg::RemoteFileFetched(result));
    };
    if !crate::jobs::try_spawn(fetch) {
        return failed(ctx, "Too many background jobs are running");
    }
    crate::pane::pty_events::notify_info(
        ctx,
        crate::pane::pty_events::ToastBody::verbatim(message),
    );
    Update::full()
}

pub(crate) fn remote_file_fetched(
    ctx: &mut Context<AppRoot>,
    result: std::result::Result<PathBuf, String>,
) -> Update {
    match result {
        Ok(path) => open_with_system(ctx, &path),
        Err(error) => failed(ctx, error),
    }
}

/// `text` with its `%XX` escapes read, as the last segment of a URL's path spells a file name.
fn percent_decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let escaped = match (first, tail) {
            (b'%', [high, low, ..]) => std::str::from_utf8(&[*high, *low])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok()),
            _ => None,
        };
        bytes.push(escaped.unwrap_or(*first));
        rest = &tail[if escaped.is_some() { 2 } else { 0 }..];
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn is_a_program(path: &str) -> String {
    format!("{path} is a program, which only a link handler runs")
}

/// Which machine a process runs on, or a pane's files are on.
///
/// Without a remote session, both are this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Machine {
    /// The machine running this client.
    Client,
    /// The remote host of the session on screen.
    SessionHost,
}

/// Where the link handler `action` runs when the session on screen is `remote`.
pub(crate) fn handler_machine(state: &State, action: &LinkAction) -> Machine {
    if state.current().remote_host.is_none() && state.current().remote_target.is_none() {
        return Machine::Client;
    }
    let action = match action {
        LinkAction::Inline(action) => action,
        LinkAction::Command(id) => {
            if super::placement::placed_command(state, id).is_some() {
                return Machine::SessionHost;
            }
            match state
                .config
                .commands
                .iter()
                .find(|command| &command.id == id)
            {
                Some(command) => &command.action,
                None => return Machine::Client,
            }
        }
    };
    // As `user_command` launches them: a popup on the session server, a pane there unless the
    // scratchpad is open, and anything else here.
    match action {
        UserCommandAction::Popup { .. } => Machine::SessionHost,
        UserCommandAction::Run { .. } if !state.scratch_visible => Machine::SessionHost,
        _ => Machine::Client,
    }
}

/// Which machine a pane's terminal output and relative context belong to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PanePlace {
    /// On this machine (a local session pane, or a client-local scratch pane).
    Client,
    /// On the remote host of the session on screen.
    SessionHost,
    /// On another host the pane's shell reports, such as over `ssh`.
    Elsewhere(String),
}

impl PanePlace {
    pub(crate) fn for_pane(state: &State, source: PaneId) -> Self {
        let pane = crate::pane::lifecycle::find_pane(state, source);
        // The pane's own report wins: a shell that moved to another host took its context with
        // it, whether the session runs here or remotely.
        if let Some(host) = pane.and_then(|pane| pane.terminal.cwd_host.clone()) {
            return Self::Elsewhere(host);
        }
        // Scratch panes run on this machine even while a remote session is on screen.
        if (state.current().remote_target.is_some() || state.current().remote_host.is_some())
            && !crate::scratchpad::contains(state, source)
        {
            return Self::SessionHost;
        }
        Self::Client
    }
}

/// Where a pane's paths are, and how they read there.
#[derive(Clone, Debug)]
pub(crate) enum PathPlace {
    /// On this machine, so a path can be made absolute and checked.
    Local {
        cwd: Option<PathBuf>,
        home: Option<PathBuf>,
    },
    /// On the remote host of the session on screen, which this client cannot look at.
    SessionHost,
    /// On another host the pane's shell reports, such as over `ssh`, where no handler runs.
    Elsewhere(String),
}

impl PathPlace {
    fn for_pane(state: &State, source: PaneId) -> Self {
        match PanePlace::for_pane(state, source) {
            PanePlace::Elsewhere(host) => Self::Elsewhere(host),
            PanePlace::SessionHost => Self::SessionHost,
            PanePlace::Client => {
                let pane = crate::pane::lifecycle::find_pane(state, source);
                Self::Local {
                    cwd: pane
                        .and_then(|pane| pane.local_cwd_ref())
                        .map(PathBuf::from),
                    home: crate::platform::paths::home_directory().map(PathBuf::from),
                }
            }
        }
    }

    fn machine(&self) -> Option<Machine> {
        match self {
            Self::Local { .. } => Some(Machine::Client),
            Self::SessionHost => Some(Machine::SessionHost),
            Self::Elsewhere(_) => None,
        }
    }
}

/// What opens a pane's paths: the `file` handlers, with the machine each one runs on, and for a
/// path none of them takes, the default application on this machine.
#[derive(Clone, Debug)]
pub(crate) struct PathLinks {
    place: PathPlace,
    handlers: Vec<(LinkHandler, Machine)>,
    session_host: Option<String>,
    /// Where a session host's files are fetched from, and the pane's directory there.
    fetch: Option<(RemoteTarget, Option<String>)>,
}

/// A path ready to open.
#[derive(Debug, PartialEq)]
pub(crate) enum PathOpener {
    Handler {
        action: LinkAction,
        /// The `ROZI_FILE` the handler receives.
        file: String,
    },
    /// No handler takes it: the default application opens it.
    System(PathBuf),
    /// No handler takes it and it is on the session host: the default application opens a copy.
    Fetch {
        target: RemoteTarget,
        request: FileRequest,
    },
}

impl PathLinks {
    pub(crate) fn for_pane(state: &State, source: PaneId) -> Self {
        let place = PathPlace::for_pane(state, source);
        let fetch = match place {
            PathPlace::SessionHost => state.current().remote_target.clone().map(|target| {
                let cwd = crate::pane::lifecycle::find_pane(state, source)
                    .and_then(|pane| pane.server_cwd_ref())
                    .map(str::to_string);
                (target, cwd)
            }),
            _ => None,
        };
        Self {
            place,
            fetch,
            handlers: state
                .config
                .link_handlers
                .iter()
                .filter(|handler| handler.schemes.iter().any(|scheme| scheme == "file"))
                .map(|handler| (handler.clone(), handler_machine(state, &handler.action)))
                .collect(),
            session_host: state.current().remote_host.clone(),
        }
    }

    /// What opens `path`, without its position suffix, or why it cannot be opened.
    pub(crate) fn open(&self, path: &str) -> std::result::Result<PathOpener, String> {
        let Some((action, runs_on)) = self.handler(path) else {
            return self.open_by_default(path);
        };
        let file = match &self.place {
            PathPlace::Elsewhere(host) => return Err(format!("{path} is on {host}")),
            PathPlace::SessionHost => path.to_string(),
            PathPlace::Local { cwd, home } => local_path(path, cwd.as_deref(), home.as_deref())
                .filter(|resolved| resolved.exists())
                .ok_or_else(|| format!("No such file or directory: {path}"))?
                .into_os_string()
                .into_string()
                .map_err(|_| format!("{path} cannot be passed to a handler on this host"))?,
        };
        if self.place.machine() != Some(runs_on) {
            let host = self.session_host.as_deref().unwrap_or("the session host");
            let (files, handler) = match runs_on {
                Machine::Client => (host, "this machine"),
                Machine::SessionHost => ("this machine", host),
            };
            return Err(format!(
                "{path} is on {files}, but its link handler runs on {handler}"
            ));
        }
        Ok(PathOpener::Handler {
            action: action.clone(),
            file,
        })
    }

    /// What opens a `file:` URL from a pane whose files are on the session host, when no handler
    /// takes a file of its name; `None` for any other pane, and for a URL a handler takes.
    ///
    /// The URL goes to the host as it is. Its path is spelled by the host's rules, which this
    /// machine cannot apply when the two run different systems.
    pub(crate) fn remote_url(
        &self,
        url: &url::Url,
    ) -> Option<std::result::Result<PathOpener, String>> {
        let (target, _) = self.fetch.as_ref()?;
        let name = url
            .path_segments()
            .and_then(|mut segments| segments.next_back())?;
        let name = percent_decoded(name);
        if self.handler(&name).is_some() {
            return None;
        }
        if crate::platform::runs_when_opened(Path::new(&name)) {
            return Some(Err(is_a_program(&name)));
        }
        Some(Ok(PathOpener::Fetch {
            target: target.clone(),
            request: FileRequest {
                path: url.to_string(),
                cwd: None,
                url: true,
            },
        }))
    }

    /// What opens a `path` no handler takes: the default application of the machine showing it,
    /// which never gets a program to run.
    fn open_by_default(&self, path: &str) -> std::result::Result<PathOpener, String> {
        match &self.place {
            PathPlace::Elsewhere(host) => Err(format!("{path} is on {host}")),
            PathPlace::SessionHost => {
                let (target, cwd) = self
                    .fetch
                    .as_ref()
                    .ok_or_else(|| format!("No link handler opens {path}"))?;
                if crate::platform::runs_when_opened(Path::new(path)) {
                    return Err(is_a_program(path));
                }
                Ok(PathOpener::Fetch {
                    target: target.clone(),
                    request: FileRequest {
                        path: path.to_string(),
                        cwd: cwd.clone(),
                        url: false,
                    },
                })
            }
            PathPlace::Local { cwd, home } => {
                let resolved = local_path(path, cwd.as_deref(), home.as_deref())
                    .filter(|resolved| !crate::platform::reaches_network(resolved))
                    .filter(|resolved| resolved.exists())
                    .ok_or_else(|| format!("No such file or directory: {path}"))?;
                if crate::platform::runs_when_opened(&resolved) {
                    return Err(is_a_program(path));
                }
                Ok(PathOpener::System(resolved))
            }
        }
    }

    /// Whether `text`, a path as a pane shows it, is a link: the file exists, or cannot be
    /// checked from here, and either a handler on the machine the path is on opens files of its
    /// name, or no handler does and the default application can.
    ///
    /// The terminal asks on every pointer movement over a path, so the last answer is reused
    /// for a moment instead of touching the file system again.
    pub(crate) fn accepts(&self, text: &str, cache: &PathLinkCache) -> bool {
        let path = PathPosition::parse(text).path;
        let Some((_, runs_on)) = self.handler(path) else {
            return match &self.place {
                PathPlace::Elsewhere(_) => false,
                PathPlace::SessionHost => {
                    self.fetch.is_some()
                        && path.contains(['/', '\\'])
                        && !crate::platform::runs_when_opened(Path::new(path))
                }
                PathPlace::Local { cwd, home } => local_path(path, cwd.as_deref(), home.as_deref())
                    .is_some_and(|resolved| {
                        cache.holds(resolved, |path| {
                            !crate::platform::reaches_network(path)
                                && path.exists()
                                && !crate::platform::runs_when_opened(path)
                        })
                    }),
            };
        };
        if self.place.machine() != Some(runs_on) {
            return false;
        }
        match &self.place {
            // Unchecked, a bare name such as `example.com` or `e.g` is too often not a file.
            PathPlace::SessionHost => path.contains(['/', '\\']),
            PathPlace::Elsewhere(_) => false,
            PathPlace::Local { cwd, home } => local_path(path, cwd.as_deref(), home.as_deref())
                .is_some_and(|resolved| cache.holds(resolved, |path| path.exists())),
        }
    }

    fn handler(&self, path: &str) -> Option<(&LinkAction, Machine)> {
        self.handlers
            .iter()
            .find(|(handler, _)| handler.opens("file", Some(path)))
            .map(|(handler, machine)| (&handler.action, *machine))
    }
}

/// The last file-system answer given for a hovered path.
#[derive(Clone, Debug, Default)]
pub(crate) struct PathLinkCache(Rc<RefCell<Option<(PathBuf, bool, Instant)>>>);

impl PathLinkCache {
    /// How long an answer holds. Long enough to cover the pointer crossing one path, short enough
    /// that a file created or deleted since reads correctly when the pointer comes back.
    const FRESH: Duration = Duration::from_secs(1);

    /// Whether `check` holds for `path`, asked again only once the last answer is stale.
    fn holds(&self, path: PathBuf, check: impl FnOnce(&Path) -> bool) -> bool {
        let now = Instant::now();
        if let Some((cached, held, at)) = self.0.borrow().as_ref()
            && *cached == path
            && now.duration_since(*at) < Self::FRESH
        {
            return *held;
        }
        let held = check(&path);
        *self.0.borrow_mut() = Some((path, held, now));
        held
    }
}

/// The link a handler opens, as it reaches the handler's `ROZI_*` variables.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LinkTarget<'a> {
    pub uri: &'a str,
    pub file: &'a str,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

pub(crate) fn resolve_link_command(
    state: &State,
    id: &str,
) -> std::result::Result<crate::config::NamedCommand, String> {
    match state
        .config
        .commands
        .iter()
        .find(|command| command.id == id)
        .cloned()
    {
        Some(command) if !matches!(command.action, UserCommandAction::Send(_)) => Ok(command),
        _ => Err(format!(
            "Link command `{id}` is unavailable or does not launch a process"
        )),
    }
}

pub(crate) fn link_env(
    source: PaneId,
    source_session: Option<&crate::session::protocol::SessionInstanceId>,
    remote_host: Option<&str>,
    text: &str,
    target: LinkTarget<'_>,
    include_pane: bool,
) -> Vec<(String, String)> {
    let mut env = vec![
        ("ROZI_HINT".into(), text.into()),
        ("ROZI_URL".into(), target.uri.into()),
        ("ROZI_FILE".into(), target.file.into()),
        (
            "ROZI_LINE".into(),
            target.line.map(|line| line.to_string()).unwrap_or_default(),
        ),
        (
            "ROZI_COLUMN".into(),
            target
                .column
                .map(|column| column.to_string())
                .unwrap_or_default(),
        ),
        ("ROZI_SOURCE_PANE".into(), source.to_string()),
        (
            "ROZI_SOURCE_SESSION".into(),
            source_session
                .map(|instance| instance.as_str().to_string())
                .unwrap_or_default(),
        ),
        (
            "ROZI_REMOTE_HOST".into(),
            remote_host.unwrap_or_default().to_string(),
        ),
    ];
    if include_pane {
        env.push(("ROZI_PANE".into(), source.to_string()));
    }
    env
}

pub(crate) fn execute(
    ctx: &mut Context<AppRoot>,
    source: PaneId,
    action: &LinkAction,
    text: &str,
    target: LinkTarget<'_>,
) -> Update {
    let named = match action {
        LinkAction::Inline(_) => None,
        LinkAction::Command(id) => match resolve_link_command(&ctx.state, id) {
            Ok(command) => Some(command),
            Err(error) => return failed(ctx, error),
        },
    };
    let action = match (&named, action) {
        (Some(command), _) => &command.action,
        (None, LinkAction::Inline(action)) => action,
        _ => unreachable!(),
    };
    if text.contains('\0') || target.file.contains('\0') {
        return failed(ctx, "Link contains a NUL character");
    }
    let env = link_env(
        source,
        ctx.state.current().session_instance.as_ref(),
        ctx.state.current().remote_host.as_deref(),
        text,
        target,
        matches!(
            action,
            UserCommandAction::Exec { .. } | UserCommandAction::ExecDirect { .. }
        ),
    );
    if let Some(command) = named {
        if let Some((placements, placed)) =
            super::placement::placed_command(&ctx.state, &command.id)
        {
            return super::placement::run_command_from_pane(
                ctx,
                &command,
                placements,
                &placed,
                env,
                Some(source),
            );
        }
        let mut command_env = command.env;
        command_env.extend(env);
        return super::user_command::execute_with_env_from_pane(
            ctx,
            &command.action,
            command_env,
            Some(source),
        );
    }
    super::user_command::execute_with_env_from_pane(ctx, action, env, Some(source))
}

pub(crate) fn failed(ctx: &mut Context<AppRoot>, error: impl Into<String>) -> Update {
    crate::pane::pty_events::notify_error(ctx, "Could not open link", error.into());
    Update::full()
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    fn file_handler(files: &[&str], action: UserCommandAction) -> LinkHandler {
        LinkHandler {
            schemes: vec!["file".into()],
            files: files.iter().map(|file| file.to_string()).collect(),
            action: LinkAction::Inline(action),
        }
    }

    #[test]
    fn paths_open_with_a_handler_on_their_machine_or_the_default_application() {
        let scratch = tempfile::tempdir().unwrap();
        std::fs::write(scratch.path().join("notes.md"), "").unwrap();
        std::fs::create_dir(scratch.path().join("project")).unwrap();
        let cache = PathLinkCache::default();
        let buildbox = RemoteTarget::Alias("buildbox".into());
        let links = |place: PathPlace, handler: Option<(&[&str], Machine)>| PathLinks {
            fetch: matches!(place, PathPlace::SessionHost)
                .then(|| (buildbox.clone(), Some("/work".to_string()))),
            place,
            handlers: handler
                .into_iter()
                .map(|(files, machine)| {
                    (file_handler(files, UserCommandAction::run("open")), machine)
                })
                .collect(),
            session_host: Some("buildbox".into()),
        };
        let local = || PathPlace::Local {
            cwd: Some(scratch.path().join("project")),
            home: Some(scratch.path().to_path_buf()),
        };
        let handler_file = |opened| match opened {
            Ok(PathOpener::Handler { file, .. }) => Some(file),
            _ => None,
        };

        let here = links(local(), Some((&[], Machine::Client)));
        let notes = scratch.path().join("notes.md");
        assert_eq!(
            handler_file(here.open("~/notes.md")),
            Some(notes.display().to_string())
        );
        assert!(here.accepts("../notes.md:4:2", &cache));
        assert!(here.open("./missing.md").is_err());
        assert!(!here.accepts("./missing.md", &cache));

        let ssh = || PathPlace::Elsewhere("prod".into());
        assert!(!links(ssh(), Some((&[], Machine::Client))).accepts("/etc/hosts", &cache));
        // A remote path opens, unchecked, on its host; a bare name there is too often not a file.
        let remote = links(PathPlace::SessionHost, Some((&[], Machine::SessionHost)));
        assert_eq!(
            handler_file(remote.open("src/a.rs")),
            Some("src/a.rs".into())
        );
        assert!(remote.accepts("src/a.rs:3", &cache));
        assert!(!remote.accepts("a.rs", &cache));
        // A handler on the other machine would open some other file, or none.
        let across = links(PathPlace::SessionHost, Some((&[], Machine::Client)));
        assert!(!across.accepts("src/a.rs", &cache));
        assert!(across.open("src/a.rs").is_err());
        assert!(!links(local(), Some((&[], Machine::SessionHost))).accepts("../notes.md", &cache));

        // A file no handler takes goes to the default application: where it is when that is
        // here, as a copy when it is on the session host, and never when it would run.
        let images_only = links(local(), Some((&["*.png"], Machine::Client)));
        assert_eq!(
            images_only.open("~/notes.md"),
            Ok(PathOpener::System(notes))
        );
        assert!(images_only.accepts("../notes.md", &cache));
        assert!(!links(local(), None).accepts("./missing.md", &cache));
        let program = if cfg!(windows) {
            "setup.exe"
        } else if cfg!(target_os = "macos") {
            "setup.command"
        } else {
            "setup.desktop"
        };
        std::fs::write(scratch.path().join(program), "").unwrap();
        assert!(!links(local(), None).accepts(&format!("../{program}"), &cache));
        assert!(links(local(), None).open(&format!("../{program}")).is_err());
        let remote = links(PathPlace::SessionHost, None);
        assert_eq!(
            remote.open("out/plot.png"),
            Ok(PathOpener::Fetch {
                target: buildbox.clone(),
                request: FileRequest {
                    path: "out/plot.png".into(),
                    cwd: Some("/work".into()),
                    url: false,
                },
            })
        );
        // A `file:` URL from the host goes back to it unread: only the host knows its paths.
        let windows = url::Url::parse("file:///C:/Users/me/My%20report.pdf").unwrap();
        assert_eq!(
            remote.remote_url(&windows),
            Some(Ok(PathOpener::Fetch {
                target: buildbox.clone(),
                request: FileRequest {
                    path: windows.to_string(),
                    cwd: None,
                    url: true,
                },
            }))
        );
        let installer = url::Url::parse("file:///C:/Users/me/setup%2Eexe.").unwrap();
        assert!(matches!(remote.remote_url(&installer), Some(Err(_))));
        assert_eq!(links(local(), None).remote_url(&windows), None);
        assert!(remote.accepts("out/plot.png", &cache));
        assert!(!remote.accepts(&format!("out/{program}"), &cache));
        assert!(!links(ssh(), None).accepts("/etc/hosts", &cache));
    }

    #[test]
    fn panes_and_handlers_name_the_machine_they_run_on() {
        use crate::state::Pane;
        let mut state = State::new(crate::config::Config::default(), Theme::default());
        state.current_mut().remote_host = Some("buildbox".into());
        let mut ssh = Pane::new(7, 100, Default::default());
        ssh.terminal.cwd_host = Some("prod".into());
        state.current_mut().workspaces[0].panes.push(ssh);
        state.current_mut().workspaces[0]
            .panes
            .push(Pane::new(8, 100, Default::default()));
        state
            .scratch
            .panes
            .push(Pane::new(9, 100, Default::default()));
        assert!(
            matches!(PathPlace::for_pane(&state, 7), PathPlace::Elsewhere(host) if host == "prod")
        );
        assert!(matches!(
            PathPlace::for_pane(&state, 8),
            PathPlace::SessionHost
        ));
        assert!(matches!(
            PathPlace::for_pane(&state, 9),
            PathPlace::Local { .. }
        ));

        let machine = |state: &State, action| handler_machine(state, &LinkAction::Inline(action));
        assert_eq!(
            machine(&state, UserCommandAction::popup("open")),
            Machine::SessionHost
        );
        assert_eq!(
            machine(&state, UserCommandAction::run("open")),
            Machine::SessionHost
        );
        assert_eq!(
            machine(
                &state,
                UserCommandAction::Exec {
                    command: "open".into()
                }
            ),
            Machine::Client
        );
        state.scratch_visible = true;
        assert_eq!(
            machine(&state, UserCommandAction::run("open")),
            Machine::Client
        );
    }

    #[test]
    fn first_handler_matching_scheme_and_file_name_wins() {
        let handler_for = |schemes: &[&str], files: &[&str], run: &str| LinkHandler {
            schemes: schemes.iter().map(|scheme| scheme.to_string()).collect(),
            files: files.iter().map(|file| file.to_string()).collect(),
            action: LinkAction::Inline(UserCommandAction::run(run)),
        };
        let handlers = vec![
            handler_for(&["https"], &[], "browser"),
            handler_for(&["file"], &["*.png", "*.jp?g"], "images"),
            handler_for(&["https", "file"], &[], "editor"),
        ];
        let opened = |scheme, path| {
            handlers
                .iter()
                .position(|candidate| Some(&candidate.action) == handler(&handlers, scheme, path))
        };
        assert_eq!(opened("HTTPS", None), Some(0));
        assert_eq!(opened("file", Some("shots/Logo.PNG")), Some(1));
        assert_eq!(opened("file", Some(r"C:\shots\a.jpeg")), Some(1));
        assert_eq!(opened("file", Some("shots.png/notes.md")), Some(2));
        assert_eq!(opened("mailto", None), None);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        Msg,
        config::HintConfig,
        state::{HintModeState, Mode},
    };
    use tui_lipan::{
        TestBackend,
        utils::hints::{HintKind, HintScan},
    };

    #[test]
    fn clicks_and_shift_hints_pass_literal_values_and_source_directory() {
        crate::test_support::on_large_stack(check_opening_routes);
    }

    fn check_opening_routes() {
        crate::test_support::isolate_user_dirs();
        let scratch = tempfile::tempdir().unwrap();
        let out = scratch.path().join("opened");
        let mut backend = TestBackend::new(AppRoot::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while backend.state().command_link.is_none() {
            assert!(std::time::Instant::now() < deadline);
            backend.pump().unwrap();
            std::thread::yield_now();
        }
        let source = backend.state().current().workspaces[0].panes[0].id;
        let action = UserCommandAction::Exec {
            command: format!(
                "printf '%s\\n' \"$ROZI_URL\" \"$ROZI_FILE\" \"$ROZI_HINT\" \"$ROZI_PANE\" \"$PWD\" \"$ROZI_LINE\" \"$ROZI_COLUMN\" > '{}'",
                out.display()
            ),
        };
        backend.state_mut().config.link_handlers = vec![LinkHandler {
            schemes: vec!["https".into(), "file".into()],
            files: Vec::new(),
            action: LinkAction::Inline(action.clone()),
        }];
        backend.state_mut().config.hints = vec![HintConfig {
            pattern: regex_lite::Regex::new("ISSUE-[0-9]+").unwrap(),
            open: false,
            on_open: Some(LinkAction::Inline(action)),
        }];
        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .cwd = Some(scratch.path().display().to_string());
        let dangerous = "https://example.test/$(touch should-not-exist);quoted'";
        let file_url = url::Url::from_file_path(scratch.path().join("file with space")).unwrap();
        let mut named_url = file_url.clone();
        named_url
            .set_host(Some(&crate::platform::user::hostname().unwrap()))
            .unwrap();
        std::fs::create_dir(scratch.path().join("src")).unwrap();
        std::fs::write(scratch.path().join("src/main.rs"), "").unwrap();
        let path = "./src/main.rs:12:3";
        for (text, hint, clicked) in [
            (dangerous, None, TerminalLinkKind::Url),
            (dangerous, Some(HintKind::Url), TerminalLinkKind::Url),
            (file_url.as_str(), None, TerminalLinkKind::Hyperlink),
            (named_url.as_str(), None, TerminalLinkKind::Hyperlink),
            (path, Some(HintKind::Path), TerminalLinkKind::Path),
            (path, None, TerminalLinkKind::Path),
            (
                "ISSUE-123",
                Some(HintKind::Custom(0)),
                TerminalLinkKind::Url,
            ),
        ] {
            if let Some(kind) = hint {
                let mut matches = HintScan::new().scan("https://example.test");
                matches[0].text = text.to_string();
                matches[0].kind = kind;
                backend.state_mut().hint_mode = Some(HintModeState {
                    target: source,
                    matches,
                    labels: vec!["a".into()],
                    input: String::new(),
                    offset: 0,
                });
                backend.state_mut().mode = Mode::Hint;
                backend
                    .dispatch(Msg::PaneKey(
                        source,
                        KeyEvent::new(KeyCode::Char('a'), KeyMods::SHIFT),
                    ))
                    .unwrap();
                assert!(backend.state().hint_mode.is_none());
            } else {
                backend
                    .dispatch(Msg::PaneLinkActivate(source, clicked, text.into()))
                    .unwrap();
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let output = loop {
                backend.pump().unwrap();
                if let Ok(output) = std::fs::read_to_string(&out)
                    && output.lines().count() == 7
                {
                    break output;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "handler did not finish"
                );
                std::thread::yield_now();
            };
            let lines: Vec<_> = output.lines().collect();
            let uri = if clicked != TerminalLinkKind::Path
                && matches!(hint, None | Some(HintKind::Url))
            {
                text
            } else {
                ""
            };
            assert_eq!(lines[0], uri);
            assert_eq!(lines[2], text);
            assert_eq!(lines[3], source.to_string());
            assert_eq!(
                std::fs::canonicalize(lines[4]).unwrap(),
                scratch.path().canonicalize().unwrap()
            );
            if text.starts_with("file:") {
                assert_eq!(
                    lines[1],
                    scratch.path().join("file with space").display().to_string()
                );
            } else if clicked == TerminalLinkKind::Path {
                let file = scratch.path().join("src/main.rs").display().to_string();
                assert_eq!((lines[1], lines[5], lines[6]), (file.as_str(), "12", "3"));
            } else {
                assert_eq!(lines[1], "");
            }
            assert!(!scratch.path().join("should-not-exist").exists());
            std::fs::remove_file(&out).unwrap();
        }

        backend.state_mut().config.commands.push(crate::config::NamedCommand {
            id: "browser.open".into(),
            label: None,
            action: UserCommandAction::ExecDirect { argv: vec!["/bin/sh".into(), "-c".into(), format!(
                "printf '%s\\n' \"$ROZI_URL\" \"$ROZI_EXTENSION_GENERATION\" \"$ROZI_EXTENSION_CONFIG\" > '{}'", out.display())] },
            category: "Browser".into(),
            env: vec![
                ("ROZI_EXTENSION".into(), "browser".into()),
                ("ROZI_EXTENSION_GENERATION".into(), "live-generation".into()),
                ("ROZI_EXTENSION_CONFIG".into(), "{\"reuse\":true}".into()),
            ],
            default_key: None,
            hidden: false,
        });
        backend.state_mut().config.link_handlers[0].action =
            LinkAction::Command("browser.open".into());
        backend
            .dispatch(Msg::PaneLinkActivate(
                source,
                TerminalLinkKind::Url,
                dangerous.into(),
            ))
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            backend.pump().unwrap();
            if let Ok(output) = std::fs::read_to_string(&out)
                && output.lines().count() == 3
            {
                assert_eq!(
                    output.lines().collect::<Vec<_>>(),
                    [dangerous, "live-generation", "{\"reuse\":true}"]
                );
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        std::fs::remove_file(&out).unwrap();
        // A configured reference must resolve again after removal rather than cache an old launch.
        backend.state_mut().config.commands.clear();
        backend
            .dispatch(Msg::PaneLinkActivate(
                source,
                TerminalLinkKind::Url,
                dangerous.into(),
            ))
            .unwrap();
        backend.pump().unwrap();
        assert!(!out.exists());
    }

    #[test]
    fn agent_link_scanners_match_handles_and_request_ids_with_word_boundaries() {
        fn scan_handles(line: &str) -> Vec<&str> {
            let mut ranges = Vec::new();
            scan_agent_handle_links(line, &mut ranges);
            ranges.into_iter().map(|r| &line[r]).collect()
        }
        assert_eq!(
            scan_handles(
                "ask rozi:codex-2, (rozi:claude-code-12), `rozi:a-1`: done; skip myrozi:codex-3 rozi:codex-0 rozi:CODEX-1 rozi:codex-2abc rozi:codex"
            ),
            vec!["rozi:codex-2", "rozi:claude-code-12", "rozi:a-1"]
        );

        fn scan_requests(line: &str) -> Vec<&str> {
            let mut ranges = Vec::new();
            scan_agent_request_links(line, &mut ranges);
            ranges.into_iter().map(|r| &line[r]).collect()
        }
        assert_eq!(
            scan_requests(
                "see rq_0a1b2c and (rq_fedcba). skip rq_0a1b2 rq_0a1b2c3 rq_0A1B2C foo_rq_0a1b2c rq_0a1b2c_x"
            ),
            vec!["rq_0a1b2c", "rq_fedcba"]
        );
    }

    fn ready_app_backend() -> TestBackend<AppRoot> {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 120,
            h: 36,
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while backend.state().command_link.is_none() {
            assert!(std::time::Instant::now() < deadline);
            backend.pump().unwrap();
            std::thread::yield_now();
        }
        backend.render();
        backend
    }

    fn detected_agent(
        id: &str,
        label: &str,
        state: crate::session::protocol::DetectedAgentState,
    ) -> crate::session::protocol::DetectedAgent {
        crate::session::protocol::DetectedAgent {
            agent: std::sync::Arc::new(crate::session::protocol::AgentIdentity {
                id: id.into(),
                label: label.into(),
            }),
            state,
            blocker: None,
        }
    }

    #[test]
    fn agent_handle_link_hover_and_click_focus_target_pane_or_toast_when_gone() {
        crate::test_support::on_large_stack(check_agent_handle_links);
    }

    fn check_agent_handle_links() {
        use crate::session::protocol::{
            AgentRecord, AgentRef, DetectedAgentState, PublishedRow, RowKey,
        };
        use crate::state::{Pane, Workspace};

        let mut backend = ready_app_backend();

        let (source_id, ws1_pane_id, bg_pane_id) = {
            let state = backend.state_mut();
            let source = state.focused_pane().expect("initial pane");
            if let Some(source_pane) = crate::pane::lifecycle::find_pane_mut(state, source) {
                source_pane.opening = false;
                source_pane.terminal_active = true;
            }

            // A pane on workspace 1 running an on-screen agent `codex-2`.
            let ws1_id = source + 1;
            let mut ws1_pane = Pane::new(ws1_id, 1000, tui_lipan::FloatRect::default());
            ws1_pane.opening = false;
            ws1_pane.terminal_active = true;
            ws1_pane.terminal.detected_agent =
                Some(detected_agent("codex", "Codex", DetectedAgentState::Idle));
            let mut ws1_record = AgentRecord::from(AgentRef::for_test(ws1_id, 1, None));
            ws1_record.handle = Some("codex-2".into());
            ws1_pane.agents.push(ws1_record);
            if state.current().workspaces.len() < 2 {
                state.current_mut().workspaces.push(Workspace::new(2));
            }
            state.current_mut().workspaces[1].panes.push(ws1_pane);
            crate::layout::tiling::append_tiled_window(
                &mut state.current_mut().workspaces[1],
                ws1_id,
            );

            // A second pane on workspace 0 with a background published agent `claude-3`.
            let bg_id = source + 2;
            let mut bg_pane = Pane::new(bg_id, 1000, tui_lipan::FloatRect::default());
            bg_pane.opening = false;
            bg_pane.terminal_active = true;
            let row: PublishedRow = serde_json::from_value(serde_json::json!({
                "id": "bg-conv",
                "publisher": "sessions",
                "kind": "agent",
                "title": "Background",
                "status": "idle",
                "active": false
            }))
            .expect("published row");
            let key = RowKey::new("sessions", "bg-conv");
            bg_pane.terminal.published_rows.push(row);
            let mut bg_record = AgentRecord::from(AgentRef::for_test(bg_id, 1, Some(key)));
            bg_record.handle = Some("claude-3".into());
            bg_pane.agents.push(bg_record);
            state.current_mut().workspaces[0].panes.push(bg_pane);
            crate::layout::tiling::append_tiled_window(
                &mut state.current_mut().workspaces[0],
                bg_id,
            );
            (source, ws1_id, bg_id)
        };

        // Hovering `rozi:claude-3` breathes the pane running that background agent and arms the pulse.
        backend
            .dispatch(Msg::PaneLinkHover(
                source_id,
                Some((
                    TerminalLinkKind::Custom(AGENT_HANDLE_LINK_TAG),
                    "rozi:claude-3".into(),
                )),
            ))
            .unwrap();
        assert_eq!(backend.state().hovered_link_target(), Some(bg_pane_id));
        assert!(backend.state().alert_pulse_armed);

        // Leaving clears the breathe immediately.
        backend
            .dispatch(Msg::PaneLinkHover(source_id, None))
            .unwrap();
        assert_eq!(backend.state().hovered_link_target(), None);

        // Clicking `rozi:claude-3` focuses the pane hosting that background conversation.
        backend
            .dispatch(Msg::PaneLinkActivate(
                source_id,
                TerminalLinkKind::Custom(AGENT_HANDLE_LINK_TAG),
                "rozi:claude-3".into(),
            ))
            .unwrap();
        assert_eq!(backend.state().focused_pane(), Some(bg_pane_id));

        // Clicking `rozi:codex-2` switches to workspace 1 and focuses its pane.
        backend
            .dispatch(Msg::PaneLinkActivate(
                source_id,
                TerminalLinkKind::Custom(AGENT_HANDLE_LINK_TAG),
                "rozi:codex-2".into(),
            ))
            .unwrap();
        assert_eq!(backend.state().current().active_workspace, 1);
        assert_eq!(backend.state().focused_pane(), Some(ws1_pane_id));

        // Clicking a handle no agent has shows the gone toast without changing focus.
        backend.state_mut().config.animations.enabled = false;
        backend
            .dispatch(Msg::PaneLinkActivate(
                ws1_pane_id,
                TerminalLinkKind::Custom(AGENT_HANDLE_LINK_TAG),
                "rozi:codex-99".into(),
            ))
            .unwrap();
        assert_eq!(backend.state().focused_pane(), Some(ws1_pane_id));
        let rendered = backend.capture_frame().plain_text();
        assert!(
            rendered.contains("codex-99 is no longer running"),
            "expected gone-agent toast in frame:\n{rendered}"
        );
    }

    #[test]
    fn agent_request_link_hover_breathes_recipient_and_click_opens_request_dialog() {
        crate::test_support::on_large_stack(check_agent_request_links);
    }

    fn check_agent_request_links() {
        use crate::control::{
            AgentRequestList, AgentRequestState, AgentRequestSummary, ControlCommand,
            ControlResponse,
        };
        use crate::session::client::{ClientOutbound, SessionClient};
        use crate::session::protocol::{AgentRecord, AgentRef, ClientMessage, DetectedAgentState};
        use crate::state::Pane;
        use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};

        let mut backend = ready_app_backend();
        let (client, outbound) = SessionClient::test_channel();
        let take_commands = |outbound: &std::sync::mpsc::Receiver<ClientOutbound>| {
            outbound
                .try_iter()
                .filter_map(|message| match message {
                    ClientOutbound::Control(ClientMessage::AttachedControl {
                        request_id,
                        request,
                    }) => Some((request_id, request.command)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let (source_id, target_id, broadcast_req, retained_only_req) = {
            let state = backend.state_mut();
            state.current_mut().session_attached = true;
            state.current_mut().session_name = Some("dev".into());
            state.current_mut().session_client = Some(client);
            let source = state.focused_pane().expect("initial pane");
            // Give the source pane an agent too so pane titles name their agents (>1 agent).
            if let Some(source_pane) = crate::pane::lifecycle::find_pane_mut(state, source) {
                source_pane.opening = false;
                source_pane.terminal_active = true;
                source_pane.terminal.detected_agent = Some(detected_agent(
                    "claude",
                    "Claude Code",
                    DetectedAgentState::Idle,
                ));
                let mut record = AgentRecord::from(AgentRef::for_test(source, 1, None));
                record.handle = Some("claude-1".into());
                source_pane.agents.push(record);
            }
            let target = source + 1;
            let mut pane = Pane::new(target, 1000, tui_lipan::FloatRect::default());
            pane.opening = false;
            pane.terminal_active = true;
            pane.terminal.detected_agent = Some(detected_agent(
                "codex",
                "Codex",
                DetectedAgentState::Working,
            ));
            let mut record = AgentRecord::from(AgentRef::for_test(target, 1, None));
            record.handle = Some("codex-2".into());
            pane.agents.push(record);
            state.current_mut().workspaces[0].panes.push(pane);
            crate::layout::tiling::append_tiled_window(
                &mut state.current_mut().workspaces[0],
                target,
            );
            let broadcast_req = AgentRequestSummary {
                id: "rq_0a1b2c".into(),
                // A follow-up, so its conversation is not its own id.
                root: "rq_fedcba".into(),
                conversation: None,
                parent: None,
                from: Some(AgentRef::for_test(source, 1, None)),
                from_label: Some("Claude Code".into()),
                from_handle: Some("claude-1".into()),
                to: AgentRef::for_test(target, 1, None),
                to_label: Some("Codex".into()),
                to_handle: Some("codex-2".into()),
                from_address: None,
                no_reply: false,
                state: AgentRequestState::Active,
                reason: None,
                response_source: None,
                response_complete: None,
                response_truncated: None,
                created_at_unix_ms: 1000,
                updated_at_unix_ms: 1000,
                delivery: None,
                delivered_at_unix_ms: Some(1000),
                to_session: None,
                earlier_evicted: false,
            };
            // An earlier settled request in the same conversation that fell past the broadcast cap
            // and lives only in the server's retained history.
            let retained_only_req = AgentRequestSummary {
                id: "rq_112233".into(),
                state: AgentRequestState::Answered,
                created_at_unix_ms: 500,
                updated_at_unix_ms: 600,
                delivered_at_unix_ms: Some(500),
                ..broadcast_req.clone()
            };
            state.attachment.agent_requests.push(broadcast_req.clone());
            // An earlier Codex, gone now, that the session numbered first. Only its conversation
            // still numbers the live one; the picker and the title name it plain `Codex`.
            let mut earlier = broadcast_req.clone();
            earlier.id = "rq_0000aa".into();
            earlier.root = earlier.id.clone();
            earlier.to = AgentRef::for_test(target + 1, 1, None);
            earlier.to_handle = Some("codex-1".into());
            earlier.state = AgentRequestState::Answered;
            state.attachment.agent_requests.insert(0, earlier);
            state.attachment.session_name = Some("work".into());
            (source, target, broadcast_req, retained_only_req)
        };
        let epoch = backend.state().runtime_epoch;
        let _ = take_commands(&outbound);

        // The picker names the lone live Codex by its label, and finds it by its handle.
        let codex = crate::view::agents::global_agent_rows(backend.state())
            .into_iter()
            .find(|row| row.location.pane() == target_id)
            .expect("the Codex row");
        assert_eq!(codex.title(), "Codex");
        assert!(
            codex
                .search_aliases(backend.state())
                .contains(&"codex-2".to_string())
        );

        // Hovering the request id breathes the recipient pane.
        backend
            .dispatch(Msg::PaneLinkHover(
                source_id,
                Some((
                    TerminalLinkKind::Custom(AGENT_REQUEST_LINK_TAG),
                    "rq_0a1b2c".into(),
                )),
            ))
            .unwrap();
        assert_eq!(backend.state().hovered_link_target(), Some(target_id));

        // Ctrl+clicking a broadcast request id opens its conversation at that request and also
        // fetches full retained history so older messages join the transcript.
        backend
            .dispatch(Msg::PaneLinkActivate(
                source_id,
                TerminalLinkKind::Custom(AGENT_REQUEST_LINK_TAG),
                "rq_0a1b2c".into(),
            ))
            .unwrap();
        let reading = |backend: &TestBackend<AppRoot>| {
            let view = backend.state().agent_conversations.as_ref()?;
            Some((view.open.clone()?, view.message.as_ref()?.request.clone()))
        };
        assert_eq!(
            reading(&backend),
            Some(("rq_fedcba".into(), "rq_0a1b2c".into()))
        );
        let history_req = take_commands(&outbound)
            .into_iter()
            .find_map(|(id, cmd)| {
                matches!(cmd, ControlCommand::AgentRequests { direction: None }).then_some(id)
            })
            .expect("opening a request link fetches full retained history");
        backend
            .dispatch(Msg::SessionAttachedControlResult {
                epoch,
                request_id: history_req,
                response: ControlResponse::ok(AgentRequestList(vec![
                    retained_only_req.clone(),
                    broadcast_req.clone(),
                ])),
            })
            .unwrap();
        assert_eq!(
            reading(&backend),
            Some(("rq_fedcba".into(), "rq_0a1b2c".into()))
        );
        assert!(
            take_commands(&outbound).iter().any(|(_, cmd)| {
                matches!(cmd, ControlCommand::AgentRequest { id } if id == "rq_112233")
            }),
            "arriving retained history should fetch texts for older messages in the open transcript"
        );

        // Ctrl+clicking an older id that is only in retained history waits for the history reply,
        // then opens its conversation at that request and fetches its text.
        backend.dispatch(Msg::CloseAgentConversations).unwrap();
        let _ = take_commands(&outbound);
        backend
            .dispatch(Msg::PaneLinkActivate(
                source_id,
                TerminalLinkKind::Custom(AGENT_REQUEST_LINK_TAG),
                "rq_112233".into(),
            ))
            .unwrap();
        assert_eq!(reading(&backend), None);
        let history_req = take_commands(&outbound)
            .into_iter()
            .find_map(|(id, cmd)| {
                matches!(cmd, ControlCommand::AgentRequests { direction: None }).then_some(id)
            })
            .expect("opening a retained-only request link fetches full retained history");
        backend
            .dispatch(Msg::SessionAttachedControlResult {
                epoch,
                request_id: history_req,
                response: ControlResponse::ok(AgentRequestList(vec![
                    retained_only_req.clone(),
                    broadcast_req.clone(),
                ])),
            })
            .unwrap();
        assert_eq!(
            reading(&backend),
            Some(("rq_fedcba".into(), "rq_112233".into()))
        );
        assert!(
            take_commands(&outbound).iter().any(|(_, cmd)| {
                matches!(cmd, ControlCommand::AgentRequest { id } if id == "rq_112233")
            }),
            "resolving a retained-only request should fetch its text"
        );

        // Ctrl+clicking an unknown/evicted id falls back to the conversation list once history
        // confirms the server does not have it.
        backend.dispatch(Msg::CloseAgentConversations).unwrap();
        let _ = take_commands(&outbound);
        backend
            .dispatch(Msg::PaneLinkActivate(
                source_id,
                TerminalLinkKind::Custom(AGENT_REQUEST_LINK_TAG),
                "rq_999999".into(),
            ))
            .unwrap();
        let history_req = take_commands(&outbound)
            .into_iter()
            .find_map(|(id, cmd)| {
                matches!(cmd, ControlCommand::AgentRequests { direction: None }).then_some(id)
            })
            .expect("unknown request id still checks retained history before falling back");
        backend
            .dispatch(Msg::SessionAttachedControlResult {
                epoch,
                request_id: history_req,
                response: ControlResponse::ok(AgentRequestList(vec![
                    retained_only_req,
                    broadcast_req,
                ])),
            })
            .unwrap();
        assert_eq!(reading(&backend), None);
        let view = backend
            .state()
            .agent_conversations
            .as_ref()
            .expect("falls back to conversation list");
        assert_eq!(view.selected.as_deref(), Some("rq_fedcba"));
        assert_eq!(view.pending_request, None);

        // Close the dialog, render, and click the actual `Codex ←1` name/marks group in the
        // target pane's titlebar to verify the click target opens Agent conversations on that
        // request.
        backend.dispatch(Msg::CloseAgentConversations).unwrap();
        assert!(backend.state().agent_conversations.is_none());
        backend.render();
        let frame = backend.capture_frame();
        let text = frame.plain_text();
        let (click_x, click_y) = text
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                let byte = line.find("Codex ←1")?;
                let col = unicode_width::UnicodeWidthStr::width(&line[..byte]);
                Some((col as u16 + 1, row as u16))
            })
            .unwrap_or_else(|| panic!("expected `Codex ←1` title mark in frame:\n{text}"));
        for kind in [
            MouseKind::Down(MouseButton::Left),
            MouseKind::Up(MouseButton::Left),
        ] {
            backend
                .send_mouse(MouseEvent {
                    x: click_x,
                    y: click_y,
                    kind,
                    mods: KeyMods::NONE,
                })
                .unwrap();
        }
        assert_eq!(
            reading(&backend),
            Some(("rq_fedcba".into(), "rq_0a1b2c".into()))
        );

        // Separate borders with `titlebar = "border"` place the title and marks in the Frame's
        // border labels rather than a separate title row; hovering underlines only the marks,
        // clicking the marks opens Agent conversations, and clicking the rest of the title focuses
        // the pane without opening conversations.
        {
            let state = backend.state_mut();
            state.config.pane.border_mode = crate::pane::chrome::PaneBorderMode::Separate;
            state.config.pane.titlebar = crate::pane::chrome::PaneTitlebarMode::Border;
        }
        backend.dispatch(Msg::CloseAgentConversations).unwrap();
        backend.dispatch(Msg::FocusPane(source_id)).unwrap();
        backend.render();
        let border_text = backend.capture_frame().plain_text();
        let marks = "Codex ←1";
        let (marks_start, marks_end, marks_row) = border_text
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                let byte = line.find(marks)?;
                let start = unicode_width::UnicodeWidthStr::width(&line[..byte]) as u16;
                let width = unicode_width::UnicodeWidthStr::width(marks) as u16;
                Some((start, start + width, row as u16))
            })
            .unwrap_or_else(|| panic!("expected `{marks}` border label in frame:\n{border_text}"));
        backend
            .send_mouse(MouseEvent {
                x: marks_start,
                y: marks_row,
                kind: MouseKind::Moved,
                mods: KeyMods::NONE,
            })
            .unwrap();
        let hovered_border = backend.capture_frame();
        for x in marks_start..marks_end {
            assert!(
                hovered_border
                    .cell(x, marks_row)
                    .modifiers
                    .underline
                    .is_some(),
                "hovered border mark cell ({x}, {marks_row}) should be underlined:\n{border_text}"
            );
        }
        assert!(
            hovered_border
                .cell(marks_end, marks_row)
                .modifiers
                .underline
                .is_none(),
            "padding cell after border mark must not be underlined"
        );
        for kind in [
            MouseKind::Down(MouseButton::Left),
            MouseKind::Up(MouseButton::Left),
        ] {
            backend
                .send_mouse(MouseEvent {
                    x: marks_start,
                    y: marks_row,
                    kind,
                    mods: KeyMods::NONE,
                })
                .unwrap();
        }
        assert_eq!(
            reading(&backend),
            Some(("rq_fedcba".into(), "rq_0a1b2c".into())),
            "clicking `Codex ←1` in Border titlebar mode should open Agent conversations"
        );

        // Clicking a non-mark cell on the same border focuses the pane without opening
        // conversations.
        backend.dispatch(Msg::CloseAgentConversations).unwrap();
        backend.dispatch(Msg::FocusPane(source_id)).unwrap();
        backend.render();
        for kind in [
            MouseKind::Down(MouseButton::Left),
            MouseKind::Up(MouseButton::Left),
        ] {
            backend
                .send_mouse(MouseEvent {
                    x: marks_start - 1,
                    y: marks_row,
                    kind,
                    mods: KeyMods::NONE,
                })
                .unwrap();
        }
        assert_eq!(reading(&backend), None);
        assert_eq!(backend.state().focused_pane(), Some(target_id));

        // With agent names off, the title keeps only the request marks, still a link.
        backend.state_mut().config.pane.show_agent_names = false;
        backend.render();
        let unnamed = backend.capture_frame().plain_text();
        assert!(!unnamed.contains("Codex ←1"), "{unnamed}");
        let (mark_x, mark_row) = unnamed
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                let byte = line.find("←1")?;
                Some((
                    unicode_width::UnicodeWidthStr::width(&line[..byte]) as u16,
                    row as u16,
                ))
            })
            .unwrap_or_else(|| panic!("expected the request mark alone:\n{unnamed}"));
        for kind in [
            MouseKind::Down(MouseButton::Left),
            MouseKind::Up(MouseButton::Left),
        ] {
            backend
                .send_mouse(MouseEvent {
                    x: mark_x,
                    y: mark_row,
                    kind,
                    mods: KeyMods::NONE,
                })
                .unwrap();
        }
        assert_eq!(
            reading(&backend),
            Some(("rq_fedcba".into(), "rq_0a1b2c".into()))
        );
        backend.dispatch(Msg::CloseAgentConversations).unwrap();
        backend.state_mut().config.pane.show_agent_names = true;

        {
            let state = backend.state_mut();
            state.config.pane.titlebar = crate::pane::chrome::PaneTitlebarMode::Bar;
        }

        // Moving the same incarnation onto a published row keeps both the request link and the
        // title-mark association intact.
        {
            let state = backend.state_mut();
            let target_pane =
                crate::pane::lifecycle::find_pane_mut(state, target_id).expect("target pane");
            let row: crate::session::protocol::PublishedRow =
                serde_json::from_value(serde_json::json!({
                    "id": "codex-slot",
                    "publisher": "sessions",
                    "kind": "agent",
                    "title": "Codex",
                    "status": "working",
                    "active": true
                }))
                .expect("published row");
            let key = crate::session::protocol::RowKey::new("sessions", "codex-slot");
            target_pane.terminal.published_rows.push(row);
            target_pane.agents[0].reference.slot = Some(key);
        }
        assert_eq!(
            pane_for_agent_request(backend.state(), "rq_0a1b2c"),
            Some(target_id)
        );
        assert_eq!(
            most_recent_request_for_pane(
                backend.state(),
                crate::pane::lifecycle::find_pane(backend.state(), target_id).unwrap(),
            )
            .as_deref(),
            Some("rq_0a1b2c")
        );

        // Replacing `codex-2` (incarnation 1) with `codex-3` (incarnation 2) in the same pane
        // disconnects the old request from the new agent: hovering it must not breathe the pane,
        // and clicking the new Codex's title mark (plain `Codex`: the only live one) must focus
        // the pane instead of opening `codex-2`'s conversation.
        backend.dispatch(Msg::CloseAgentConversations).unwrap();
        {
            let state = backend.state_mut();
            let target_pane =
                crate::pane::lifecycle::find_pane_mut(state, target_id).expect("target pane");
            target_pane.terminal.published_rows.clear();
            let mut replacement = AgentRef::for_test(target_id, 1, None);
            replacement.incarnation = 2;
            let mut record = AgentRecord::from(replacement);
            record.handle = Some("codex-3".into());
            target_pane.agents = vec![record];
        }
        backend
            .dispatch(Msg::PaneLinkHover(
                source_id,
                Some((
                    TerminalLinkKind::Custom(AGENT_REQUEST_LINK_TAG),
                    "rq_0a1b2c".into(),
                )),
            ))
            .unwrap();
        assert_eq!(backend.state().hovered_link_target(), None);

        backend.render();
        let text = backend.capture_frame().plain_text();
        let (click_x, click_y) = text
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                assert!(
                    !line.contains("Codex 3"),
                    "a lone live Codex is not numbered"
                );
                let byte = line.find("Codex")?;
                let col = unicode_width::UnicodeWidthStr::width(&line[..byte]);
                Some((col as u16 + 1, row as u16))
            })
            .unwrap_or_else(|| panic!("expected `Codex` title mark in frame:\n{text}"));
        for kind in [
            MouseKind::Down(MouseButton::Left),
            MouseKind::Up(MouseButton::Left),
        ] {
            backend
                .send_mouse(MouseEvent {
                    x: click_x,
                    y: click_y,
                    kind,
                    mods: KeyMods::NONE,
                })
                .unwrap();
        }
        assert_eq!(reading(&backend), None);
        assert_eq!(backend.state().focused_pane(), Some(target_id));
    }

    #[test]
    fn title_agent_marks_under_resize_strip_match_rendered_cells_across_titlebar_modes() {
        crate::test_support::on_large_stack(check_title_agent_marks_under_resize_strip);
    }

    fn check_title_agent_marks_under_resize_strip() {
        use crate::control::{AgentRequestState, AgentRequestSummary};
        use crate::pane::chrome::{PaneBorderMode, PaneTitlebarMode};
        use crate::session::protocol::{AgentRecord, AgentRef, DetectedAgentState};
        use crate::state::Pane;
        use tui_lipan::CapStyle;
        use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};

        let mut backend = ready_app_backend();
        let (left_id, top_right_id, bottom_right_id) = {
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            let left = state.focused_pane().expect("initial pane");
            if let Some(pane) = crate::pane::lifecycle::find_pane_mut(state, left) {
                pane.opening = false;
                pane.terminal_active = true;
                pane.terminal.detected_agent = Some(detected_agent(
                    "claude",
                    "Claude Code",
                    DetectedAgentState::Idle,
                ));
                let mut record = AgentRecord::from(AgentRef::for_test(left, 1, None));
                record.handle = Some("claude-1".into());
                pane.agents.push(record);
            }
            // Three tiled panes in dwindle: left, top-right, bottom-right. Bottom-right sits
            // directly under top-right, so a horizontal split-resize strip overlays its titlebar.
            let top_right = left + 1;
            let mut top_pane = Pane::new(top_right, 1000, tui_lipan::FloatRect::default());
            top_pane.opening = false;
            top_pane.terminal_active = true;
            state.current_mut().workspaces[0].panes.push(top_pane);
            crate::layout::tiling::append_tiled_window(
                &mut state.current_mut().workspaces[0],
                top_right,
            );

            let bottom_right = left + 2;
            let mut bottom_pane = Pane::new(bottom_right, 1000, tui_lipan::FloatRect::default());
            bottom_pane.opening = false;
            bottom_pane.terminal_active = true;
            bottom_pane.title = "worker".into();
            bottom_pane.terminal.detected_agent = Some(detected_agent(
                "codex",
                "Codex",
                DetectedAgentState::Working,
            ));
            let mut record = AgentRecord::from(AgentRef::for_test(bottom_right, 1, None));
            record.handle = Some("codex-1".into());
            bottom_pane.agents.push(record);
            state.current_mut().workspaces[0].panes.push(bottom_pane);
            crate::layout::tiling::append_tiled_window(
                &mut state.current_mut().workspaces[0],
                bottom_right,
            );

            state.attachment.agent_requests.push(AgentRequestSummary {
                id: "rq_0a1b2c".into(),
                root: "rq_fedcba".into(),
                conversation: None,
                parent: None,
                from: Some(AgentRef::for_test(left, 1, None)),
                from_label: Some("Claude Code".into()),
                from_handle: Some("claude-1".into()),
                to: AgentRef::for_test(bottom_right, 1, None),
                to_label: Some("Codex".into()),
                to_handle: Some("codex-1".into()),
                from_address: None,
                no_reply: false,
                state: AgentRequestState::Active,
                reason: None,
                response_source: None,
                response_complete: None,
                response_truncated: None,
                created_at_unix_ms: 1000,
                updated_at_unix_ms: 1000,
                delivery: None,
                delivered_at_unix_ms: Some(1000),
                to_session: None,
                earlier_evicted: false,
            });
            (left, top_right, bottom_right)
        };
        let _ = top_right_id;

        let click = |backend: &mut TestBackend<AppRoot>, x: u16, y: u16| {
            for kind in [
                MouseKind::Down(MouseButton::Left),
                MouseKind::Up(MouseButton::Left),
            ] {
                backend
                    .send_mouse(MouseEvent {
                        x,
                        y,
                        kind,
                        mods: KeyMods::NONE,
                    })
                    .unwrap();
            }
        };
        let reading = |backend: &TestBackend<AppRoot>| {
            let view = backend.state().agent_conversations.as_ref()?;
            Some((view.open.clone()?, view.message.as_ref()?.request.clone()))
        };

        let cases = [
            (
                "border+merged (seam, inline)",
                PaneTitlebarMode::Border,
                PaneBorderMode::Merged,
                CapStyle::Padded,
                "worker",
            ),
            (
                "border+merged truncated (seam, inline)",
                PaneTitlebarMode::Border,
                PaneBorderMode::Merged,
                CapStyle::Padded,
                "a-very-long-pane-title-that-must-truncate-before-the-agent-marks",
            ),
            (
                "border+dividers (divider, inline)",
                PaneTitlebarMode::Border,
                PaneBorderMode::Dividers,
                CapStyle::Padded,
                "worker",
            ),
            (
                "integrated+merged+padded (seam, 2-cell right pad)",
                PaneTitlebarMode::Integrated,
                PaneBorderMode::Merged,
                CapStyle::Padded,
                "worker",
            ),
            (
                "integrated+merged+half (seam, cap inside the right junction)",
                PaneTitlebarMode::Integrated,
                PaneBorderMode::Merged,
                CapStyle::Half,
                "worker",
            ),
            (
                "integrated+separate+padded (in-frame, 2-cell right inset)",
                PaneTitlebarMode::Integrated,
                PaneBorderMode::Separate,
                CapStyle::Padded,
                "worker",
            ),
            (
                "border+separate (in-frame BorderLabels, 2-cell right inset)",
                PaneTitlebarMode::Border,
                PaneBorderMode::Separate,
                CapStyle::Padded,
                "worker",
            ),
            (
                "bar+separate (in-frame bar, 1-cell right pad)",
                PaneTitlebarMode::Bar,
                PaneBorderMode::Separate,
                CapStyle::Padded,
                "worker",
            ),
        ];

        for (label, titlebar, border_mode, title_style, title_text) in cases {
            {
                let state = backend.state_mut();
                state.config.pane.titlebar = titlebar;
                state.config.pane.border_mode = border_mode;
                state.config.pane.title_style = title_style;
                let pane = crate::pane::lifecycle::find_pane_mut(state, bottom_right_id).unwrap();
                pane.title = title_text.into();
            }
            backend.dispatch(Msg::CloseAgentConversations).unwrap();
            backend.dispatch(Msg::FocusPane(left_id)).unwrap();
            backend.render();

            let text = backend.capture_frame().plain_text();
            let marks = "Codex ←1";
            let (col_start, col_end, row) = text
                .lines()
                .enumerate()
                .find_map(|(row, line)| {
                    let byte = line.find(marks)?;
                    let start = unicode_width::UnicodeWidthStr::width(&line[..byte]) as u16;
                    let width = unicode_width::UnicodeWidthStr::width(marks) as u16;
                    Some((start, start + width, row as u16))
                })
                .unwrap_or_else(|| panic!("[{label}] expected `{marks}` in frame:\n{text}"));

            // First and last cell of the visible marks open Agent conversations through the strip.
            for hit_x in [col_start, col_end - 1] {
                backend.dispatch(Msg::CloseAgentConversations).unwrap();
                backend.dispatch(Msg::FocusPane(left_id)).unwrap();
                backend.render();
                click(&mut backend, hit_x, row);
                assert_eq!(
                    reading(&backend),
                    Some(("rq_fedcba".into(), "rq_0a1b2c".into())),
                    "[{label}] clicking visible mark cell ({hit_x}, {row}) (span {col_start}..{col_end}) should open conversation:\n{text}"
                );
            }

            // Immediately before the marks is the separator inside the title: must focus the pane
            // without opening Agent conversations. Immediately after the marks must also never open
            // Agent conversations (even when it sits on the right inset/border cell).
            for (miss_x, in_title) in [(col_start - 1, true), (col_end, false)] {
                backend.dispatch(Msg::CloseAgentConversations).unwrap();
                backend.dispatch(Msg::FocusPane(left_id)).unwrap();
                backend.render();
                click(&mut backend, miss_x, row);
                assert_eq!(
                    reading(&backend),
                    None,
                    "[{label}] clicking non-mark cell ({miss_x}, {row}) (span {col_start}..{col_end}) must not open conversation:\n{text}"
                );
                if in_title {
                    assert_eq!(
                        backend.state().focused_pane(),
                        Some(bottom_right_id),
                        "[{label}] clicking non-mark title cell ({miss_x}, {row}) should focus bottom pane"
                    );
                }
            }

            // Prove a resize strip actually sits over these marks: dragging from the first mark
            // cell resizes the split instead of opening Agent conversations or focusing the pane.
            backend.dispatch(Msg::CloseAgentConversations).unwrap();
            backend.dispatch(Msg::FocusPane(left_id)).unwrap();
            backend.render();
            for (y, kind) in [
                (row, MouseKind::Down(MouseButton::Left)),
                (row + 1, MouseKind::Drag(MouseButton::Left)),
                (row + 1, MouseKind::Up(MouseButton::Left)),
            ] {
                backend
                    .send_mouse(MouseEvent {
                        x: col_start,
                        y,
                        kind,
                        mods: KeyMods::NONE,
                    })
                    .unwrap();
            }
            assert_eq!(
                reading(&backend),
                None,
                "[{label}] dragging the strip over the marks must not open Agent conversations"
            );
            assert_eq!(
                backend.state().focused_pane(),
                Some(left_id),
                "[{label}] dragging the strip over the marks must not steal focus"
            );
            let shifted_row = backend
                .capture_frame()
                .plain_text()
                .lines()
                .position(|line| line.contains(marks))
                .expect("marks should still be visible after drag")
                as u16;
            assert_eq!(
                shifted_row,
                row + 1,
                "[{label}] dragging from the marks cell should resize the split down by one row"
            );
            // Drag back so later cases start from the same balanced split.
            for (y, kind) in [
                (shifted_row, MouseKind::Down(MouseButton::Left)),
                (row, MouseKind::Drag(MouseButton::Left)),
                (row, MouseKind::Up(MouseButton::Left)),
            ] {
                backend
                    .send_mouse(MouseEvent {
                        x: col_start,
                        y,
                        kind,
                        mods: KeyMods::NONE,
                    })
                    .unwrap();
            }
        }
    }
}
