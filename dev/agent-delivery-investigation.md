# Agent delivery delay investigation

Investigation of multi-hour delivery delays to an orchestrating Claude Code pane running background
shells (`agents ask --wait`), observed on `rozi` v0.2.2 (`b4e1f8b9`) and tested against `master`
(`0934541a`).

## Root causes

### 1. Pane stuck in `working` while idle at Claude's prompt (primary)

- Claude Code keeps OSC 7501 `state=working` (`app=claude-code`) active while any background shell
  outlives a turn. `program_report` (`src/session/server/runtime.rs`) promotes OSC 7501 into a
  `rozi:program-status` report that overrides both screen detection and `claude-rozi-sessions`
  published rows (`agent_occupants` / `effective_row` in `src/session/protocol/agent_runtime.rs`).
- Commit `703cf365` (#514) added `claude_finished_with_background_shell`
  (`src/agent_detection/mod.rs`) to downgrade `ProgramStatusState::Working` to `AgentState::Done`,
  but its 4-line whole-screen regex required `✻ … · N shells? still running` directly above an empty
  `❯` composer and a single `[⏸⏵›»]+ … · N shells?` line at `\z`.
- Real Claude Code v2.1.333 idle screens with background shells fail that regex and pin the pane to
  `working` whenever any of the following appear (verified live in detached sessions):
  - Any line between `✻ …` and the top divider (`ctrl+y to paste deleted text`, `◐ medium · /effort`,
    `Tip:`, update notices, multi-line `※ recap:`).
  - No `✻ … still running` summary (after `/clear`, `/compact`, `/status`, Escape-interrupted turns).
  - Prompt suggestion text on `❯` (e.g. `❯ Try "refactor <filepath>"`).
  - Any extra line above or below the mode/shells footer (e.g. 2-line footer, narrow-pane wrap,
    custom `statusLine`, usage-limit banner).
  - Default permission mode without a `[⏸⏵›»]+` icon.
- Secondary detector finding captured live on Claude Code v2.1.333: `usage_limit_reset`
  (`src/agent_detection/mod.rs`) did not split at ` · `, so
  `⚠ Usage limit reached · limit resets 2pm · clau.de/wrap-up · /upgrade …` failed `reset::lifts_at`
  and never auto-lifted.

### 2. Why waiting messages showed `waiting for the agent to end its turn on request <id>`

- Every delivered request — including `ask --no-reply`, which immediately settles to `delivered` —
  occupies `AgentRequestStore::slots[target]` (`DeliverySlot`) until `settle_request_turn` sees the
  agent stopped and rested (`src/session/server/agent_requests.rs`).
- When one `--no-reply` message (`rq_c5a5c802be030f14`) slipped through during a brief clean idle
  screen (10:23:40), it claimed the pane's `DeliverySlot`. The pane then returned to a non-matching
  idle screen and stayed `working` until 12:28:53; for those 2h05m, `request_readiness` blocked
  every queued request with `waiting for the agent to end its turn on request rq_c5a5c802be030f14`.
- Once the pane finally read as stopped at 12:28:53, six queued items drained in ~52s (one per turn
  on v0.2.2). One newer message (`10:09`) also overtook two older ones (`09:48`, `09:58`) because
  `deliver_queued_requests` re-read `Instant::now()` per iteration and crossed the 2-second quiet
  boundary mid-loop.

### 3. Does `master` (#524) fix it?

Partly, not fully. Reproducing the same scenario on `v0.2.2` and unmodified `master` (`0934541a`)
in detached `--no-resurrect` sessions shows:

- `master` still leaves the idle Claude pane in `working` and holds `DeliverySlot` on the earlier
  `--no-reply` message.
- `#524` fixes: coalescing waiting `--no-reply` messages into one digest, `agents request <ID>`
  showing queued prompt text, and delivering `--no-reply` digests mid-turn after 5 minutes.
- Still broken on `master`:
  1. Regular `ask` requests (`no_reply: false`) never use `mid_turn_digest`, so questions from
     workers still sit queued for hours while Claude is misread as `working`.
  2. `deliver_request` pushed mid-turn `--no-reply` digests onto `DeliverySlot::riders`, hitting
     `MAX_RIDERS` (4) after four digests (~20 min) and blocking further mid-turn digests as well as
     blocking `reply --later` on an active request.
  3. Per-target FIFO ordering across the 2-second quiet boundary was still vulnerable to mid-loop
     clock crossings.

### 4. Other orchestrator failure modes

- **Killed `ask --wait` process:** Dropping the client only removes its `PendingAwait`; the request
  and its answer remain stored on the session server (up to 1024 resolved / 16 MiB until session
  restart). `ask --wait` prints `asked <ID>` to stderr immediately, and lost IDs can be discovered
  with `rozi agents requests --outgoing` and read with `rozi agents request <ID>` or
  `rozi agents await <ID>`. Documented in `docs/agents.md` and `src/skill/SKILL.md`.
- **Turn ending without `agents reply`:** If a worker finishes its turn without calling
  `rozi agents reply` (or starts a background command without calling `rozi agents reply --later`
  first), `settle_request_turn` settles the request from the terminal (`source: "terminal"`,
  `complete: false`) after 2s quiet. Without `--require-reply`, `ask --wait` exits 0 with a stderr
  `note:` line, and any later `agents reply` is refused with `conflict` ("the first answer stands").
  Orchestrators that require structured replies should pass `--require-reply` (exit 3 on terminal
  fallback), and workers that wait on background shells must call `agents reply <ID> --later` before
  ending their turn.

## Fixes on `fix/agent-delivery`

1. `claude_finished_with_background_shell` now matches Claude's live composer box plus footer shell
   counter (`N shell(s)` + `↓ to manage`) while rejecting active title spinners, interrupt/cancel
   hints, live activity rows, dialogs, typed drafts (which drop `↓ to manage`), and active screen
   blockers (`program_report`). `usage_limit_reset` stops at ` · `.
   Typing a draft then flipped the pane back to `working`, and clearing it counted another finished
   run. `claude_turn_is_over` (`src/session/server/runtime.rs`) replaced this check. It also reads
   Claude's OSC 7501 message, `N shell(s) still running` between turns, and keeps a finished turn
   finished until Claude reports again or `claude_turn_on_screen` sees a turn running.
2. Mid-turn `--no-reply` digests store their IDs in `DeliverySlot::digested` instead of `riders` and
   do not consume `MAX_RIDERS`.
3. `deliver_queued_requests` snapshots one `Instant` per pass and prevents later queued requests for
   the same target from overtaking an earlier waiting request on the ordinary delivery path.
4. A draft older than the two-second quiet window no longer lets a request in: `holds_draft`
   (`src/agent_detection/draft.rs`) reads Claude's and Codex's prompts, where typed text is not dim
   and hints are. Other agents' prompts are not read, so only the quiet window protects those.
5. `docs/agents.md` and `src/skill/SKILL.md` document recovering answers after a killed `ask --wait`.

## Confirming delivery

A regression test reproduced a dropped mid-turn question taking the unrelated native answer
to the turn already in progress. The server now remembers each id seen during the run, including
brief appearances on alternate screens. An id after `following` only identifies an earlier
request, even when the header wraps. Unconfirmed follow-ups fail at rest. An earlier question
also fails if counting the unseen frames would change which response it gets. A terminal read
can return the same ambiguous native response, so only an explicit reply can correct that failure.
One-way messages also wait for evidence and an unchanged idle pane gets one retry of the
entire frame.

Questions now use the same five-minute threshold as messages on working agents that take
follow-ups. The queue checks the oldest waiting item per agent, stops a digest at a question,
and keeps later messages behind a question waiting for a free follow-up slot.
