---
name: rozi-ui-snapshot
description: >-
  Capture and drive rozi headlessly with tui-lipan. Use for component sketches, UI scenarios
  rechecked on save, width sweeps, layout and focus inspection, blank panes and snapshot timing.
  Use rozi-visual for live motion.
---

# Headless rozi captures

| Goal | Use |
| --- | --- |
| See one screen | A snapshot, below |
| Check that keys lead to a result, or recheck it on save | [A scenario](#check-a-flow) |
| Find a size where controls vanish or lose focus | [A width sweep](#check-a-flow) |
| Judge a component's look in many states | [A kept sketch](#keep-a-reusable-sketch) |

## Inspect an existing screen

A normal rozi build includes PNG support. Use a short private runtime root and an owned named
session so the server can be stopped even after the snapshot client exits. For a still, turn
off the session transition. An early frame of the portal can hide everything except the cursor.

```sh
cargo build
(
  set -eu
  bin="$PWD/target/debug/rozi"
  lab=$(mktemp -d /tmp/rz.XXXXXX)
  mkdir "$lab/config" "$lab/home"
  printf '[animations]\nsession = "off"\n' > "$lab/config/config.toml"
  export HOME="$lab/home"
  cd "$lab"
  "$bin" --runtime-dir "$lab" sessions new snap --detach --no-resurrect --cwd "$PWD"
  trap '"$bin" --runtime-dir "$lab" sessions kill snap' EXIT
  TUI_LIPAN_SNAPSHOT="$lab/snap.png" TUI_LIPAN_SNAPSHOT_SETTLE_MS=1800 \
    TUI_LIPAN_SNAPSHOT_VIEWPORT=80x24 "$bin" --runtime-dir "$lab" sessions attach snap
)
```

Open the printed PNG. Check narrow and roomy sizes, focus, clipping, long labels, Unicode and
empty states. Use synthetic data. Prompts can expose the real username and hostname even in a
temporary home. Remove the scratch directory after review. Use [rozi-visual](../rozi-visual/SKILL.md)
for handoff screenshots and real-time interaction.

## Drive a state

Add variables to the snapshot invocation. The framework's `cargo snap` alias is unavailable in rozi.

| Need | Variable or script step |
| --- | --- |
| Several sizes | `TUI_LIPAN_SNAPSHOT_VIEWPORTS=80x24,140x40` overrides the single viewport |
| Initial subprocess output and reveal | `TUI_LIPAN_SNAPSHOT_SETTLE_MS` waits in real time before the script |
| Input | `TUI_LIPAN_SNAPSHOT_SCRIPT='key:ctrl+a; key:s; wait:400'` |
| Async work started in the script | `sleep:500` pumps messages for 500 real milliseconds |
| Animation or framework timer | `wait:200` advances virtual time. `TUI_LIPAN_SNAPSHOT_ADVANCE_MS` runs last |
| Tree and focus | Set the output to `$lab/tree.md` and `TUI_LIPAN_SNAPSHOT_DIAGNOSTIC=1` |

Read `focus_key` before sending Tab. Shared dialogs and their fields have automation IDs in debug
builds, such as `#rozi-session-picker`. Reach the rest by role and name, as in `click:@button=Commands`,
or by cell with `click:12,7`. A click on a control behind a dialog fails with `NOT_ACTIONABLE`.
For the framework API see `.agents/skills/tui-lipan-visual/SKILL.md` in the sibling
tui-lipan checkout or the pinned crate's snapshot implementation.

## Check a flow

Run these through [the wrapper](../../instructions/development.md#lipan-commands), which gives
each run a private session. Start from [pickers.yaml](../../../tools/ui-scenarios/pickers.yaml).

```yaml
version: 1
viewports: [60x20, 100x30]
steps:
  - act: 'wait-for:exists,@terminal,4000'
  - act: 'key:ctrl+a; key:s; wait:600; wait-for:exists,@list-item=lab,2000'
  - expect: { id: rozi-session-picker, visible: true, unclipped: true }
```

```sh
tools/ui-scenarios/lipan verify --scenario /absolute/scratch/flow.yaml --accessibility --json
tools/ui-scenarios/lipan diagnose --scenario /absolute/scratch/flow.yaml --sweep 40..120:10x24 --json
printf '%s\n' 'act key:ctrl+a; key:s; wait:600' 'tree @dialog' 'inspect focused' |
  tools/ui-scenarios/lipan debug --viewport 80x24 --json
```

- `--accessibility` audits the final screen at each viewport. End the flow on the dialog
  you want to check. For intermediate screens, call `TestBackend::audit_accessibility()`
  after rendering. Errors fail verification. Review warnings separately.
- `expect` needs an automation ID and reads that control alone. Check a dialog's rows and text
  with `wait-for:exists,@list-item=Rename pane,2000` in an `act`. List what is there with `tree`.
- Every viewport attaches to the same session. Open overlays are private to each run, but panes,
  names and layout carry over, so undo such changes or give the scenario one viewport.
- A failure names the first failed step, what surrounds the control and the source line of its ID.
  Its `reproduce` command misses the session. Rerun as
  `tools/ui-scenarios/lipan debug --scenario FILE --viewport WxH` and send `continue`.
- To see what a step or an edit changed, save `snapshot /absolute/scratch/before.json` and
  `after.json` in `debug`, then run `lipan diff before.json after.json --json`.
- `name_does_not_fit` on footer hints such as `submit (enter)` is expected. Look into errors, and
  into other warnings at sizes people use.
- `debug` withholds typed input that may have reached a pane, so `save` cannot replay it. Write
  the scenario by hand.
- Prefer `expect` to `screenshot` steps, since the [dialog gallery](../rozi-ui/SKILL.md#reuse-the-shared-dialogs)
  tracks appearance. Keep a scenario in `tools/ui-scenarios/` only for a flow others will recheck.

## Diagnose a blank capture

Capture the diagnostic tree before changing layout. An absent widget points to state or
conditional rendering. A zero-area node points to sibling sizes, padding, gaps or flex defaults.
Valid rectangles do not prove visibility. Check async readiness, the session transition and
pane opacity. Try `enabled = false` under `[animations]` in the scratch config to isolate motion.
Virtual time cannot make a server or shell respond.

## Keep a reusable sketch

For a visual judgment without an assertion, add a scenario to
[ui_sketches](../../../tools/ui-sketches/main.rs). Run
`cargo run --features ui-snapshot --example ui_sketches -- worktree-picker` with your scenario
name and inspect the printed files. Keep the rendering on the production view. For behavioral
regressions use [the testing guide](../../instructions/testing.md).
