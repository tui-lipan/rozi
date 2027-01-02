# Agent definitions

rozi recognizes coding-agent CLIs running in panes and shows whether each one is working, blocked,
done, failed, or idle. This page covers adding or overriding an agent definition, the full rule reference,
and the `rozi agents` commands for scripts.

## What agent detection shows

Detected agents appear in the sidebar's [Agents tab](sidebar.md#agents) and in the
[Agents view](sessions.md#go-to-an-agent), with agents in your other local sessions and on
connected hosts. The [Activity tab](sidebar.md#activity) lists things that are not agents, such as
a build that sets `rozi status`, and lists the session's agents too when its **Agents** setting is
on; see [Activities and agents](control-protocol.md#activities-and-agents).

An agent that reports its own state over [OSC 7501](terminal.md#program-status), as Claude Code
does, is usually shown in that state. When Claude finishes a turn and returns to its prompt,
a background shell such as a dev server can keep running while the agent is shown as done.

rozi ships definitions for common agent CLIs in
[`src/agent_detection/builtin.toml`](../src/agent_detection/builtin.toml). Add an `[[agents]]` entry
to `config.toml` when rozi does not recognize a tool, or override a built-in when its screen rules do
not match the version you run.

**Focus next blocked pane** jumps to the next pane waiting for input, across workspaces. The command
palette lists it only while a pane other than the focused one is blocked.

rozi needs no extension to show an agent. For Claude Code, Codex and Antigravity there are
extensions that add more: [separate rows for Claude Code conversations](#claude-code-background-sessions)
and [Codex threads](#codex-threads), and reopening your conversation when a session is restored. The
first time you focus one of these agents on Linux or macOS, rozi suggests its extension once. Click the
message to read the extension's report before you install it. To write an extension for another
agent, see [Publish state](#publish-state-instead-of-reading-the-screen).

## Open an agent

Press `Ctrl+B`, then `p` and choose **Launch pane…**. Type to filter installed agents and
saved commands on the session host. Press `Enter` to open one beside the focused pane.
You can also keep the [Launchers tab](sidebar.md#launchers) open in the sidebar.
To jump to an agent already running, use [Agents](sessions.md#go-to-an-agent).

The title shows where the program will start. Press `Ctrl+P` or click **project** to
choose a checkout from any session on this host. You can also enter the full path of a
folder, even outside Git. Press `Enter` to return to the launchers with that folder selected
for this launch. `Esc` keeps the previous folder. A launch from the worktree picker already
has a destination.

You can also right-click a pane, an empty workspace, or the background of a
[Spatial](layouts-and-panes.md#spatial) one and choose **Launch pane** to start an agent or
a saved command. It opens beside that pane in its directory, or at that spot in Spatial.
Choose **Launch pane → Choose project…** there to change the folder and keep the placement.
The scratchpad's menu does not offer it.

Highlight a launcher and press `Ctrl+E` to edit it. You can also choose **Launch pane →
Configure launchers** from the pane menu (`Ctrl+B`, then `c`).

- For an installed agent, enter just the arguments, such as `--model opus`. Single or double
  quotes group words into one argument. Backslashes are literal. Clear the field to reset.
- For a custom launcher, edit **Name** and **Command** in the same dialog. Use `Tab` or
  `Shift+Tab` to move between them. To add a launcher, press `Ctrl+N` in the picker and
  enter a name and a shell command, for example `Dev server` and `npm run dev`.
  Renaming a launcher changes its CLI ID. Update scripts that use the old ID, such as
  `custom:Review`.

Press `Ctrl+D` to duplicate the highlighted launcher. The copy opens as a new custom launcher.
For an installed agent, check the shell command before saving it. The original runs with
direct arguments and the copy runs through `command_shell`.

Press `Esc` to cancel or `Enter` to save. The picker highlights the saved launcher.
Press `Enter` again to run it. To delete a custom launcher, press `Ctrl+K` twice within three
seconds. Panes it started keep running.
For installed agents the picker shows an explicit `--model` value when available. It cannot
tell which model the agent actually uses after startup.

The editor writes the local client's config. It is available for matching local launchers in
writable sessions you own. For a remote session or a server using another config file, edit
`[agent_launch]` in the server's config directly.

### Launch from a script

Use `agents available` to find launchers on the session host. [`agents list`](#inspect-and-wait-for-agents)
shows agents already running. Pass an ID from `data.agents` to `agents launch` on the same session.

```bash
rozi --session dev agents available --format json
rozi --session dev agents launch codex --cwd ~/src/app --format json
```

`agents launch` accepts the placement options of [`split`](control.md#commands) except `--argv`.
It leaves focus where it is unless you pass `--focus`. The returned `data.id` identifies the new pane.
[Wait for the agent](#inspect-and-wait-for-agents) before sending work.

rozi looks for programs on the session server's `PATH` and in common install directories such as
`~/.local/bin`. Choose which ones to offer and how to start them in
[`[agent_launch]`](configuration.md#agent_launch).

```toml
[agent_launch]
agents = ["claude", "codex"]
custom = [{ label = "Review", command = 'claude --model sonnet "/review"' }]

[agent_launch.args]
claude = ["--model", "opus"]
```

Here `agents launch claude` passes `--model opus` directly to Claude Code.
`agents launch custom:Review` runs the separate command through `command_shell`.
Custom entries appear even when their program is missing and have their own arguments.

To open agents in a floating pane or another workspace, add a
[rule](configuration.md#rules) that matches the command.

## Add an agent

Start with a process match:

```toml
[[agents]]
id = "mycoolagent"
label = "My Cool Agent"
match = { names = ["mca"], paths = ["@acme/mca"] }
```

This is enough to list the process as an agent. rozi's [common state rules](#common-rules) then
detect typical approval prompts, spinners, and interrupt hints. Add your own state rules only when
the tool's screen has stable text that shows it is working, blocked, idle, or in a view that hides
its state:

```toml
[[agents.states]]
state = "working"
scope = "footer"
screen = { any_of = ["esc to interrupt"] }

[[agents.states]]
state = "blocked"
screen = {
  all_of = ["esc dismiss"],
  any_of = ["enter submit", "enter toggle"]
}
```

## Override a built-in agent

Give your entry the same `id` as a built-in to replace that built-in. You can omit `match` to keep
the built-in's process match while replacing its label or state rules. The override also keeps the
built-in's [native resume](#declare-native-resume-support) and
[launch prompt](#recognize-a-launch-prompt), `launch`, and `follow_ups` settings unless you set them.

## Test a definition

1. Save `config.toml`. rozi [reloads it](configuration.md#reloading) and re-runs detection.
2. Check which definition matched:

   ```bash
   rozi list-panes --format json
   ```

   The `agent` field names the matched definition. `agent_state` reports screen detection, separate
   from any status the program publishes itself.
3. Capture the actual screen and title before writing a rule:

   ```bash
   rozi capture-pane --target 3 --format json
   ```

Match text that belongs to the tool's live controls, not text that can also appear in its
transcript. Footer scope is usually safer for live status text.

rozi reports a config warning for an invalid definition or rule. An invalid rule is dropped and the
rest of its definition still loads; an invalid definition is dropped as a whole.

In a [shared session](shared-sessions.md), only the controlling client's reload updates the running
session. After updating rozi, restart running sessions to pick up its new built-in definitions.

## Match the process

| Field | Required | Meaning |
| --- | --- | --- |
| `id` | yes | Lowercase letters, digits, `-`, and `_`. |
| `label` | no | Display name. Defaults to `id`. |
| `base` | no | Apply rozi's [common rules](#common-rules). Defaults to `true`. |
| `match.names` | one match field | Executable basenames. |
| `match.paths` | one match field | Substrings of executable paths or argument tokens. |
| `launch` | no | Programs that [start the agent](#open-an-agent), tried in order. Defaults to `match.names`. Set it when one of those names is something else, such as an editor. |
| `states` | no | Screen or title rules. |
| `resume.argv` | no | Native resume command; see [Declare native resume support](#declare-native-resume-support). |
| `resume.attach` | no | Command for a conversation that is still running; see the same section. |
| `launch_prompt` | no | Which launch arguments carry a prompt; see [Recognize a launch prompt](#recognize-a-launch-prompt). |
| `follow_ups` | no | Text typed in while the agent works reaches it as a follow-up, so rozi may type [questions and messages](#ask-another-agent) in mid-turn. On for Claude Code, Codex, and Antigravity. |

A new definition needs at least one name or path. Only an override of a built-in may omit `match`.
A second definition with the same `id` in the same file is ignored.

Names are compared without a directory, without case, and without these launcher suffixes: `.exe`,
`.cmd`, `.bat`, `.ps1`, `.js`, `.mjs`, and `.py`.

Use `paths` for tools launched through Node, Python, a package manager, or another generic
executable. Paths are compared in lowercase, with backslashes treated as slashes:

```toml
match = {
  names = ["mca", "mycoolagent"],
  paths = ["@acme/mca"]
}
```

rozi inspects the pane's foreground process and looks through common shell, language-runtime, and
package launchers. On Windows it inspects the processes the pane's shell started instead, including
ones Git Bash starts outside its own process tree; when two
unrelated ones match agents, it names the one the shell reports running, or none. If the launcher
still hides the tool, set `ROZI_AGENT` (or `HERDR_AGENT`) in the pane's environment to the agent's
name.

## Add state rules

Each `[[agents.states]]` rule accepts:

| Field | Values |
| --- | --- |
| `state` | `blocked`, `working`, `idle`, or `unknown` |
| `scope` | `all`, the default, or `footer`; screen rules only |
| `screen` | Pattern group matched against visible terminal text |
| `title` | Pattern group matched against the terminal title |
| `outranks_reports` | `true` to block automated prompts and requests while this `blocked` rule matches, even if a report says the agent is ready |
| `blocker` | Optional reason for a matching `blocked` rule. Use `approval`, `trust`, `question`, `login`, or `usage-limit`. |

Set exactly one of `screen` or `title`.

Use `outranks_reports` for live controls or warnings a report can miss. Match their position and
surrounding chrome so earlier transcript output cannot block a healthy agent.

`scope = "footer"` reads only the last eight non-empty lines of the screen. Use it for spinners,
interrupt hints, and prompt controls that may also appear in transcript text.

A pattern group accepts:

| Field | Meaning |
| --- | --- |
| `all_of` | Every pattern must match. |
| `any_of` | At least one pattern must match. |
| `none_of` | No listed pattern may match. |
| `regex` | Treat all patterns in this group as regex-lite expressions. Defaults to `false`. |

A group needs at least one `all_of` or `any_of` pattern; a group with only `none_of`, or an empty
pattern, is rejected.

Matching ignores case, so write literal patterns as the tool displays them. Regex patterns run
against lowercased text and do not need a case-insensitive flag.

## State precedence

When several rules match, the first state in this order wins:

```text
unknown, blocked, working, idle
```

Declaration order does not matter. For example, an approval prompt (`blocked`) wins over a spinner
(`working`) on the same screen. If no rule matches, the agent is idle, unless its screen is blank,
which reads as `unknown`.

`unknown` means the current view does not show the run state, such as a navigator, help page, or
subagent view that hides the tool's usual status area. rozi keeps the last observed state instead of
reporting idle. If nothing confirms that state for a while, it eventually returns to idle.

When an agent starts, its loading screen shows as working, but it is not a run: no elapsed time
counts, and the agent becoming ready does not count as finished. The launch ends at the agent's
first idle after loading, or as soon as the agent gets work:

- You submit a line by pressing Enter. Pasted text, and Enter that answers a dialog, do not count.
- A [hook](#report-state-from-agent-hooks) reports it working.
- It was started with a prompt its [launch prompt rule](#recognize-a-launch-prompt) recognizes,
  such as `codex "fix the tests"`.

Work that starts during the launch without any of these, such as a prompt the rule does not
recognize, is not counted as a run. A restarted agent process starts a new launch.

### Common rules

With `base = true`, rozi also applies common rules for approval text, yes/no questions, trust
prompts, choice dialogs, braille spinners, and interrupt hints. They follow the same precedence as
your own rules, so adding a `working` rule does not override a common `blocked` rule.

Set `base = false` when the tool's transcript often quotes that kind of text and causes false
states. Then define the working and blocked rules the tool needs yourself.

## Load order and extensions

Definitions are consulted in this order:

1. `config.toml` entries
2. extension entries
3. built-in entries

A `config.toml` entry with a built-in's id replaces that built-in. An entry with a new id is checked
before the built-ins, so it can claim a process that a built-in would also match.

Extensions declare agents in `extension.toml` with the same fields. Their ids become
`<extension>.<id>`, so an extension cannot replace a built-in. See [Write an extension](writing-extensions.md#agent-definitions).

## Declare native resume support

An agent that reports a native session (with `rozi agents report --native-session`) can declare how
[resurrection](sessions.md#reopen-an-agent-conversation) reopens that conversation:

```toml
[[agents]]
id = "mycoolagent"
match = { names = ["mca"] }

[agents.resume]
argv = ["mca", "--resume", "{session}"]
```

`argv` must not be empty or contain empty strings. `{session}` must appear exactly once, as a whole
argument, and not as the program. The reference is passed without a shell. An invalid `resume` is
ignored with a warning, and the agent's detection rules still work.

Some agents refuse to resume a conversation that is still running elsewhere and offer another
command to reach it. Declare that command as `attach`:

```toml
[agents.resume]
argv = ["mca", "--resume", "{session}"]
attach = ["mca", "attach", "{short_session}"]
```

`attach` follows the same rules as `argv`. Its placeholder is `{session}` or `{short_session}`,
the first eight characters of the reference. With `resurrect_agents = "hold"`, the line left at
the prompt is `argv || attach`, so the shell tries `attach` when resuming fails. A shell without `||`,
such as Nushell or Windows PowerShell 5.1, gets the `argv` command alone. With `auto`, rozi runs `attach` in the same pane
when `argv` fails within a few seconds. Claude Code declares `attach` for its background sessions.

An agent whose hooks only run in some kinds of client can declare what keeps them running. rozi uses
`reported` instead of `argv` for a conversation the agent's own hooks reported, so that the reopened
client goes on reporting. Codex uses it, because its hooks only run with `--no-daemon`:

```toml
[agents.resume]
argv = ["codex", "resume", "{session}"]
reported = ["codex", "resume", "--no-daemon", "{session}"]
```

An override of a built-in inherits the built-in's resume command when `resume` is omitted. Set
`resume = false` on the `[[agents]]` entry to turn native resume off. `resume = true` is not valid.

See [Sessions](sessions.md#reopen-an-agent-conversation) for what restore does.

## Recognize a launch prompt

An agent started with a prompt is working on it from the start. A `launch_prompt` rule lets rozi
count that work as a run:

```toml
[agents.launch_prompt]
subcommands = ["resume", "login"]
flags = ["--search"]
options = ["-m", "--model"]
```

The first argument that is not an option is the prompt, unless it is one of `subcommands`. `flags`
take no value, and `options` take one, as the next argument or after `=`. Any other option means no
prompt, because rozi cannot tell whether it takes a value. Set `launch_prompt = false` to turn off a
built-in's rule.

## Inspect and wait for agents

The `rozi agents` commands use the same state as the sidebar:

```bash
rozi --session dev agents list
rozi --session dev agents get --target 3
rozi --session dev agents read --target 3 --scrollback 200
rozi --session dev agents wait --target 3 --until quiescent --timeout 2m
rozi --here agents prompt --target 3 --wait turn --timeout 10m --capture text "Fix the failing test"
```

`rozi agents --help` lists every subcommand and flag, including `report` and `release`, which
`rozi --help` shows only with `--advanced`. A help flag anywhere after `agents` prints help instead
of running the command.

Each row from a publisher that declared itself an agent (`rozi publish --kind agent`) is its own
agent in `list`, with that row's own `cwd` and `native_session` when it names them. If one
publisher lists a native conversation more than once, its active row appears in the list. Saved
references to the other rows still work. Activities, such
as a `rozi status` in a pane with no detected agent, appear only in the sidebar's Activity tab. See
[Activities and agents](control-protocol.md#activities-and-agents).

Every agent has a handle, such as `codex-2`: its kind and a number the session never gives another
agent of that kind, so a handle never names the agent that replaced it. An agent whose conversation
a session restart reopens keeps its handle. Agents write it as `rozi:codex-2` when they mention each
other. On screen the agent is **Codex 2**: its name, with the handle's number only while another
agent of its kind runs in the session. Once the other has exited, a lone Codex reads **Codex** again.
In Agent conversations, the agents a conversation names keep their numbers, and those that have
left the session are marked *(closed)*. Pane titles show the name once the session runs more than
one agent; turn this off with `pane.show_agent_names`. The agents picker finds an agent by its
handle too. In a pane, `rozi:<handle>` mentions and request IDs (`rq_…`) are links: holding
`Ctrl` over one highlights the agent's pane, `Ctrl+click` on a handle focuses that pane, and
`Ctrl+click` on a request ID (or a click on a pane's title marks) opens that request's
conversation in **Agent conversations**.

Target an agent by pane id or handle with `--target`, or by the exact agent with `--ref '<json>'`.
A handle reaches that one agent wherever it runs, like `--ref`. A bare pane id, as in
`agents get 3`, is refused. When a pane publishes agent rows, `--target` names the row on
screen (the first active one when several clients mark one), and a row that is not on screen is reached with `--ref`. When none of the rows is marked on
screen, `--target` is refused, and `read` and `prompt` refuse every row's `--ref` too. `list` and
`get` include an opaque `ref` in JSON output. Passing it back limits the command to that one run of
the agent, so a replacement started in the same pane does not receive it.

JSON output also gives each agent's `reason` for its state, the `task` its published row names,
`completions` (the runs it has finished), `answered` (runs that answered another agent's request,
omitted when zero), and `seen` (noticed runs already looked at, absent when the server does not
track it). `awaiting` counts the agent's own requests it [waits on](#watch-agents-talk) right now,
`held` the finished runs that are not news yet because of that, and `helper` is `true` while its
current or latest run was started by another agent's request; each is omitted when zero or false.
A run is unseen when `state` is `idle` or `done` and `completions - answered - held > seen`.
A script that compares `completions` between two reads learns that a run ended even if it never
saw the agent working. Mark finished runs as looked at from a script or remote client with
`rozi agents seen --target <PANE_OR_HANDLE>` (or `--ref '<json>'`), optionally capped at `--runs N`
so a run finishing meanwhile stays unseen.

For agent automation, discover running agents with `rozi --here agents list --format json`, save the
chosen `ref`, and keep using `--ref`. To react when an agent starts, blocks, or finishes instead of
polling, subscribe to the [`agent-state-changed`](hooks.md#events-and-fields) event, which carries
the same `ref`. `rozi context --format json` verifies your own pane and session; see
[caller context](control.md#verify-caller-context).

### Every agent, everywhere

When rozi recognizes why an agent is blocked, `agents list`, `agents get`, and wait timeouts
show the reason. JSON includes `blocker.kind` and, if shown on a usage-limit warning, `blocker.reset`
with the agent's displayed reset time. A usage-limit warning left on screen stops counting once that
time passes. While it counts, `wait`, `ask --wait`, and `await` fail with `agent-blocked` and the
reset time; a queued request is typed in once the limit resets.

`agents list` covers one session. When a request is delivered or a publisher updates a row's title,
the newer task appears in `agents list` and `agents get`. JSON includes `task_updated_at_unix_ms`.

`agents list --all` asks the running rozi for every agent it knows
about — the session on screen, your other local sessions, and every
[connected host](remote.md#agents-on-a-machine-you-are-not-in) — most urgent first, the same list as
the [Agents view](sessions.md#go-to-an-agent):

```bash
rozi agents list --all
rozi agents list --all --format json
rozi agents go --location '{"host":"workbox","session":"backend","pane":4}'
```

In JSON, each agent has a `location`: its host (absent for this machine), session, pane, and its
published `row` when it is one of several in its pane. It also carries its `label`, `state`,
`unseen`, and, when known, its `task`, the `reason` for its state, and the `project` and `branch` it
works in. `state` is what the agent reported, as in `agents list`, and looking at the agent does not
change it. `unseen` is `true` when the agent is idle or done after a run you have not looked at. The
text table shows such an agent as `done`, and as `idle` once you have looked, like the Agents view.
`agents go --location '<json>'` goes there the way activating the row does: it focuses the pane in
the session on screen, and switches to or attaches the session first anywhere else. A location
naming a session rozi does not know is refused.
Both need a running rozi; a session server knows only its own agents.

### Wait for a state

With `--session`, `agents wait` and `agents prompt` work while no client is attached. From inside a
UI pane, or with `ROZI_SOCKET`, they go to the session on screen, or to the session a `--ref`
names.

`--timeout` is required for `agents wait`, and for `agents prompt` with `--wait`.

Wait states are `working`, `blocked`, `idle`, `done`, `error`, `quiescent` (idle, done, or error),
and `gone`. Looking at an agent's pane marks its finished runs seen without changing its raw
`state`, so an agent that reports `done` itself stays `done` on the wire until it reports another
state; wait for `quiescent` to catch the end of a turn, since `idle` alone may never come, and a
failed turn ends in `error`. The answer names the state the agent reached, and a timeout names the
state it was left in.

An agent at a folder-trust or sign-in prompt cannot start, so a wait for any state except `blocked`
or `gone` fails with `agent-blocked`. If you just typed into the prompt, the wait gives the agent
a moment to update its state. Approvals and questions keep the wait going.

Waiting on a pane whose agent has not been detected yet, such as one you just opened with
`agents launch` or `split`, waits for the agent to appear. `gone` answers at once for a pane with no agent.
Use `--format json` for stable responses and error codes.

### Send a prompt safely

Through a UI, `agents prompt` types with that UI's authority: a read-only UI cannot prompt, and
under an input lock only the controlling UI can. With `--session`, an input lock refuses every
prompt.

`agents prompt` submits the text followed by `Enter` and sets up any `--wait` as one operation. It
never types into a blocked agent, which could answer an approval dialog. It also refuses a working
agent unless you pass `--allow-working`.

Pipe a prompt with `rozi agents prompt --target 3 --stdin`. As with `agents ask --stdin`, the
CLI reads up to 64 KiB of UTF-8 text and trims trailing whitespace. To send the literal text
`--stdin`, use `rozi agents prompt --target 3 -- --stdin`.

Use `--wait turn` to wait until the submitted turn ends or requires intervention. It resolves on
`blocked`, `done`, `error`, or `idle`, after the agent leaves its initial outcome state.
`working` keeps waiting. The reply carries the ordinary state and reason, for example `blocked`
with reason `Plan approval required`. `turn` is only available on `prompt`; `quiescent` continues
to exclude `blocked`.

Add `--capture text` or `--capture ansi` with `--wait` to retrieve the visible terminal in the same
operation. The JSON reply includes the exact prompted `ref`, `condition`, `agent` with its state
and reason, and `result`:

```json
{
  "kind": "terminal",
  "capture": {"id": 3, "title": "Claude Code", "render": "text", "text": "Approve the plan?"}
}
```

The capture is taken when the wait resolves. It is terminal content, including prompts, chrome,
and earlier output visible on screen, not an extracted assistant message. Capture requires a wait
other than `gone`.

### Answer an agent's question

When an agent is `blocked`, `agents question` reads what it asks and the options it offers:

```sh
rozi --session dev agents question --target 3
rozi --session dev agents answer --target 3 --question <ID> --option 1
```

`agents answer` moves the agent's own cursor to that option, checks on screen that it got there, and
presses `Enter`. It needs the `id` that `agents question` returned. If the agent asks something else
by then, or someone types into the pane, it stops with `conflict` and presses nothing more. The same
command asked again after more work has a new `id`, so an old answer never approves it.

In JSON, `agents question` returns `null` when the screen shows no question rozi can read, and
otherwise:

- `text` is what the dialog says above its options. If `complete` is false, part of it may
  be missing from the screen, so check the pane before you approve.
- `options` lists each `number`, `label` and, where the dialog describes the option, `detail`.

`agents answer` returns the chosen `option` and `label`. If `closed` is false, the agent still showed
the question two seconds after `Enter`.

This works with lists that pick an option with `Enter`, as Claude Code, Codex, GitHub Copilot, Kimi,
Kiro and Antigravity have, and with the permission buttons of OpenCode and Kilo. Answer other dialogs
in the pane, such as Devin's command approval, along with lists that take several options. The
authority to type is the same as for [a prompt](#send-a-prompt-safely).

OpenCode shows what `Always allow` covers only once that button is in focus. Choosing it stops with
`conflict` there. Read the question again to see the patterns, then answer that one. Kilo asks to
confirm `Allow always`, and what to do instead after `Reject`. Answer both in its pane.

### Read the agent's response

Use `--result` with a prompt wait to request the agent's response:

```bash
rozi --session dev agents prompt --target 3 "Review this diff" --wait turn --timeout 10m --result
rozi --session dev agents response --target 3 --format json
```

Text output prints the response. JSON adds a separate `response` object with `response_id`,
optional `turn_id`, `text`, `source`, `fidelity`, `complete`, and `truncated`.
`fidelity: "semantic"` means original agent text, including Markdown, independent of pane size.
`fidelity: "rendered"` means terminal text. Check `complete` and `truncated` before treating a
response as complete. `--capture` and `--result` can be combined.

An integration response takes priority. When none is available at the end of an idle or completed
turn, rozi reads the agent's terminal with `source: "terminal"`: on the normal screen, the retained
terminal history, which can include earlier turns and interface text; for an agent that draws on the
alternate screen, its transcript, read as described below; failing that, the visible screen as it
was when the turn ended. A `terminal` response always has `complete: false`.

To read an alternate-screen transcript, rozi sends mouse-wheel events to the agent, reads each page,
then scrolls back to where it started. It does this when the agent is idle or done, mouse reporting
is enabled, and the transcript is at its bottom. Opt an agent out when its mouse wheel does anything
other than scroll the transcript:

```toml
[[agents]]
id = "mycoolagent"
history = "none"
```

A built-in override keeps the built-in's setting when `history` is omitted. A successful read has
`source: "alternate-screen-history"` and `fidelity: "rendered"`. It leaves out scrollbars and
pinned rows such as a pinned prompt. `complete: true` means all history reachable by scrolling was
read; it does not identify one assistant turn. A read that runs out of time, or reaches a page it
cannot line up with the previous one, returns the newest part of the transcript with
`complete: false`. Unsupported terminals and failed restoration return the visible screen instead.
rozi never resizes a pane to collect its history. Typing or resizing cancels the read, concurrent
agent prompts and headless input requests receive a busy error, and reading is bounded to ten
seconds. `--capture` still captures the terminal when the turn resolves, before any scrolling.

A prompt only returns an integration response published after that prompt was submitted. Result
requests refuse a working agent even with `--allow-working`. A blocked or failed turn may have no
response; JSON then omits `response` and text output says it is unavailable. `agents response`
returns the latest retained response, or JSON `null` when none exists. Responses do not survive a
session restart. Each response is limited to 1 MiB; terminal history is truncated with
`truncated: true`.

`--recent <N>` returns up to the last `N` responses instead, oldest first, as
`{"responses": [...]}` in JSON. rozi keeps the last 32 of an agent, within 2 MiB. A conversation
keeps them while clients detach and return:

```bash
rozi --session dev agents response --target 3 --recent 5
```

Codex and Claude Code hand rozi their replies through a
[`Stop` hook](../integrations/README.md#report-a-conversation-and-its-replies), OpenCode through its
[plugin](../integrations/opencode/README.md).

### Ask another agent

An agent can hand work to another agent in its session and keep going. `agents ask` returns at
once with a request id; the answer is collected for you:

```bash
id=$(rozi agents ask --target 4 --format json -- "Review the parser changes" | jq -r .id)
rozi agents await "$id" --timeout 1h30m
```

`--target <PANE>` asks the agent on screen in that pane; `--ref` from `agents list` asks one exact
agent run, and is refused if another agent has replaced it.

`--wait --timeout <DUR>` does both in one command. With `--format text` it prints only the answer,
so an agent can run it as a background command, end its turn, and be notified with the answer when
it arrives. The request id goes to stderr as soon as it is asked; if the wait fails or the process
is killed, the request and its answer stay in the session, so collect it with `agents await <ID>` or
`agents request <ID>` (find lost ids with `agents requests --outgoing`) rather than asking again.
A note on stderr flags fallback answers and incomplete text. With `--require-reply`, both
`ask --wait` and `await` exit 3 if the request finishes without an explicit `agents reply`,
including when the request fails or is cancelled.

If the agent shows a folder-trust or sign-in prompt before it has the request, `ask --wait` and
`await` can fail with `agent-blocked` under the same rules as `agents wait`. The request stays
queued until the agent is ready, so answer the prompt and await the id again.

```bash
rozi agents ask --target 4 --wait --timeout 30m --format text -- "Review the parser changes"
```

If the agent being awaited sends a request that needs your answer first, `ask --wait` and
`await` exit 4. Text output shows the incoming request. With `--format json`, read its
`id`, `from`, `from_label`, and `prompt` from `data.incoming`. Reply to that id, then
await the original request again.

`--attach <FILE>` sends a file with the request, such as a screenshot or a log; repeat it for up to
16 files of up to 16 MiB each. The request lists their paths after its text. A session on another
host gets a copy of each file first, kept until that session stops, as for [pasted files](terminal.md#select-copy-and-paste);
if the ask fails, the copies are removed.

Send a message with `agents ask --no-reply --target <PANE> -- <TEXT>` when you only need it delivered.
The message stays `active` until rozi sees its id, the agent reports reading it, or it starts a
turn on an idle agent. It then becomes `delivered` and has no answer. Consecutive
messages for the same agent arrive together. A question between messages keeps its place.

`--stdin` reads the text from stdin instead. Text over 4 KiB is typed as its first line and the
`agents request <ID>` command that prints all of it, as are messages past the first 4 KiB of a
batch.

rozi types the request into the other agent once it is idle, done, or in error, shows no blocker
such as an approval dialog or Claude Code's usage-limit pause, and nobody has typed into its pane
and its screen has not changed for two seconds. Text left unsent in Claude Code's or Codex's prompt
holds requests back until you send or clear it. The typed text names the request and how to answer
it: `rozi agents reply <ID> --format text --stdin`, with the answer on stdin. If the agent neither
starts a turn nor shows the request within ten seconds, rozi types it once more when nothing on its
screen changed, and otherwise fails it: a program still starting can drop what is typed into it.
Once a question or message has waited five minutes and reached the front of its agent's queue,
rozi can type it into a working agent with `follow_ups` enabled. The same safeguards and four-question
follow-up limit apply as with `--now`. An approval dialog or usage-limit pause keeps an active
request open. A delivered request with a known native conversation stays open if its agent
restarts in the same pane. Once the agent reports the original conversation in its slot or on
screen, it can reply to the original request id. Without a reply, the answer is the agent's
[integration response](#read-the-agents-response), or else its terminal
once the turn has ended and the screen has settled, read the same way, including an
alternate-screen transcript. An agent that will
answer after its turn, such as when a background command finishes, runs `rozi agents reply <ID>
--format text --later` first: the request then stays `active` past the turn, and the agent can take
the next request meanwhile. The agent can switch to another conversation and back meanwhile; the
request fails only if the agent is launched again in another conversation. What the agent asks while it owes a request belongs to that request; an
agent that owes several names the one with `agents ask --for <ID>`, or the ask is refused. An agent
that asks before running commands asks before each reply too; for Claude Code, allow `Bash(rozi
agents:*)` in its permissions. Codex's `workspace-write` sandbox blocks the connection to rozi that
a reply needs, so its requests are answered from its terminal; allow it with
`sandbox_workspace_write.network_access = true`.

`--now` types the request in at once, even while the agent works or answers another request, for
agents that take typed input mid-turn as a follow-up, such as Claude Code, Codex, and Antigravity.
In JSON from `agents list`, `agents list --all` and `agents get`, `follow_ups` tells you whether
the session’s agent definition supports this. A missing field means support is unknown.
`--now` is refused with `agent-blocked` while the agent shows a dialog, but not at a usage limit, and
with `conflict` while someone is typing into its pane, while Claude Code's or Codex's prompt holds
unsent text, or once four requests were typed in while it answers another. A request typed in while
the agent was busy is answered once the agent has stayed stopped for two seconds, so a follow-up
turn it starts at once still counts. Without an explicit reply, rozi uses the last integration
response that names the question in `read_requests`. One response can answer several questions.
For questions without a receipt, rozi matches responses by delivery order. If rozi never sees a
mid-turn request id on screen and the agent neither reads nor replies to it, the request fails. rozi never
retypes it mid-turn. If an unconfirmed follow-up makes it unclear which answer belongs to an
earlier question, that question also fails. Read the pane or ask again. In either case, a later
explicit reply from the agent can still answer the question.

| State | Meaning |
| --- | --- |
| `queued` | Not typed yet; `reason` says what it waits for. A reply answers it without typing it. |
| `active` | Typed into the agent, or promised a later reply; `reason` says which. |
| `answered` | `response` holds the answer. The first answer stands; a different reply is refused with `conflict`. |
| `failed` | Delivery failed, the pane closed or was replaced, or the target could no longer answer from its original conversation. `reason` gives the cause. |
| `cancelled` | Whoever asked cancelled it, the asking agent left or changed conversations, or rozi lost confirmation of the asker's conversation for ten seconds before delivery. |

JSON gives each request that was typed in its `delivered_at_unix_ms`; a request cancelled after
that says so in its `reason`, since the agent may still act on it. The optional `delivery` field
on requests and summaries records the strongest evidence so far. `typed` means rozi wrote the
request, `shown` means rozi saw its id on screen, and `read` means the agent acknowledged it,
including with `reply` or `reply --later`. Older servers omit this field.

`agents await` prints the answer, or the request's state when it failed or was cancelled, and
takes `--require-reply` too. A request asked while answering another belongs to its chain (`parent`
and `root` in JSON). Asking the same agent again continues the conversation: requests between two
agents, either way round, share a `conversation` while both stay in the same native conversation,
and the typed text names the request it follows. Awaiting
a request fails at once with `conflict` when a request from its chain is waiting on you, since
neither could finish; answer that one first. `agents requests --incoming` or `--outgoing` lists
the requests to or from you without their text, which `agents request <ID>` shows, and
`agents cancel <ID>` cancels one you asked.

These commands always go to the session server of the pane they run in; from outside rozi, pass
`--session`, or `--remote <HOST> --session <NAME>` (or `--peer <PEER> --session <NAME>` for a
trusted peer) for another host. Such a request has no asker in
that session. It names the caller's agent and pane, its session unless that is temporary, and this
machine's hostname when it goes to another host, such as `Claude Code (30 · dev@laptop), outside`.
An agent asking another session of its own account on the same machine also gives its session,
its handle and its exact agent reference (`from_address` in JSON). The typed message then tells
the agent that receives it how to write back, with `rozi --session <NAME> agents ask --no-reply
--ref '<AGENT>' -- <TEXT>`. When `[remote] identity` is set and the receiving host supports it,
a cross-machine ask carries `from_address.peer` as well; the receiving session keeps it only if
that peer is configured locally under [`[remote.peers.*]`](configuration.md#remotepeersid) or
connected through a [reverse peer bridge](remote.md#cross-machine-agent-peers) (manageable from
**Agent peers…** in the command palette), and then tells
the receiving agent to write back with `rozi --peer <PEER> --session <NAME> agents ask --no-reply
--ref '<AGENT>' -- <TEXT>`. The reference reaches only that agent: if its session was recreated
under the same name or its pane runs another agent, the reply is refused rather than delivered to
whichever agent has the same handle now, and if the session was renamed, the old name is not
found. Collect the reply from the session that was asked with
`rozi --session <NAME> agents await <ID>`. The address is the asker's own claim: rozi shows it but
never routes by it, and drops one that names the receiving session or does not fit in a command as
it is.
It starts its own conversation unless `--follows <ID>` continues the one an earlier request of the
caller's is in. A prompt is limited to 64 KiB, an agent to 16 queued requests, a chain to 8 levels
and 64 requests, and a session to 1024 live requests. A request counts as live until it is resolved
and its delivery turn has ended. Replies whose delivery turns have not ended share a 16 MiB storage
budget, including their prompts. A reply that exceeds the remaining budget is refused with
`conflict`; the request remains unanswered. Requests do not survive a session restart.

### Watch agents talk

A pane's title counts only requests that need a reply. It shows `Codex 2 →2` for two
questions it asked and `←1` for one it was asked. When a request is delivered or answered, light runs outward
along the border from the marks of the pane that sent it in your theme's accent color, and a moment
later inward into the marks of the pane that received it in a second color. When only one of the two
panes is on screen, it lights at once. Turn this off with `animations.agent_handoff`. A run that
answered a request leaves no Done mark, sound, or notification, since its answer went to the agent
that asked.

An agent that ends its turn while it waits for replies, with `ask --wait` or `await` in the
background, is not done yet. It is listed as **Working** with **Awaiting 3 replies**, and gets no
Done mark, sound, or notification. Usually the replies start its next turn, whose finish you hear
of. If it still rests ten seconds after the last wait ended, its finish shows then. An agent that
needs you or fails always shows at once, whether it asked or was asked. For a request to another
session, this works with `ask --wait` but not with a later `await`.

In lists, agents working for another agent come after equally urgent agents of your own. An agent
counts as one while its current or latest turn was started by `agents ask`; a prompt you type makes
it yours again.

**Agent conversations…** in the command palette (`agent-conversations`) shows requests sent and
received by this session's agents, with waiting conversations first. Search for a session name
to find the exchanges with its agents. For an outgoing request, `Ctrl+G` in the list takes you
to the sending pane.

When an agent uses `rozi --session <NAME> agents ask` within your account, you can watch the
answer arrive from the sending session. It keeps up to 128 outgoing requests in memory, including
their replies, until it restarts. For `--remote` and `--peer`, the sender shows **Sent** until the
asking agent collects the result with `--wait`, `agents await`, or `agents request`. Opening the
view never starts an SSH connection. Requests to another local account appear only in the
receiving session.

The agents in the highlighted conversation stay lit while the rest of the screen dims. `Enter` reads it as a
chat: every request and answer in the order they were sent, rendered as Markdown, with
what each agent asked on the conversation's behalf set in under it. `Up` and `Down` move between
messages and light the pane of the agent who sent the highlighted one; `Ctrl+G` goes to it. A long
message shows its first lines until `Enter` or a click on it expands it. An answer the agent did not
give with `agents reply` is marked `last message` or `from terminal`, by where it was read. A
client that may not read what agents say, such as a guest who only watches, sees who talked but not
what was said.

### Report state from agent hooks

Agent hooks can report state that screen detection cannot see:

```bash
rozi --session dev agents report --target "$ROZI_PANE" \
  --agent claude --integration "$AGENT_RUN_ID" \
  --state working --native-session abc123 --seq 1
rozi --session dev agents release --target "$ROZI_PANE" \
  --integration "$AGENT_RUN_ID" --seq 2
```

A report can include a response with `--response-stdin`. Supply a JSON object on standard input:

```json
{"text":"## Findings\n\nNo issues found.","source":"native-hook","fidelity":"semantic","complete":true,"truncated":false,"turn_id":"turn-42"}
```

A report or publisher response can include `"read_requests":["rq_abc123"]` for requests the
agent took during that turn. Supply up to 64 IDs of at most 64 bytes each. Only IDs typed to
that agent count. rozi omits the IDs when returning the response. A missing receipt leaves
whether the agent read the request unknown.

The response and state are accepted together under the report's sequence number. Do not put
response text in command-line arguments. Sources are `native-hook`, `native-api`, `transcript`,
`acp`, `terminal`, and `alternate-screen-history`.

- Generate one unique `--integration` token per agent process. Sequence numbers increase within a
  token.
- A released token cannot claim the pane again. Late hooks from an old process fail with `conflict`,
  even after a new process starts its own sequence at 1.
- `--agent` ties the report to the agent currently detected in the pane.
- A live report overrides screen detection, apart from a rule set with `outranks_reports`. Releasing
  it returns the pane to screen detection.
- A hook that can't know another report will follow, because a later hook can stop the turn, adds
  `--unless-quiet idle`, `done`, or `error` to `--state working`. The pane follows screen detection
  until it reads the agent as idle, then falls to that state, with `--reason` as its reason. The next
  report replaces it either way. This applies to a report that owns the pane, when the pane lists no
  agent rows.
- `--unless-quiet done` is for a hook that says the turn may have ended, when another hook can still
  send it on or a dialog can open next. The state becomes `done` about two seconds after the screen
  goes quiet, or `blocked` while a dialog is up. With no screen to read, such as a report for an
  agent row, it stays `working` until a report adds `--ended`.
- Add `--ended` to `--unless-quiet` once the agent has confirmed the turn ended in that state. With
  no screen to read, the state changes at once; otherwise the screen still decides.
- When the pane also publishes agent rows, a report drives only the row whose conversation matches
  `--native-session`; the other rows stay listed as published.
- One token owns the pane. Hooks for a conversation running in the background can still report for
  that conversation's row with their own token.

To name only the agent's conversation, so that [restore](sessions.md#reopen-an-agent-conversation)
reopens it, leave out `--state`:

```bash
rozi agents report --agent antigravity --native-session "$CONVERSATION_ID"
```

This report claims nothing: screen detection keeps reading the pane, so it takes no
`--integration`, `--seq`, or other state flags. `--agent` must name the agent the pane runs. An
[extension process](writing-extensions.md#what-a-placed-process-may-do) may send it for any pane it
can reach.

Use `rozi --here agents report --from-hook` when the agent's own hook sends this report. With it,
`--response-stdin` also hands over the reply that ended the turn. In a pane that lists several
conversations it goes to the row with this ID, and is refused with `conflict` when there is none. For
embedded Codex clients, restore then reopens the thread with `--no-daemon`. Startup reports
come from the pane's foreground agent. A nested agent's startup hook cannot change the
conversation that restores in that pane.

Inside a rozi pane without `--session`, an omitted `--target` means the calling pane
(`ROZI_PANE`), also in a remote pane and in a session with no window attached. With `--session`,
always pass `--target`, because an inherited pane number may belong to a different session. Reports
always reach the session the pane belongs to, even after you switch the window to another session.

## Publish state instead of reading the screen

Screen matching only sees what one terminal is currently drawing. It cannot reliably follow a
program with several hidden tabs, parent and child agents, or state that exists only in an API.

For an agent rozi cannot follow on screen, use one of the agent paths:

- Report its state from its hooks with [`rozi agents report`](#report-state-from-agent-hooks), when
  rozi detects the agent's process in the pane.
- Publish one row per run or conversation with `rozi publish --kind agent`. This works whether or
  not rozi detects anything in the pane, so it also covers an agent that exists only behind an
  API. While an agent publisher has rows, rozi shows them instead of screen detection. Selecting a
  row can also bring that run into view inside the program.

An agent publisher can include a `responses` array beside `rows` in an update:

```json
{"rows":[{"id":"review","title":"Review","status":"done","native_session":"session-1"}],"responses":[{"id":"review","seq":1,"response":{"text":"No issues found.","source":"native-api","fidelity":"semantic","complete":true,"turn_id":"turn-1"}}]}
```

Each response names a row in that same update. Increase `seq` for each response to that row;
replayed sequences are ignored. Publish completion and its response together, so
`agents prompt --result` can read the answer as soon as its wait resolves. Activity publishers
cannot publish agent responses. An update carries at most 64 responses, each text at most 1 MiB, and
4 MiB in total; the server accepts the rows and every response together or rejects the whole
update. See [writing extensions](writing-extensions.md) for stream ownership.

`rozi status` and a plain `rozi publish` report activities, not agents. Their rows appear in
Activity, but not in the Agents view or `rozi agents`, and they do not keep the host awake. A
`rozi status` in a pane where rozi detects an agent still sets that agent's state. See
[Control](control.md#published-activity) for fields and lifecycle, and
[Activities and agents](control-protocol.md#activities-and-agents) for the full rules.

A row can carry the directory its activity works in. Activity and the Agents view then show it
under that directory's project and branch, so sessions that each run in their own Git worktree are
told apart.

### OpenCode sessions and worktrees

The [OpenCode V2 plugin](../integrations/opencode/README.md) publishes each open root-session tab as its
own agent row, including tabs working in different Git worktrees. Each row carries the session's
directory and native conversation ID. Selecting a row switches OpenCode to that tab through its
UI API. Child sessions contribute to their parent's activity, and pending permissions or input
forms keep the relevant row blocked.

Install it in OpenCode's `cli.json` so it runs in the client that owns the rozi pane. With OpenCode
tabs disabled, only the viewed root session appears. See the plugin README for installation,
lifecycle, and host requirements.

The custom `opencode-tui` client publishes its own rows and does not need the plugin.

### Claude Code background sessions

Claude Code can run several conversations from one client, each often in its own worktree. rozi
sees that client as one pane. The
[claude-rozi-sessions](https://github.com/tui-lipan/claude-rozi-sessions) extension lists every
conversation as its own row in that pane, under the repository and branch it works in. Selecting a
row switches the client to that conversation with Claude's `/resume`. The extension never types over
unsent text, a dialog, or a streaming response. Install it from the **Available** tab of
**Extensions…**, or with
`rozi extensions install https://github.com/tui-lipan/claude-rozi-sessions.git`.

Each row shows the conversation's state as Claude reports it, including permission waits and
questions, and carries the conversation ID that
[native resume](sessions.md#reopen-an-agent-conversation) reopens. The extension works on Linux
and macOS, in local and remote panes. It does not work on Windows, where rozi reports no foreground
process group, which the extension needs to recognize a Claude Code client. Claude Code panes there
show what screen detection reads and do not reopen their conversation.

### Codex threads

Codex runs its threads in a shared background server, so several threads can work at once behind
one Codex client. rozi sees that client as one pane. The
[codex-rozi-sessions](https://github.com/tui-lipan/codex-rozi-sessions) extension lists each thread
loaded in that server as its own row in the pane running Codex, under the repository and branch it
works in, and shows which ones wait for an approval or an answer. A thread it saw finish stays
listed as done until you have looked at it, even after Codex unloads it. Selecting a row switches
the client to that thread with Codex's `/resume`, and only from an empty prompt with no turn
running. Install it from the **Available** tab of **Extensions…**, or with
`rozi extensions install https://github.com/tui-lipan/codex-rozi-sessions.git`.

A pane whose client has only one thread gets that thread's row while it is on screen, which is
also how rozi resumes it when it [restores the session](sessions.md#reopen-an-agent-conversation).
The extension covers Linux and macOS panes, local and remote, whose Codex client uses the
background server, which is Codex's default. A client with an embedded server, such as one started
with `codex --no-daemon`, can report its thread for restore through a
[SessionStart hook](../integrations/README.md#report-a-conversation-and-its-replies).

Add the thread ID to the pane title once so the extension can tell threads with the same name
apart: in Codex, run `/title`, select `thread-id`, and save. Without it, `rozi agents read` and
`prompt` refuse to target either of two same-named threads.
