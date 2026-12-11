---
name: agent-screens
description: >-
  Collect real coding-agent screens for rozi detection. Use when changing builtin.toml, diagnosing
  a wrong or flapping badge, adding a screen fixture or checking which states lack evidence.
---

# Capture agent detection evidence

**Never drive the agents or answer their prompts.** Have the user set each state, confirm
readiness or skip it. Capture the unanswered screen before asking the user to proceed.
An answered trust prompt can remain visible and produce a false positive.

## Prepare a lab

Use a dedicated, authorized rozi UI. The scripts use the debug binary if built and otherwise
`rozi` on PATH. Set `ROZI_SOCKET` to the lab UI and `ROZI_CONFIG` to its actual config before
launching. Check both. Detection runs on the session server, so start a fresh lab server
from the changed binary when testing new rules.

```sh
python3 .agents/skills/agent-screens/scripts/gaps.py --ready
workdir=$(mktemp -d /tmp/rz-agent.XXXXXX)
python3 .agents/skills/agent-screens/scripts/lab.py launch --cwd "$workdir" --all-ready
```

- `gaps.py` combines [the manifest](../../../src/agent_detection/builtin.toml),
  [fixtures](../../../tests/fixtures/agents/) and [evidence ledgers](../../../src/agent_detection/fixtures.rs).
  Omit `--ready` for the whole corpus.
- Replace `--all-ready` with specific IDs to limit launch. Use only a disposable working
  directory. The launcher seeds a README and the last checkpoint can delete it. Installed
  shims may download programs or change global configuration. Check before launching them.
- Use fresh workspaces. The launcher groups six panes for grid layout, calculating toggles from
  the configured default. Use `--no-layout` for manually arranged workspaces. Narrow panes wrap
  status lines and change the evidence. Check the actual screen size.

## Capture each state

Follow [the checkpoints](references/checkpoints.md) one at a time. Give the user the exact
prompt. A trust prompt requires a directory the agent has never seen. A sign-in screen or an
auto-approved action cannot provide evidence for an unanswered prompt.

```sh
python3 .agents/skills/agent-screens/scripts/capture.py --expect blocked
python3 .agents/skills/agent-screens/scripts/capture.py --expect working --watch 60
```

By default the script reads all agent panes. Limit it with `--target 12 15` using actual lab
IDs. It writes scrubbed candidates under `target/agent-screens/` and reports the detected state.
Compare that state with each screen. Watch a long streaming answer as well as a short one.
A `footer` rule sees only the last eight non-empty lines. A moving spinner may drift above them.
Keep negative screens for answered dialogs and quoted prompts.

## Admit evidence

- Review every candidate for private data. Preserve the live chrome and last eight non-empty
  lines exactly after scrubbing. Trim only unrelated transcript above them.
- Write cases in `tests/fixtures/agents/<id>.toml`. Comment each with the regression it catches.
  Reserve `source = "capture"` for real screens. If evidence is unavailable, record the gap in
  `AWAITING_EVIDENCE` and remove that entry when a fixture lands.
- Run `cargo test --lib agent_detection::fixtures` against the entire corpus. Check positives,
  idle and working negatives, and distinct trust, approval and question screens.
