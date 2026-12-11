---
name: rozi-ui-snapshot
description: >-
  Capture rozi headlessly with tui-lipan and diagnose blank panes. Use for component sketches,
  deterministic input, layout inspection and snapshot timing. Use rozi-visual for live motion.
---

# Headless rozi captures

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

Read `focus_key` before sending Tab. Target `click:#id` with an explicit `automation_id`.
A reconciliation key alone cannot be clicked by ID. Use `click:12,7` for an unkeyed cell.
For the framework API see `.agents/skills/tui-lipan-visual/SKILL.md` in the sibling
tui-lipan checkout or the pinned crate's snapshot implementation.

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
