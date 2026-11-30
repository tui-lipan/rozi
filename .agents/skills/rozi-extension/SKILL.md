---
name: rozi-extension
description: >-
  Build and modify Rozi extensions using extension.toml, structured commands,
  supervised services, and the public pick, publish, notify, subscribe, and
  run-action interfaces. Use when creating, debugging, testing, or documenting
  an out-of-process Rozi extension.
---

# Rozi extension authoring

Build against the public manifest, environment, and `rozi` CLI. Never import Rozi Rust modules or
reach into its state files.

## Start here

```bash
rozi extensions new my-extension
cd my-extension
rozi extensions check .
rozi extensions install --link .
rozi run-action reload-extensions
rozi run-action my-extension.hello
```

Treat every `Hint` row from `check` (`hints` in `--json`) as a bug even when the status is
`loaded`. Model new work on `examples/extensions/hello` (command and picker),
`project-status` (service, subscribe/publish, per-host state), and `agent-board` (agents, stream tab).
Both services use `active-session` placement. Each example has Python tests that stub `rozi`.

A normal extension is an independent directory:

```text
my-extension/
├── extension.toml
├── bin/
│   ├── command
│   └── service
└── README.md
```

`extension.toml` declares identity and what Rozi launches. Runtime UI and behavior belong to the
control protocol.

## Manifest contract

```toml
[extension]
id = "git-tools"
title = "Git tools"
description = "Branch and worktree workflows"
version = "0.1.0"
api = 1

# Optional: register foreground executable basenames that manage their own splits. This is static
# policy compiled by Rozi at load time; no extension process receives navigation keys.
[[navigation_targets]]
name = "vim"
programs = ["vim", "nvim", "view", "vimdiff"]

# Optional: propose a key for an explicitly extension-bindable core action. User bindings and core
# defaults win; conflicts remain visible but do not invalidate the extension.
[[suggested_keybindings]]
action = "smart-focus-left"
key = "ctrl-h"

[[commands]]
id = "branches"
label = "Branches…"
exec = ["python", "{extension_dir}/bin/git_tools.py", "branches"]
# Optional: suggested chord, written as the steps inside the reserved <prefix> x space.
key = "b"
# Optional: start out of the command palette; the extension lists it with `rozi show-command`
# when it applies, and takes it out with `rozi hide-command`.
hidden = false

# Optional: open clicked links and uppercase hints through a process command.
[[commands]]
id = "open-url"
exec = ["python", "{extension_dir}/bin/git_tools.py", "open-url"]

[[link_handlers]]
schemes = ["http", "https"]
command = "open-url"

# Optional: rows or submenus in the right-click menus of panes and empty workspaces.
[[context_menus]]
name = "tools"
label = "Git"
on = ["pane", "empty-workspace"]
entries = [{ label = "Branches", command = "branches" }]

# Optional: settings this extension understands, at their defaults. Users override them in
# [extensions.git-tools]; the merged result arrives as JSON in ROZI_EXTENSION_CONFIG.
[settings]
protected = ["main", "master"]
confirm = true
# The table form also says how the tab settings picker shows a setting.
sort = { default = "recent", label = "Sort by", choices = ["recent", { value = "name", label = "Name" }] }

[[services]]
name = "watch"
exec = ["python", "{extension_dir}/bin/git_tools.py", "service"]
cwd = "."
restart = "on-failure"

# Optional: teach Rozi to recognize a coding-agent CLI in a pane and read its state.
[[agents]]
id = "mytool"
label = "My Tool"
match = { names = ["mytool"], paths = ["@acme/mytool"] }

[[agents.states]]
state = "blocked"
screen = { any_of = ["approve? (a/d)"] }

# Optional: contribute a sidebar tab. Launcher form shown; a command form takes
# command/interval/group_prefix instead of entries.
[[sidebar_tabs]]
name = "agents"
label = "Agents"
entries = [
  { label = "rozi", group = "claude", run = "cd ~/Projects/rozi && claude" },
]
# Optional: declared settings this tab offers in its settings picker (Ctrl+E in Sidebar tabs).
settings = ["sort", "confirm"]
```

- Keep the extension `id` stable. IDs match `[a-z0-9_-]+`; do not derive identity from the
  installation directory.
- Use the API generation printed in current docs/scaffolds. An absent or different generation is
  incompatible and contributes nothing.
- `[[navigation_targets]]` names must match `[a-z0-9_-]+`. Programs are executable basenames, not
  paths. Enabled targets augment built-ins only when the user omitted `[navigation] editors`; an
  explicit list, including `[]`, replaces every built-in and extension target. Declarations are
  data only and never put an extension process on the input path.
