---
name: rozi
description: "Drive real terminals with the `rozi` multiplexer CLI: run interactive or long-running programs in a PTY, send keys and wait for their output, capture screens as text or PNG, record them, arrange panes, show the user a live preview, and prompt or supervise other coding agents. Use when the user mentions Rozi, panes, sessions, or a live preview, and whenever a task needs a real terminal: testing a TUI or REPL, screenshotting terminal output, keeping a dev server or watcher running beside your work, or delegating work to another agent CLI."
---

# Rozi

Rozi is a terminal multiplexer, and everything it does is scriptable through the `rozi` CLI. It
gives you real terminals: start programs in them, type into them, wait for what they print, look
at the screen as text or as an image, and leave them running while you do other work. It also
tracks the coding agents running in its panes, so you can hand a task to another agent and wait
for its answer.

## What you can do with it

Reach for Rozi whenever one shell command is not enough: the program needs a TTY, outlives a
single command, needs keystrokes, or its result is what the screen looks like.

| Goal | Start with |
| --- | --- |
| Keep a dev server, watcher, REPL, or debugger running while you work | [your own session](#work-in-your-own-session), then `send-keys … --wait-for` |
| Test a terminal app with keyboard or mouse input and inspect the result | `send-keys` or `send-mouse`, then `capture-pane --render png` or `--render spans` |
| Show the user a live preview beside their work | [`split` in their session](#show-the-user-a-preview) |
| Screenshot a pane or the whole UI for a report or pull request | `capture-pane --render png`, `capture-ui --render png` |
| Record a flow and export it as frames, video input, or an asciinema cast | [`record`](#record-a-pane-or-the-ui) |
| Start a coding agent with the user’s preferences | [`agents available --format json`, then `agents launch <ID>`](#coding-agents-in-panes) |
| Ask another coding agent, or several in parallel, and get each answer as it arrives | [`agents ask --wait`](#coding-agents-in-panes) as a background command |
| Type exact input into an agent, such as a slash command | [`agents prompt`](#coding-agents-in-panes) |
| Read what another pane shows, such as a failing build beside you | `list-panes`, then `capture-pane --scrollback` |
| Arrange panes and workspaces when the user asks | [`layout` and `pane`](#arrange-panes) |
| Ask the user to choose or type something, or report a result | `pick`, `prompt`, `notify`, `status` |
| React to panes exiting or changing status | `subscribe` |
| Do any of this on another machine | `--remote <HOST> --session <NAME>` |
| Open a remote web app or API on this machine | [`ports forward`](#forward-remote-ports) |
| Reach an agent on a trusted peer, even behind NAT | [`--peer <PEER> --session <NAME>`](#agents-on-a-trusted-peer) |

Your own detached session needs no running UI and works from any shell where `rozi` is installed,
inside Rozi or not. Only the user's own panes need the checks below.

The installed binary defines current syntax. Check it when unsure, and check a capability before
relying on a newer feature:

```bash
rozi --help
rozi agents --help
rozi api describe    # JSON: API, schema, and session protocol versions, plus capabilities
rozi api schema      # JSON Schema of every control command, response, and event
rozi api commands    # control commands by id; `rozi api command <ID>` for one's full contract
```

`api describe` lists, for example, `session-no-resurrect`, `split-placement`, `remote-control`,
and `agent-launch` when the binary supports those features.

Do not run bare `rozi` for discovery. It launches or attaches the TUI. Likewise, `rozi dev` launches
a UI; `rozi --session dev <COMMAND>` controls the `dev` session server.

## Choose where to work

Choose by who needs to see the pane:

- **The user asked to see it, or named one of their panes:** work in the user's session through
  its UI.
- **Anything else**, such as test runs, captures, recordings, or apps you only inspect yourself:
  create [your own detached session](#work-in-your-own-session). Never borrow one of the user's
  workspaces for it.

Every command reaches one of two endpoints:

- A **UI endpoint** controls the session shown by a running Rozi, including focus and overlays.
  Commands use `--socket PATH`, then a running `ROZI_SOCKET`, then the only UI showing the calling
  pane's session, then the only live local UI endpoint.
- A **session endpoint** controls a named session with no UI opened or attached. Select it with
  `--session <NAME>`. `--socket` and `--session` cannot be combined.

| Operation | UI endpoint | Named session |
| --- | --- | --- |
| Split, capture, input, status, layout and pane writes, pane recording, `agents` | Yes | Yes |
| `focus`, `pane reveal`, workspace switching, `capture-ui`, UI recording, `notify`, `pick`, `prompt` | Yes | No |
| Export or play a recording file | No endpoint needed | No endpoint needed |

Before using a UI endpoint, confirm you are inside one of its local panes:

```bash
rozi context --format json
```

Continue only when `data.status` is `verified`. Otherwise UI pane control is unavailable: never
control an arbitrary focused UI from outside one of its panes. This check is not required for a
session you created or one the user explicitly names.

If `data.ui.displays_session` is not `true`, the UI a plain command reaches shows another session.
Put `--here` before each command to target your own verified session:

- `--here` uses the one live UI displaying your session for splits, layout changes, pane close,
  input, `pane reveal`, and `focus`. When several local windows show the session, `split` prefers its
  layout controller. With no suitable UI, `pane reveal` and `focus` return
  `unsupported` (they have no session-only fallback); other UI-authority commands control the
  session directly, which hands layout changes to the client holding layout control and applies
  input locks.
- If the UI switches session before the command runs, the command is refused.
- Inside a remotely attached pane, `--here` controls the session directly. A split or layout
  change reaches the user's window on the other machine, which makes it. Input lock authority
  cannot cross hosts: a blocked send or prompt returns `unsupported`. Reads still work.

### Targets

Always read live pane ids. Never infer an id from pane order, a title, or an example, and read
them again after a delay or any layout or session change.

On a UI endpoint, an omitted target means this pane's numeric `ROZI_PANE`, then the focused pane.
Pass `--target` for any other pane so focus never decides where input goes.

A session endpoint ignores `ROZI_PANE` because `--session` selects a different pane namespace. It
falls back only when that session has exactly one pane, so always pass `--target` there.

## Read panes

```bash
# Session shown by this UI
rozi list-panes --format json
rozi layout get --format json
rozi capture-pane --target <PANE_ID> --format json

# Named session
rozi --session dev list-panes --format json
rozi --session dev layout get --format json
rozi --session dev capture-pane --target <PANE_ID> --format json
```

Use `--format json` for output you parse; `list-panes`, `layout get`, `capture-pane`, `capture-ui`,
`metrics`, and `agents list`/`get` support it. A capture reads the visible screen unless you add
`--scrollback 200`, `--scrollback full`, or `--last-output`.

`layout get` shows each workspace's layout and where every pane sits. `rect` is the pane's position
on the session's shared canvas, in cells, and is the same from every endpoint. From a UI, `client`
gives the focused pane and the workspace on screen, and `view_rect` gives where that UI draws each
pane. Use the rects to work out which pane is left of or above another.

When colors or layout matter, look at the screen instead of its text. These renders cover the
visible screen only:

| Render | Gives you |
| --- | --- |
| `--render png --output pane.png` | An image in the pane's theme colors, including images a program displayed. Always pass `--output`; Rozi refuses to write a PNG to a terminal. Add `--scale 2` only for a screenshot meant for a person. |
| `--render ansi` | The text with its colors as SGR sequences. Displayed images appear as `▀` half blocks, as they do in plain text. |
| `--render spans --format text` | One JSON line to check which text is red, bold, or selected without an image. `rows` hold runs of text with `x`, `width`, and only the styles that differ from the default; it also carries the cursor's position and shape. Colors are ANSI names, 256-color indexes, or `#rrggbb`, and `palette` says what the names look like. |

`rozi capture-ui --render png --output ui.png` captures the whole UI as drawn: the bar, borders,
overlays, and every visible pane.

## Send input and wait for the result

Inspect a pane before sending input unless the user gave an exact live id and exact input.

```bash
rozi send-text --target <PANE_ID> 'literal text'
rozi send-keys --target <PANE_ID> Enter
rozi send-keys --target <PANE_ID> C-c
rozi send-keys --target <PANE_ID> 'echo hi' Enter
rozi send-mouse --target <PANE_ID> click 10 5 --button left
rozi send-mouse --target <PANE_ID> scroll-down 10 5 --count 3
rozi --session dev send-keys --target <PANE_ID> 'cargo test' Enter
```

`send-text` sends its argument exactly and does not press Enter. `send-keys` accepts text and
tmux-style names such as `Enter`, `Escape`, `C-c`, arrows, `Tab`, and `F1` through `F12`. Add
`--literal` when a key-like argument such as `C-c` must be typed literally. `send-mouse` sends
`click`, `scroll-up`, `scroll-down`, `move`, or `drag` in zero-based pane cells (with `--button`,
`--count`, `--modifiers`, and the same wait/capture flags) to an application that enabled mouse
reporting.

Never sleep and then capture to read a command's answer. Make the send wait for it:

```bash
rozi send-keys --target <PANE_ID> 'cargo test' Enter --wait-for 'test result:' --timeout 10m --capture text
rozi send-keys --target <PANE_ID> 'ls' Enter --settle 500ms --timeout 30s --capture text
rozi capture-pane --target <PANE_ID> --wait-for 'Ready' --timeout 1m
```

- `--wait-for` waits for literal text on one row, `--settle` for the screen to stop changing.
  `--timeout` is always required.
- A send counts only output that arrives after its input, so an old prompt on screen does not end
  the wait. Prefer `--wait-for` with a string the command itself prints, and use `--settle` when
  there is none.
- `capture-pane --wait-for` also accepts text already on screen.
- On `timeout` or `pane-not-running` the reply still carries the screen. Read it before retrying.

## Open panes

```bash
rozi split [COMMAND]
rozi split --title Tests --argv cargo test -- --nocapture
rozi split --target <PANE_ID> --split-ratio 0.3 --argv cargo test   # split that pane, new pane 30%
rozi split --direction down --argv cargo test                       # below, whatever its shape
rozi split --title API --keep-open --argv npm run dev               # keep its output if it exits
```

By default, `split` does **not** move focus. Its JSON reply carries the new pane's id in `data.id`;
save it. `pty_ready:true` means its shell can receive input. If `pty_ready:false`, the pane exists
and is still starting. **Do not split again.** Send input to its id; Rozi queues it as type-ahead.

A split divides a pane as splitting it by hand would:

- From a UI it divides the calling pane, or the focused one in a `--workspace` you name.
  `--target <PANE_ID>` divides that pane instead, in its own workspace, and cannot go with
  `--workspace`.
- The direction follows the pane's shape: a wide pane splits side by side, a tall one stacks.
  `--direction right|down` chooses it. Outside Dwindle the new pane goes at the end of the layout's
  order.
- `--split-ratio` sets the new pane's share. It and `--direction` are refused with `unsupported`
  outside Dwindle or when the pane would be a lone tile.

A pane closes when its program exits, taking the output with it. Pass `--keep-open` for a server,
build, or anything that may crash, so you can still capture what it printed. `--argv` takes
everything after it, so put every option of `split` before it.

### Show the user a preview

Build the app first, read live pane ids and the layout, then launch the executable directly:

```bash
rozi split --cwd /absolute/project --title 'Preview' --argv /absolute/project/target/debug/app
rozi capture-pane --target <RETURNED_ID> --wait-for 'Ready' --timeout 30s --format json
rozi capture-pane --target <RETURNED_ID> --render png --output /absolute/scratch/preview.png
```

Wait for recognizable output from that app instead of the placeholder `Ready`, then inspect the
PNG yourself. Leave `--workspace` out so the pane opens in the workspace on screen, unless the user
names one. A requested preview permits creating its pane, not changing unrelated panes. Leave it
running for approval and report its controls.

To bring the preview into view in a Scrollable layout, use `rozi pane reveal --target <PANE_ID>`:
it scrolls only this UI's view and keeps focus. `split --focus` needs a verified UI endpoint and a
request that includes activating the preview.

### Work in your own session

```bash
rozi sessions new agent-<TASK> --detach --no-resurrect
rozi --session agent-<TASK> split --cwd /absolute/project --argv /absolute/project/target/debug/app
rozi --session agent-<TASK> capture-pane --target <RETURNED_ID> --wait-for 'Ready' --timeout 30s
rozi sessions kill agent-<TASK>
```

- `sessions new --detach` starts a session and returns. Add `--cwd <DIR>` to start it with a shell,
  or use `split` later. Without `--detach` it opens a UI in the calling terminal, so never run it that way.
- Always add `--no-resurrect`, so a session you fail to kill leaves no `Restorable` entry in the
  user's session picker.
- Pick a name that says what the session is for. If the name is already running the command fails:
  choose another name rather than reusing a session you did not create.
- Pass `split --size 120x36` when the terminal size matters, such as for tests and screenshots. A
  pane no UI draws keeps that size, up to 1000 cells per side, so a tall one captures a program's
  whole screen at once. Open another pane to test another size.
- Kill the session when you are done, unless the user wants to keep it.

A pane created this way receives `ROZI`, `ROZI_PANE`, and `ROZI_BIN`, but no `ROZI_SOCKET`,
because no UI exists. A split through a session endpoint applies the current `[[rules]]`. While
an attached client holds layout control, that client opens the pane instead.

## Coding agents in panes

Rozi detects coding-agent CLIs in panes and tracks each one's state: `working`, `blocked`, `idle`,
`done`, `error` (the run failed), or `unknown`. Use the `agents` commands rather than scraping the
screen or typing into an agent pane with `send-keys`:

```bash
rozi agents available --format json     # launchable ids on the target session's host
rozi agents launch <ID> --cwd <DIR> --format json
rozi agents list --format json          # agents already running in this session
rozi agents list --all --format json    # every session and connected host; needs a UI
rozi agents get --target <PANE_ID> --format json
rozi agents read --target <PANE_ID> --scrollback 200
rozi agents wait --target <PANE_ID> --until quiescent --timeout 2m
rozi agents ask --ref '<JSON>' --wait --timeout 30m --format text -- 'Fix the failing test and tell me the cause'
rozi --here agents prompt --ref '<JSON>' --wait turn --timeout 10m '/compact'
rozi agents response --target <PANE_ID> --format json
rozi --session dev agents wait --target <PANE_ID> --until quiescent --timeout 2m
```

**Launching.** Use the same endpoint throughout (`--here` in your verified session,
`--session <NAME>` or `--remote <HOST> --session <NAME>`).

1. Before starting a worker, check `agents available --format json`. Choose the requested ID
   from `data.agents`, including `custom:<label>` entries. Prefer the user's configured launcher
   when it clearly fits. If the requested choice is missing or ambiguous, say so. Never assume
   the first entry is preferred or switch models silently.
2. Run `agents launch <ID> --format json` with that ID and any `split` placement flags. It uses
   the host's program and `[agent_launch]` arguments. Never evaluate a listed command, search
   PATH or reconstruct the flags. Only use `split --argv` for an explicitly specified command
   or a known command on older endpoints without `agent-launch`.
3. With the new pane's `data.id`, run `agents wait --target <PANE_ID> --until quiescent --timeout 30s`.
   Check the agent and its state with `agents get --target <PANE_ID> --format json` before sending
   work. Use its `ref` with `agents ask` so a later occupant cannot receive the request.

**Addressing.** The pane id or the agent's handle always goes after `--target`; `agents get 3` is
refused. A handle, such as `codex-2` (`handle` in `list` JSON), names one agent for the life of the
session, so a replacement in the same pane never receives what you send it. **When you mention
another agent in text, to the user or in a hand-off, write its handle as `rozi:codex-2`**: rozi
links it to that agent's pane. From a UI pane, a pane-number target addresses the session on
screen; use `--here` or `--session <NAME>` for another. `list` and `get` return an opaque `ref`, and a prompt wait reply carries it too. Save it
and pass `--ref '<json>'` instead of `--target` on later commands: a replacement agent in the same
pane then fails the command instead of receiving it. A pane can list several agents, such as a
client's background conversations. `--target` names the one on screen; the others need their `ref`.

**Prompting.** `agents prompt` submits the text and Enter as one operation, only to the agent it
resolved. Pipe up to 64 KiB with `agents prompt --target <PANE> --stdin`. Trailing whitespace is
trimmed. Use `-- --stdin` to send the literal flag.

`agents prompt` refuses a `blocked` agent, which may be showing an approval dialog, except one at
a usage limit. It refuses a `working` agent without `--allow-working`. Prompt an agent the user
runs only when the user asks.

**Waiting.** `--until` and `--wait` need `--timeout` and take any state, `quiescent` (idle, done,
or error), or `gone`.

- For a turn you submitted, use `prompt --wait turn`. It resolves on `blocked`, `done`, `error`,
  or `idle` after a transition. Check the returned state and reason: `blocked` means the agent
  needs an answer, and `error` means the turn failed.
- To catch the end of someone else's turn, wait for `quiescent`, not `idle`: an agent that
  reports `done` itself stays `done` on the wire even after the user visits its pane. `quiescent`
  excludes `blocked`.
- Right after `agents launch` or `split`, `wait` waits for the new pane's agent to be detected.
  `get` and `prompt` refuse a pane with no agent yet.
- **Startup prompts.** A CLI opened in a directory it has not seen, such as a new worktree, may ask
  you to trust it or to sign in. `wait`, `ask --wait`, and `await` fail with `agent-blocked` and
  the reason. They briefly allow the state to update after input. An open request stays queued.
  Capture the screen because `Trust required` covers more than folders. Answer only a prompt that
  asks to trust the directory itself, and only for one the user asked you to work in, such as a
  worktree of their project. Leave reviews
  of hooks, plugins, MCP servers, or scripts and every sign-in to the user, even in that directory:
  Codex's `Trust all and continue` lets hooks run outside its sandbox. Read the options with
  `agents question --target <PANE_ID>` and pick one with `agents answer --target <PANE_ID> --question
  <ID> --option <N>`, which presses Enter only while the agent still asks exactly that. If it finds
  no question it can read, answer with `send-keys`, reading which option is selected first: Claude
  Code may start on `No, exit`, so a bare `Enter` quits it. Then wait or await again. Other dialogs at startup read as `blocked` without failing the wait,
  so give a first wait a short timeout (30s) and check the screen when it expires.
- **Usage limits.** `wait`, `ask --wait`, and `await` also fail with `agent-blocked` while the
  agent is at its usage limit, naming the reset time. A queued request is typed in after the reset;
  an active one may go unanswered, so ask again then.

**Reading the answer.** Add `--result` to a prompt wait to get the agent's response with the
reply; `agents response` reads the latest one later. The JSON `response` object has `text`,
`source`, `fidelity`, `complete`, and `truncated`:

- `fidelity: "semantic"` is the agent's original text; `"rendered"` is terminal text.
- `source: "terminal"` can include earlier turns and interface text.
- Check `complete` and `truncated` before treating the text as the whole answer.

`--capture text` or `--capture ansi` adds a terminal snapshot to the wait reply and combines with
`--result`. `result.kind` is then `terminal` and `result.capture` holds the visible terminal,
chrome and older output included. Treat it as terminal content, not an assistant message.

**Asking.** To get an answer from another agent, ask it. A request reaches the agent without
interrupting it, and its answer is the agent's own reply text:

```bash
rozi agents ask --target <PANE_ID> --wait --timeout 30m --format text -- 'Review the parser changes in src/parse.rs'
```

- `--target <PANE_ID>` asks the agent on screen in that pane. Pass `--ref` instead when a
  replacement agent in the pane must not receive it, or for an agent that is not on screen.
- `ask`, `reply`, and `await` go to the session of the pane you run them in. For another session
  pass `--session <NAME>`, and for another host `--remote <HOST> --session <NAME>`. The request
  then has no asker there: it carries your agent and pane, a named session, and your host for
  `--remote` as a label, and the other agent sees it as asked from outside its session.
- Run `ask --wait` as a **background command** when your harness has them. Your turn can end, the
  command exits with the answer as its output, and you are notified then. Ask several agents at
  once with one background command each. Keep `--format text`: without it, captured output is JSON.
- **Follow-ups.** Ask the same agent again to continue: it is the same conversation and the agent
  keeps its context. Requests between the same two agents share a `conversation`, which the
  Agent conversations view draws as one thread. From another session or host, pass
  `--follows <ID>` with your earlier request's id to join its conversation.
- Use `agents ask --no-reply --target <PANE> -- <TEXT>` for a message that needs no answer.
  It reaches `delivered` when rozi sees the id, the agent reports reading it, or the message
  starts a turn on an idle agent. Consecutive messages for one agent arrive together.
  After five minutes, queued questions and messages can reach a working agent that takes
  follow-ups, in order and with the same safeguards as `--now`.
- **Long text.** Pipe it with `ask --stdin` (up to 64 KiB). Text over 4 KiB reaches the other
  agent as its first line and `rozi agents request <ID>`, which prints all of it. Run that when a
  request or message you receive ends that way.
- **Files.** `--attach <FILE>` (repeatable, up to 16 files of 16 MiB) sends a screenshot, log, or
  any other file with the request; the other agent gets their paths after your text. With
  `--remote`, Rozi copies them to that host first. Do not paste your own local paths into the
  text for an agent on another host: they do not exist there.
- `ask --wait` prints `asked <ID>` on stderr at once, and after the answer a `note:` line when it
  is not a reply; a harness that merges stderr shows both around the answer. If the wait fails or the
  process is killed, the request and its answer stay in the session: collect it with
  `rozi agents await <ID>` or `rozi agents request <ID>` (list lost ids with
  `rozi agents requests --outgoing`) rather than asking again. For long work, await again after a
  timeout rather than giving `--timeout` a huge value.
- Exit 4 from `ask --wait` or `await` means an incoming request needs your answer first. Reply to
  the request shown in text or `data.incoming` in JSON, then await the original id again.
- **Is it a real reply?** With `--format text`, stdout is only the answer. When the agent's turn
  ended without `agents reply`, the answer is its last message or its screen, and stderr says
  `note: not a reply …`.
  With `--require-reply`, fallback answers, failed requests and cancellations all exit 3.
  In JSON, `response.source` is `agent-cli` for a reply.
  `agents requests --format json` lists each request's `response_source` without the text, and
  `agents request <ID> --format json` shows one in full: `prompt`, `state`, and `response` with
  `text`, `source`, `complete`, and `truncated`.
- The other agent replies by running `rozi agents reply`, which connects to Rozi's local socket.
  Codex's `workspace-write` sandbox counts that as network and denies it, leaving you a
  `source: "terminal"` answer: its screen, not its reply. Start Codex with
  `-c sandbox_workspace_write.network_access=true`, or outside the sandbox.
- Rozi normally types the request once the target is stopped, shows no dialog, and nobody has
  typed into its pane and its screen has not changed for two seconds. Text the user left unsent in
  Claude Code's or Codex's prompt holds it back too. Until then it is `queued`, with a `reason`, and
  `active` once typed in. If the agent neither starts nor shows the request within ten seconds, it
  is typed once more only if the screen is unchanged. Mid-turn requests are never retyped.
  Without evidence they fail at rest. If that leaves an earlier answer ambiguous, read the pane
  or ask again. A late explicit reply still counts in either case. Check `delivery`
  in JSON for `typed`, `shown` (id seen on screen), or `read` (acknowledged by the agent).
- **Now.** `--now` types the request in at once, even while the agent works or answers another
  request. Check for `"follow_ups": true` in `agents list --format json` before sending an addendum
  to work already under way. It is refused while the agent shows a dialog, someone is typing into
  its pane, or its prompt holds unsent text; ask again later, or without `--now` to queue it.
- Without `--wait`, `ask` returns the request and its `id` at once; `rozi agents await <ID>
  --timeout <DUR>` waits for it later. A timeout leaves the request in place, so await again.
- `agents prompt` types exact text, such as a slash command, and its `--result` falls back to the
  terminal. Use it when the input itself matters, not to collect an answer.

**Answering.** A request that arrives in your own prompt starts with
`Request <id> for <your handle> from <asker>`, the asker named by handle when it is an agent, and
`following <id>` when it continues a conversation, and ends by naming the reply command. Pipe
the whole answer to it; the reply text is all the asker receives. With `--format text`,
`reply` prints one line instead of the request as JSON:

```bash
rozi agents reply <ID> --format text --stdin <<'EOF'
The parser is fine; the lexer drops a trailing newline in src/lex.rs.
EOF
```

- To answer after your turn ends, such as when a background command finishes, run
  `rozi agents reply <ID> --format text --later` before the turn ends, then `reply` when you have the answer.
  Otherwise the end of your turn answers the request with your terminal. You can take other
  requests meanwhile. While you owe more than one request, an `ask` you make for one of them
  needs `--for <ID>`.
- If your harness asks before each command, an approval for `rozi agents` keeps requests flowing;
  without it, the other agent's request waits on your approval.
- If `await` refuses because the other agent has asked you something (a wait cycle), read that
  request with `rozi agents request <ID>`, `reply` to it, then await again. A background `ask
  --wait` leaves your turn free, so requests to you still arrive.
- `rozi agents requests --incoming` or `--outgoing` lists them, and `rozi agents cancel <ID>`
  withdraws one you asked. A request is `queued`, `active`, `answered`, `failed`, or `cancelled`.
  Cancelling an `active` request does not take it back from the agent, which may still act on it.

**Failures.** They distinguish a gone agent, a replacement, a stale reference, and a timeout. Do
not blindly retry them. When `agents prompt` refuses because the pane does not say which
conversation is on screen, check the screen before typing anything. An agent's prompt can read text
and Enter that arrive together as a paste and leave the text unsent, so send the text first, then
`Enter` in a separate `send-keys`, and confirm the agent started.

## Arrange panes

Change the user's layout only when the user asks. Every write names what it changes and never
moves focus:

```bash
rozi layout set --workspace 2 master
rozi layout set --workspace 2 master --master-ratio 0.6
rozi pane set --target <PANE_ID> --floating true --rect 10,5,80,24
rozi pane set --target <PANE_ID> --fullscreen false --if-revision <REVISION>
rozi pane set --target <PANE_ID> --split-ratio 0.6      # Dwindle
rozi pane set --target <PANE_ID> --width-ratio 0.5      # Scrollable
rozi pane set --target <PANE_ID> --minimized true      # floating panes only
rozi pane move --target <PANE_ID> --workspace 3
rozi pane move --target <PANE_ID> --to-session <NAME> --workspace 2
rozi pane swap --target <PANE_ID> --with <PANE_ID>
rozi pane close --target <PANE_ID>
```

- The layouts are `dwindle` (each new pane splits another), `master` (one large pane on the left, the
  rest stacked on the right), `grid`, `columns`, `rows`, `scrollable` (full-height columns on a
  strip wider than the screen), `monocle` (one pane at a time), and `spatial` (tiles placed freely
  on a canvas).
- Each ratio works only with the layout that uses it; anything else fails with `unsupported`.
- Writes set a state, so repeating one returns `changed:false`.
- Pass the `revision` from `layout get` as `--if-revision`. A layout someone changed meanwhile
  then fails with `conflict` instead of being overwritten; read the layout again.
- `pane close` ends the pane's process without asking.

These need a UI and act on what the user sees, so run them only when the user asks:

```bash
rozi focus <PANE_ID>
rozi switch-workspace <1-9>
rozi move-to-workspace <1-9>
rozi run-action <ACTION_ID>                  # never guess an id
```

When asked to show panes together, use `rozi linked add --target <PANE_ID>` for a pane in
the current session. For another open session, pass its exact `link` from
`rozi list-panes --scope attached --format json` to `rozi linked add --ref '<JSON>'`.
This places a live tile in the active workspace and may resize the program for all viewers.
Target the original pane in its own session for input or capture.

`rozi linked hide` removes the tiles here. `rozi linked show` places the remembered links here.
`rozi linked remove --ref '<JSON>'` removes a tile and forgets the link. The original keeps running.

A move between sessions keeps the program running on the same host. Use the returned `data.pane`
reference for later commands. Inside a moved pane use `--target self` without `--session` for
your own pane. `ROZI_PANE` still names the number at launch.

## Record a pane or the UI

To watch a pane over time rather than sample it, record it:

```bash
rozi --session dev record start --target <PANE_ID>     # the reply's `path` is the file
rozi --session dev record mark "<label>" --target <PANE_ID>
rozi --session dev record stop --target <PANE_ID>
rozi record export <FILE> --to png-frames <DIR>        # or --to cast <FILE>
```

- The session server writes the file and names it on its own host; pass an absolute `--output` to
  choose it. The pane's title shows `● REC` while it records.
- From a local session pane, drop `--session`: the request goes to that pane's own session
  (`ROZI_SESSION_INSTANCE`), even when another session is on screen, and each command acts on the
  calling pane unless given `--target`. A scratch or popup pane still needs `--session`.
- To record what the user sees, chrome included, run `rozi record start ui` in a pane inside Rozi
  and `rozi record stop --ui` to finish. The UI writes the file on its own machine and shows a
  `● REC` chip on its bar, or `● UI REC` in a fullscreen pane's title.
- For video, `--to video-frames <DIR>` pads the PNGs to a fixed canvas across terminal resizes.
  Both frame exports write `frames.ffconcat` with actual durations; give it to ffmpeg rather than
  assuming a constant frame rate. For a short animation review, start with `--max-fps 60`.

Record one of the user's panes or their UI only when the user asked: the file holds everything
shown, real timers and subprocess output included.

## Talk to the user and to scripts

```bash
rozi status working --reason 'running tests'
rozi status --clear
rozi --session dev status --target <PANE_ID> working --reason 'running tests'
rozi --session dev status --clear --target <PANE_ID>
rozi notify 'tests failed' --title Build --level error
branch=$(git branch --format='%(refname:short)' | rozi pick --title Branch) || exit 0
name=$(rozi prompt --title 'Branch name') || exit 0
rozi subscribe pane-exited pane-status-changed
rozi actions list --format json              # a session's deployed actions, with their schemas
rozi invoke <EXT>.<ACTION> --args-json '{}'  # a deployed action's JSON result is in data.result
```

- `status` sets the status the UI shows for a pane; set it on your own pane during long work.
- Use `notify` only for results the user cannot already see.
- `pick` prints the chosen input line and `prompt` the entered text. Cancellation exits 1.
- `subscribe` streams `{event,data}` JSON rows. `rozi --session <NAME> subscribe
  [--snapshot | --after INSTANCE:SEQ]` streams a session's typed records with no UI.
- `publish` is a long-lived bidirectional stream: write complete `{"rows":[…]}` snapshots and read
  `{"activate":"<id>"}`. Closing it withdraws the rows. Its rows are activities unless it opens
  with `--kind agent`. `status` is an activity too; only agents appear in `rozi agents`.

A session endpoint refuses requests carrying `ROZI_EXTENSION`, because it cannot validate the
extension generation. Clear the variable only when the caller is a person who inherited it, not
the extension itself.

## Sessions, remote hosts, and worktrees

```bash
rozi sessions list --format json
rozi sessions attach <NAME> [--read-only | --follow | --take-control]
rozi sessions new <NAME> [--profile <PROFILE> | --cwd <DIR>]
rozi sessions new <NAME> --detach [--cwd <DIR>] [--no-resurrect] [--remote <HOST>]
rozi sessions restart <NAME>                  # start it again, ending its programs
rozi sessions upgrade <NAME>                  # the same, from its snapshot on this rozi version
rozi sessions share <NAME> --user <USER> [--role viewer|editor|controller]
rozi sessions shares <NAME>
rozi sessions unshare <NAME> --user <USER>
rozi sessions kill <NAME>
```

`restart` and `upgrade` end every program in the session, and `share` gives another OS account on
the host access to it. Run them only when the user asks.

`sessions attach` and `sessions new` without `--detach` open a UI, so they are for a person at a
terminal. `sessions kill` destroys the named server and all its PTYs for every client. Never use it
as a generic process killer.

To control a session on another host, put `--remote <HOST>` (an SSH alias or `ssh://` URL) in front
of `--session`. The command is forwarded over SSH and answered exactly as a local session would
answer it:

```bash
rozi --remote workbox --session dev list-panes --format json
rozi --remote workbox --session dev agents wait --target <PANE_ID> --until quiescent --timeout 5m
rozi sessions list --remote <HOST>
rozi sessions kill <NAME> --remote <HOST>
```

`--remote` without `--session` is refused for control commands: they address a session server,
never the far host's UI. An older Rozi on that host reports version skew.

Paths resolve on that host. Quote `~` and relative ones (`--cwd '~/src/app'`) so your own shell does
not expand them first.

### Forward remote ports

To open a server running on another host here, forward its port through the user's running UI:

```bash
rozi ports forward 3000 --remote workbox                    # 127.0.0.1:3000, or a free port if taken
rozi ports forward 8080 --remote workbox --local-port 9080
rozi ports list --format json
rozi ports close 3000 --remote workbox
```

Read the local port from the reply. A forward survives session switches and closes when the UI quits
or disconnects from the host.

### Agents on a trusted peer

`--peer <PEER> --session <NAME>` reaches a machine configured under `[remote.peers.<PEER>]`, or one
whose rozi is connected to this host and lets agents here write back, even behind NAT:

```bash
rozi --peer laptop --session dev agents list --format json
rozi --peer laptop --session dev agents ask --target codex-1 --wait --timeout 30m --format text -- 'Tests pass on workbox.'
```

Such a bridge allows only `agents list`, `ask`, `await`, `request`, and `cancel`, with attachments.
Setting up peers is up to the user, in **Agent peers…** in the command palette.

### Worktrees

Git worktrees live on the session host, and `--remote <HOST>` goes before `worktrees`:

```bash
rozi worktrees list [--cwd <DIR>] --format json
rozi worktrees create <BRANCH> [--base <REV>] [--path <DIR>] --format json
rozi worktrees remove <BRANCH|PATH> [--cwd <DIR>] [--force] [--keep-branch | --delete-branch local,remote]
rozi worktrees unlock <BRANCH|PATH> [--cwd <DIR>]
rozi worktrees exclude [DIR]
```

- `worktrees open` and `create --open` attach a UI, so run them only for a person at a terminal.
- A bare name is matched both as a branch and as a path from `--cwd`. When those are different
  checkouts the command fails; pass `--branch <NAME>` or `./<NAME>` to choose.
- Removal follows the host's `[worktrees] delete_branch` setting. Pass `--keep-branch` to
  preserve both copies. Removal refuses a checkout that is locked or that a session records
  as its origin.
- In `list` JSON, a checkout's `lock` holds Git's `reason` and `stale`, which is true when the
  process the reason names has exited. Unlock only a stale lock unless the user asks: another
  agent may still be working in a checkout with a live lock.

## Diagnose rozi and extend it

- `rozi doctor` prints a report about the installation and configuration, safe to put in a bug
  report. `rozi metrics` shows what a running rozi uses.
- `rozi extensions new <ID>` creates an extension that can add commands, sidebar tabs, and actions,
  and `rozi extensions check <PATH>` validates it. `rozi extensions list` shows the installed ones.

## Safety

- Mutate, close, or kill only panes and sessions the user explicitly requested or you created.
- `not-controller` means another client is arranging the session and cannot take the change: a
  follower UI, a guest's or read-only controller, or one on an older rozi. Treat the failure as
  final until control changes hands.
- Input lock can block writable followers and session endpoints. Do not bypass it or retry.
- A read-only client cannot type, set status, or change layout. Do not retry those failures.
- `[session] on_attach` defaults to `"ask"` when another client controls the session. `"follow"`
  follows without prompting; `"take"` takes or requests control under the running server's policy.
  `sessions attach --follow` and `--take-control` override it for one attach and conflict with
  each other and with `--read-only`.
