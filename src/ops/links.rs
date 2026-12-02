//! User-selected opening policy shared by terminal clicks and hint mode.
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use tui_lipan::TerminalLinkKind;
use tui_lipan::prelude::*;
use tui_lipan::utils::hints::PathPosition;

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
        if url.scheme() == "file"
            && let Some(opener) = PathLinks::for_pane(&ctx.state, source).remote_url(&url)
        {
            return match opener {
                Ok(opener) => open_with(ctx, source, text, opener, None, None),
                Err(error) => failed(ctx, error),
            };
        }
        let file = if url.scheme() == "file" {
            match url
                .to_file_path()
                .ok()
                .and_then(|path| path.into_os_string().into_string().ok())
            {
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

/// Open a link a pane activated, by what the terminal recognized it as.
pub(crate) fn activate(
    ctx: &mut Context<AppRoot>,
    source: PaneId,
    kind: TerminalLinkKind,
    text: &str,
) -> Update {
    match kind {
        TerminalLinkKind::Path => open_path(ctx, source, text),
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
        let file_url = url::Url::from_file_path(scratch.path().join("file with space"))
            .unwrap()
            .to_string();
        std::fs::create_dir(scratch.path().join("src")).unwrap();
        std::fs::write(scratch.path().join("src/main.rs"), "").unwrap();
        let path = "./src/main.rs:12:3";
        for (text, hint, clicked) in [
            (dangerous, None, TerminalLinkKind::Url),
            (dangerous, Some(HintKind::Url), TerminalLinkKind::Url),
            (file_url.as_str(), None, TerminalLinkKind::Hyperlink),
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
}