- `[[suggested_keybindings]]` may target only the documented extension-bindable actions. User
  configuration (including an explicit unbind) and core defaults win. Identical suggestions
  deduplicate; different actions proposed for the same free key both become visible conflicts.
  Suggestions are resolved at load time and never put extension code on the input path.
- Use `exec = ["program", "arg"]` for direct, argument-preserving execution.
- Use `shell = "…"` only when shell syntax is intentional. Never put a shell command string in
  `exec`.
- A command declares exactly one of `exec`, `shell`, or `send`.
- `[[link_handlers]]` takes nonempty URI `schemes` and a local `command` ID naming a process
  command in the same manifest. It invokes that command with the context in
  `docs/configuration.md#links-handlers`, retaining settings, generation, and placement.
  User handlers precede extension declarations. Invalid handlers invalidate the whole extension.
  This requires the `extension-link-handlers` capability from `rozi api describe`.
- `[[context_menus]]` takes `command`, `entries`, or `stream = true` with a process `command`; rows run
  only this extension's commands, with the clicked pane in `ROZI_SOURCE_PANE` and the selection in
  `ROZI_SELECTION`. Stream rows come from `rozi menu publish`, and the chosen row's ID arrives in
  `ROZI_MENU_ENTRY`: look it up, never run it. Needs the `context-menus` capability. Format in
  `docs/writing-extensions.md#context-menus`.
- `[[actions]]` run in the session they are deployed to, for `rozi invoke`: JSON arguments on stdin
  and one JSON result on stdout, each checked against the required `args_schema` and `result_schema`.
  Use one instead of a command when the caller needs an answer. Limits and the process contract are
  in `docs/writing-extensions.md#actions`.
- A service declares exactly one of `exec` or `shell`; restart is `on-failure` (default), `always`,
  or `never`.
- `{extension_dir}` is the only substitution in direct argv, and it is also substituted into a
  `[[sidebar_tabs]]` `command`, entry action, and `on_click` — a tab is neither a command nor a
  service, so nothing else would tell it where its own program lives. Generic `$VAR`, `${VAR}`, and
  `%VAR%` expansion does not occur in argv.
- `./` and `../` executable paths resolve from the extension directory. Commands run in the focused
  pane's live cwd. Services default to the extension directory; a relative service `cwd` resolves
  there.
- `[[agents]]` is declarative data, not a process: no exec, no environment, no path resolution. Ids
  are namespaced `<extension>.<id>`, so an extension can add an agent but never replace a built-in
  one. Rules are evaluated by precedence (blocked, working, idle, unknown), not declaration order;
  scope a `working` rule to `footer` or a transcript quoting its own hints reads as a live run. Full
  format in `docs/agents.md`. Publish rows with `rozi publish --kind agent` instead when the
  program knows its own agents' state.
- `[[sidebar_tabs]]` takes the launcher, command, and stream forms `[sidebar]` tab tables accept.
  Ids are namespaced `<extension>.<name>`, so a tab can only be added,
  never substituted for a built-in one, and a `config.toml` tab of the same id wins. Out-of-range
  values are clamped silently here rather than warned about. Full format in `docs/extensions.md`.
- A user may drag an extension tab anywhere; that placement is persisted and survives the extension
  being disabled, failing to load, removed, or reinstalled. `suggested_location` can propose an initial dock and one-based panel; user placement wins. Named `[[sidebar_presets]]` require explicit user application through the tab manager.
- A tab's processes receive the same `ROZI_EXTENSION*` environment a command does, settings
  included.
- A command tab runs in the focused pane's working directory and re-lists when that changes. Its
  cached rows belong to the directory they were collected in and are dropped when the pane moves, so
  never treat one poll's output as still on screen later.
- Every line a command tab prints is a clickable row unless it starts with `group_prefix`, which
  makes it an inert section header. Print status and empty-state lines with the prefix, or clicking
  one types it into the user's shell.
- `on_click` `send` may substitute `{line}`; `run`, `popup`, and `exec` receive the clicked row in
  `ROZI_ROW` instead and reject `{line}`, the same bargain tree actions make with `ROZI_FILE`. Quote
  `"$ROZI_ROW"`: a row is command output and must never compose a command line. Send no trailing
  newline unless a stray click should execute.
- `[settings]` values are strings, integers, booleans, or string lists. Read them from
  `ROZI_EXTENSION_CONFIG` (compact JSON, `{}` when none are declared), never from a file the
  extension writes into its own directory. A user's unknown key, wrong type, or unknown choice is
  reported and ignored, so always code against your declared default being present.
