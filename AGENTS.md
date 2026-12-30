# Working on rozi

rozi is a Rust 2024 tiling terminal multiplexer built on tui-lipan. Every PTY belongs to a
session server. A client showing panes must attach to that server. The startup picker can run
without an attachment.

## What belongs in rozi

rozi owns where and how a process runs and reports what it can observe. The user decides what
to run. Give coding agents first-class support alongside shells, editors and development servers.
Someone using only Neovim and SSH should never have to configure an agent.

Before adding a feature to core, ask two questions.

- Does it need something rozi controls, such as the PTY, session host, live pane state or placement?
- Would it still be useful if agents became much more capable or the user switched tools?

Keep discovery, launch, status, communication and session persistence in rozi. Expose the same
operations to people and scripts. Leave task assignment, reviewer roles and model selection to
users, skills or extensions. The agent CLI owns provider APIs, model catalogs and flag precedence.

For example, rozi can launch a saved `Review` command and pass its arguments intact. A skill
decides when to request a review. Show a configured `--model` as a launch preference. Only report
the active model when the agent reliably supplies it. Never infer a default from recent use.

## Protect live sessions and local work

- From outside a lab, put `--runtime-dir "$lab"` first on each test command. Use a short private
  directory from [the isolated run recipe](.agents/instructions/development.md#isolated-run).
  Stop only sessions you created, by name in that same directory. Never kill rozi by process name.
- Keep test reads and writes out of real config, state, data, cache and runtime directories.
  In integration tests call `rozi::test_support::isolate_user_dirs()` before building `AppRoot`.
- Preserve unrelated edits. Never hand-edit `target/` or commit build output, personal config,
  credentials, logs, socket paths or private captures. Review and scrub any required fixtures.

## Check the affected paths

- Trace input through the TUI and desktop client, UI control socket and headless `--session`
  endpoint as applicable. Check local and SSH attachments, controller and follower, reconnect
  and restore. Preserve [wire compatibility](dev/wire-compatibility.md) across releases.
- Put new OS-specific behavior behind `src/platform/`. Consider Linux, macOS, Windows and NetBSD.
  Check server and client pane state together when output or replay changes.
- Show each outcome once, where the user is looking. Before adding a toast, check
  [what the UI already shows](.agents/skills/rozi-ui/SKILL.md#feedback-and-copy) when the action finishes.
- Update user docs with changed behavior, CLI, configuration and workflows. A fix that matches
  existing docs needs no new prose. For a visible UI change, use `rozi-visual` and attach an
  isolated PNG to the PR or handoff. Keep hostnames and personal paths out of it.
- Check whether your change makes any guidance in root or nested `AGENTS.md` files,
  `.agents/instructions/` or `.agents/skills/` inaccurate. Update or remove stale guidance
  in the same commit as the change.
- For a breaking change, mark the commit or PR title with `!` and explain migration under
  `### Breaking changes`. See [the criteria](.agents/instructions/git-contributions.md#breaking-changes).

## Commands

Use Cargo with Rust 1.96+. Run Cargo commands serially to avoid build-lock contention.

- Focused example — `cargo test --test pane_suite pane_slide_smoke`.
- Rust application handoff — `sh tools/check` runs the [local baseline](CONTRIBUTING.md#development-workflow).
  Also run `cargo build` for broader features. CI features and platforms vary by job.
- UI flow at two sizes, half a second once built — `tools/ui-scenarios/lipan verify --accessibility
  --scenario tools/ui-scenarios/pickers.yaml`. [Set up `lipan`](.agents/instructions/development.md#lipan-commands) first.
- Agent guidance — `python3 tools/conformance/agent_guides.py`.

## Read before editing

Read every `AGENTS.md` on the path from the repository root to the file. Also read the matching
guides below, even for changes outside the subsystem.

| When changing | Read |
| --- | --- |
| Builds, runs or CI | [Development](.agents/instructions/development.md) |
| Terminal replay or benchmarks | [Replay](dev/terminal-engines.md) or [benchmarks](dev/benchmarks.md) |
| Runtime ownership, sessions, panes or layout | [Architecture](dev/architecture.md) |
| Session protocol, shared layout document or resurrection format | [Wire compatibility](dev/wire-compatibility.md) |
| Platform, IPC, clipboard, shell integration or untrusted input | [Platform and security](.agents/instructions/platform-security.md) |
| Actions, config, control, hooks or process environments | [External contracts](.agents/instructions/config-actions.md) |
| Placed workers, extension state or logs | [Extension runtime](src/extension_runtime/AGENTS.md) |
| Adding, changing or removing tests, fixtures or benchmarks | [Testing](.agents/instructions/testing.md) |
| User docs, examples or website | [Documentation](.agents/instructions/documentation.md) |
| Framework behavior, dependencies or either lockfile | [Framework and dependencies](.agents/instructions/framework.md) |
| Breaking changes, commits, history, PRs, pushes or releases | [Git and contributions](.agents/instructions/git-contributions.md) |

## Workflows

Without native skill support, open the linked `.agents/skills/<name>/SKILL.md`.

| When | Skill |
| --- | --- |
| Component wiring, focus, dialogs, overlays, prompts, feedback, toasts or animation | [rozi-ui](.agents/skills/rozi-ui/SKILL.md) |
| Headless sketches and captures, UI scenarios, width sweeps or invisible panes | [rozi-ui-snapshot](.agents/skills/rozi-ui-snapshot/SKILL.md) |
| Live UI review, pane previews, PNGs or recordings | [rozi-visual](.agents/skills/rozi-visual/SKILL.md) |
| Agent detection rules or real screen fixtures | [agent-screens](.agents/skills/agent-screens/SKILL.md) |
| Authoring, testing or documenting an extension | [rozi-extension](.agents/skills/rozi-extension/SKILL.md) |

## Handoff

Report affected paths, checks and results, including failures and unverified platforms or behavior.
These are project defaults. Flag a conflict with the task and ask before departing from them.
