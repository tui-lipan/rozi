# Runtime ownership

The terminal and desktop entry points share one tui-lipan component, `AppRoot`. Startup policy
lives in `src/app/startup.rs`. A profile describes what to launch and where to place it.
A running session holds the actual processes. Named sessions survive detach and quit. An untouched
temporary session can close immediately. A temporary session with work needs a keep decision.

## Runtime invariants

| Owner | Responsibility |
| --- | --- |
| Session server | PTYs, session event order, deployed automation generations, session action execution and the authoritative shared layout |
| Controller | Proposes shared edits and applies their local placement consequences |
| Follower | Reconciles server revisions, retaining the live screens of surviving panes |
| Each client | Parses raw output into its own `TerminalScreen`, owns focus, active workspace, overlays, copy/search, scrollback position and theme |

Both UI and headless operations edit the document in [src/layout/shared/](../src/layout/shared/).
A shared spawn and its layout commit form one transaction. Metadata including per-pane history
capacity precedes layout and replay. Reload affects future panes only. See
[shared layout and pane authority](shared-layout-authority.md) for controller reconciliation,
follower lifecycle and restore, and [wire compatibility](wire-compatibility.md) for mixed releases.

## From input to a frame

1. `AppRoot` or the focused terminal sends keys through [routing](../src/input/routing.rs).
   Pane input goes to the session server. [Actions](../src/actions.rs) dispatch app operations.
2. UI control requests enter through [the listener](../src/ops/control_listener.rs).
   The [session endpoint](../src/session/server/headless.rs) answers from server state and
   refuses operations that require client-local state.
3. [Updates](../src/update/mod.rs) synchronize app state after dispatch.
   [Workspace rendering](../src/view/workspace.rs) combines tiled and floating layers.
   Splits use the focused tile's aspect ratio and `layout.split_width_multiplier`.
   Terminal dimensions snap to avoid repeated PTY resize and SIGWINCH reflow.

## Native app pane experiment

Build both executables and run the desktop client with a private session from the repository root.

```sh
cargo build --locked
cargo build --locked --manifest-path desktop/Cargo.toml --features native-pane
lab=$(mktemp -d /tmp/rz.XXXXXX)
target/debug/rozi --runtime-dir "$lab" sessions new lab --detach --no-resurrect --cwd "$lab"
desktop/target/debug/rozi-desktop --runtime-dir "$lab" sessions attach lab
target/debug/rozi --runtime-dir "$lab" sessions kill lab
```

With this feature the first window shows a shortcut guide beside the session when at least
90 columns and 10 rows remain after the sidebar docks. Press `F6` or click the list to focus it.
The guide shows a complete key sequence per command. While focused, it suspends terminal
shortcuts, including clipboard paste and prefix forwarding. Scroll with the wheel, arrow keys
or `PageUp` and `PageDown`. Press `Esc` or `F6` to return to
the terminal. A smaller window gives the session all available columns and restores terminal
focus. The usual terminal forwarding of `F6` applies when the guide is absent.

The [guide](../src/view/native_pane.rs) is a child component of the window's `HostedApp`.
Its PNG, scroll view and animated focus transition share the host renderer, input loop and
theme. Set `animations.enabled = false` or `desktop.effects = "plain"` to skip motion.
The client reserves space before calculating terminal sizes. The guide has no PTY, pane ID
or shared layout entry. Other attachments can still see the controller's terminal sizes.
Only trusted components compiled into the client run here. Launching a component from a
shell and restoring its state across reconnects remain outside this experiment.