- A setting may be a table, `{ default, label, description, choices, min, max }`; the value your
  processes receive is the same. A tab's `settings` list offers declared, non-list settings in the
  tab settings picker, which writes `[extensions.<id>]` exactly as a hand edit would: services
  restart and command tabs see the new value on their next run. Do not store per-tab state for it.
- A command's `key` is a suggestion inside `<prefix> x`, never a bare key and never the held
  modifier. It loses to any existing binding, including a chord it merely extends, and losing is
  a warning rather than a failure. Do not assume it was granted.
- Any invalid command, service, agent, sidebar tab, navigation target, suggested keybinding, or
  setting invalidates the whole extension atomically. A valid suggestion that merely conflicts
  remains inactive without invalidating the extension.
- A non-zero exit from a command raises Rozi's own error toast. If the program already called
  `rozi notify`, exit 0 — otherwise the user gets the specific message and a vaguer duplicate.
- Extensions install under the data directory (`${XDG_DATA_HOME:-~/.local/share}/rozi/extensions`),
  not beside `config.toml`, and that data directory must stay owner-only or Rozi refuses to start.
  `rozi extensions list` names the directory it scanned when it finds nothing.
- Disable an installed extension with `[extensions] disabled = ["git-tools"]` in `config.toml`.
- Extension API 1 is frozen: manifest keys, id namespacing, the `ROZI_EXTENSION*` variables, the
  control commands, atomic validity, the `<prefix> x` chord space, and `schema_version: 1`
  diagnostics. Rozi may add keys inside API 1; anything that would break a working manifest needs
  `api = 2`. Do not rely on behavior that is not in `docs/extensions.md` or `docs/control.md`.

Manifest command `branches` under extension `git-tools` becomes `git-tools.branches`. Invoke it with:

```bash
rozi run-action git-tools.branches
```

Bind the same public ID:

```toml
[keys]
"git-tools.branches" = "g"
```

## Placement

Add `placement` to run a contribution on the host of an attached session instead of the client:

```toml
[[services]]
name = "watch"
exec = ["python3", "./bin/watch.py"]
placement = "each-host"   # client | active-session | each-host | each-session
```

- Commands and command tabs take `client` or `active-session`; services take all four. `send`
  commands and launcher tabs take none.
- A placed program is a bare `PATH` name on the host or a `./` path inside the extension; an
  absolute path, `~`, or `../` is invalid. A placed service `cwd` is relative to the extension.
- It runs from a verified snapshot of the extension's files; `ROZI_EXTENSION_DIR` and
  `{extension_dir}` name that snapshot on the host. Never write into it.
- It reaches the client only through `ROZI_BIN`/`ROZI_SOCKET`, carrying
  `ROZI_EXTENSION_CREDENTIAL`, which the CLI sends for you. Never log or forward it. It ties
  requests to the host and generation; it does not separate processes of the same user there.
- Pane commands apply only while a session on its own host (and session, for `active-session`
  and `each-session`) is on screen: `list-panes` returns nothing otherwise, others fail with
  `out-of-scope`. Code for that case rather than treating it as an error.
- `session_scope = "attached"` on an `each-host` or `each-session` service also lets it run
  `rozi list-panes --scope attached` and publish into those sessions off screen, with `ROZI_PANE` and
  `ROZI_SESSION_INSTANCE` set on the `rozi publish` process. Key panes by session instance and pane
  ID, check `on_screen`, and never type or capture off screen. It starts only on a host whose Rozi
  offers `attached-session-scope`; `min_rozi` checks only the client.
- `run-action` works only for the extension's own `active-session` commands. Anything that could
  start a process on the client fails with `not-permitted`.
- `platforms` is checked on each host; a missing program, an old host Rozi, or an unreachable host
  makes the contribution unavailable with a reason. Nothing falls back to the client.
- Diagnose with `rozi extensions status`, `rozi extensions list --verbose`, and
  `rozi extensions logs <ID>`, which prints what the extension's commands, services, and placed
  processes printed. A placed process logs on its own host, so run `logs` there.
- Set `min_rozi` to a release with the `remote-extension-runtime` and `extension-state-dir`
  capabilities.

## Environment

Every extension command and service receives:

- `ROZI_EXTENSION`: stable manifest ID.
- `ROZI_EXTENSION_DIR`: absolute lexical installation directory.
- `ROZI_EXTENSION_STATE_DIR`: private directory for files the extension keeps, one per extension
  ID and machine, created before launch. It is never snapshotted or copied; placed processes get
  the host's. It survives update, reload, disable, and remove; only `remove --purge` deletes it.
- `ROZI_EXTENSION_CONFIG`: merged settings as compact JSON.
- `ROZI_EXTENSION_GENERATION`: opaque runtime fencing token.
- `ROZI_BIN`: the matching running Rozi executable when control is available.
- `ROZI_SOCKET`: the current UI endpoint when control is available.

All processes of an extension on a machine share the state directory, `each-session` instances
included: lock or write atomically (temp file + rename), and namespace per session with
`ROZI_SESSION_NAME` (client exec commands, link handlers and command tabs, plus `active-session`
and `each-session` placements; empty with no session). Never write state into the extension
directory or invent a config directory; settings come only from `ROZI_EXTENSION_CONFIG`. In tests,
point `ROZI_EXTENSION_STATE_DIR` at a temp directory.

Call `${ROZI_BIN:-rozi}` conceptually, but preserve argv in real code: read `ROZI_BIN` and pass it as
the program to the process API. Do not open `ROZI_SOCKET` directly; the `rozi` CLI bridge handles
Unix sockets and Windows named pipes correctly.

Generation fencing is automatic. Do not copy tokens, recreate current state manually, or retry a
rejected stale generation. Open pickers, subscriptions, and published rows are owned by the
extension generation and close when that generation retires.

## Command or service

```text
command
    invoked behavior, normally short-lived

service
    long-running supervised behavior reacting to events/state
```

Use `[[services]]` instead of daemonizing, backgrounding, or implementing a restart loop. A service
should remain alive while healthy and let Rozi enforce its restart policy.

## Runtime primitives

Use the public binary from `ROZI_BIN`.

### Pick

Plain labels:

```bash
printf '%s\n' main feature/x | rozi pick --title Branch
```

Use `rozi pick --json` for groups, descriptions, disabled/active rows, actions, input prompts, empty
copy, or live refresh. The first stdin line contains request metadata and optional rows; later lines
replace the complete row set:

```json
{"title":"Branches","empty":"No branches","actions":[{"id":"new","key":"ctrl-n","label":"new","prompt":{"title":"New branch","placeholder":"feat/…"}}],"rows":[{"id":"main","label":"main","group":"Current","active":true},{"id":"old","label":"old","disabled":"protected"}]}
```

Read `{"selected":"main"}`, `{"action":"new","input":"feat/x","selected":"main"}`, or
`{"cancelled":true}` from stdout. An action stays open unless it declares `"close":true`; send a new
`{"rows":[…]}` line after mutation to refresh in place. Bind a delete, remove, or kill action to
`ctrl-k` with `"confirm":true`, matching the built-in pickers.

For related lists, declare `"tabs":[{"id":"branches","label":"Branches"},{"id":"tags"}]` and send
each tab's rows as `{"tab":"tags","rows":[…]}`. Opening `rows` fill the tab named by `"tab"`, or the
first. Each tab keeps its own filter. Replies from a tabbed picker carry `"tab"`, and a bare
`{"tab":"tags"}` reports a switch, so load expensive tabs lazily on their first switch. Row IDs only
need to be unique within a tab. Actions are shared by every tab; read `tab` to act on the right one.

A picker holds 512 rows and filters them itself. For a longer list, set `"report_query":true`,
read `{"query":"…","query_seq":N}` (with `"tab"` in a tabbed picker) on each change, and reply with
`{"query_seq":N,"rows":[…]}` holding the best matches for that text. Always echo `query_seq`: rozi
drops an answer older than the latest text, which is what keeps a slow search from replacing a
newer one's rows. Rows of such a picker are shown in the order sent and the highlight starts on the
first, so rank them best match first. Send the default rows again for an empty query. This requires the
`pick-query-events` capability from `rozi api describe`; an older rozi reports nothing, so keep the
unfiltered rows useful.

### Publish

Keep `rozi publish` open, write replacement activity snapshots, and read activations:

```json
{"rows":[{"id":"job-1","title":"Run tests","status":"working","active":true}]}
{"activate":"job-1"}
```

Use stable row IDs. An empty row list or closed stream withdraws the rows.

- Rows are activities by default: they appear in Activity, but not in the Agents view or
  `rozi agents`, and do not keep the host awake. Declare `rozi publish --kind agent` only when
  each row is an agent's run or conversation. Never infer it from whether rozi detects an agent
  in the pane, and never use `rozi status` to make something an agent.
- Each extension has one publisher identity per pane (`<extension>`). A restarted stream replaces
  its own earlier one. Give each additional publisher of the extension in the same pane a
  `--name` (identity `<extension>.<name>`); it never affects other publishers' rows.
- `active` and row IDs are per publisher; another publisher in the pane may reuse an ID.
- A service without `ROZI_PANE` publishes into the pane focused when the stream opens, which is
  often an agent's pane. Set `ROZI_PANE` when the rows belong somewhere specific.

### Notify

```bash
rozi notify "tests failed" --title Build --level error
```

Notify failures and useful off-screen outcomes, not successful state already visible in a picker.

### Subscribe

```bash
rozi subscribe pane-status-changed pane-exited config-reloaded
```

Read newline-delimited `{"event":"pane-status-changed","data":{…}}` objects until the stream
closes. Event fields live under `data`, not at the top level. An empty event list subscribes to all
events.

### Run actions and panes

```bash
rozi run-action reload-extensions
rozi run-action git-tools.branches
rozi split --cwd /project --focus --argv ssh -- devbox
```

`run-action` uses stable built-in, config-command, or extension IDs. Prefer
`split --argv PROGRAM [ARG...]` for pane processes; place pane options before `--argv` because it
consumes the rest. Use a positional command line only when shell syntax is intentional. Popup
commands remain command lines.

## Development loop

```bash
rozi extensions new my-extension
cd my-extension
rozi extensions check .
rozi extensions install --link .
rozi run-action reload-extensions
rozi extensions list --verbose
rozi run-action my-extension.hello
```

Use `rozi extensions install <SOURCE>` for a local directory or Git HTTPS/SSH URL. Rozi owns the
installed copy or clone. Use `--link <PATH>` only for a development checkout that should remain
user-owned. Update a Rozi-managed Git clone with `rozi extensions update <ID>` and remove any
installation with `rozi extensions remove <ID>`. Linked and copied local extensions do not update
from their original source.

## Debug failures

- Unsupported API: use the generation documented by the running Rozi; do not guess compatibility.
- Invalid or duplicate ID: fix the manifest; IDs are stable namespaces and duplicates are atomic
  failures.
- Executable/path missing: inspect resolved argv and cwd in `rozi extensions check PATH`.
- Service restart loop: run its resolved argv manually with the documented cwd/env keys, then use
  `restart = "never"` while diagnosing if repeated runs are harmful.
- Generation rejected or stream closed after reload: exit; the process belongs to a retired
  generation.
- Command absent: check validation, `rozi extensions list --verbose`, disabled configuration, and
  then reload.
- No shortcut: commands are keyless by default; invoke the public ID or add `[keys]`.
- Manifest became invalid: the old valid generation is retired on reload; repair and reload again.

## Trust and portability

An installed extension is trusted local executable code. Rozi validates declarations and lifecycle
ownership; it does not sandbox code or enforce capability permissions. A placed process on another
host is the exception that is confined: the client admits its requests by placement, so the host as
a whole cannot act on the client beyond what its placed processes together may do.

- Prefer structured argv and standard process APIs.
- Avoid shell unless pipelines/redirection are required; never assume `/bin/sh`.
- Treat spaces and Unicode in installation/cwd paths as normal.
- Do not hard-code `/tmp`, `/home`, socket paths, or Rozi's binary path.
- Detect optional tools (`git`, `gh`, `docker`, `ssh`, Python) and report their absence clearly.
- Python launcher names differ (`python3`, `python`, `py -3`); document and test the chosen spelling.
- Use machine-readable external-tool output rather than parsing presentation text.

## Gallery screenshots

Discover's website shows the images listed in `[extension] screenshots`. Capture them with
`scripts/screenshot.sh`, which runs an isolated rozi at exactly 160x50 cells and saves
`rozi capture-ui --scale 2` as a 16:10 WebP, from a scene script kept in the extension repository.
Read [screenshots.md](screenshots.md) before writing a scene: it covers staging fake data, stubbing
agent CLIs and daemons, and what to check before committing the image.

## Completion checklist

- [ ] `rozi extensions check .` succeeds and shows intended IDs, argv, cwd, and injected environment.
- [ ] Commands work from a path containing spaces and Unicode.
- [ ] Missing optional executables produce a concise notification/error.
- [ ] Picker cancellation, input actions, disabled rows, and refresh behave correctly.
- [ ] Services use supervision, bounded polling, and clean stream shutdown.
- [ ] Runtime-affecting reload retires old streams; metadata-only reload preserves healthy services.
- [ ] Disable/re-enable and invalid-manifest reload behavior were tested.
- [ ] README lists dependencies, installation, invocation, and manual verification.
- [ ] A public extension lists a current screenshot captured per [screenshots.md](screenshots.md).
