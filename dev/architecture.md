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

### Launch a local tui-lipan program

The same opt-in build accepts a trusted **absolute executable path** in place of the guide.
The [checkpoint example](../examples/native_app.rs) runs in either a terminal or a native
pane. Run these commands from the repository root with Cargo's default target directories.

```sh
cargo build --locked --example native_app
demo="$PWD/target/debug/examples/native_app"
"$demo"  # ordinary terminal, press n to add a checkpoint and q to quit

lab=$(mktemp -d /tmp/rz.XXXXXX)
target/debug/rozi --runtime-dir "$lab" sessions new lab --detach --no-resurrect --cwd "$lab"
desktop/target/debug/rozi-desktop --runtime-dir "$lab" --native-app "$demo" sessions attach lab
target/debug/rozi --runtime-dir "$lab" sessions kill lab
```

Press `F6` to enter the app, then `n` or click the button. Scroll the history with the
wheel. Press `Esc` or `F6` to return to the shell. A narrow window temporarily hides the
app and keeps its state. Quitting with `q` gives the session back the column. Closing the
window terminates the child and its process group. An app runs with your local privileges,
even when the session is remote. There is no sandbox. Only the local command line can select
an app. The executable runs directly, with no shell interpolation and no request through a
server, extension, config file or existing window. Sessions and restarts do not restore it.

To adapt your own component, copy [client.rs](../examples/native_app/client.rs) and
[wire.rs](../src/ops/native_app/wire.rs) beside your main file. The helper uses
`tui-lipan` 0.62 with `image` and `terminal-serde`, `serde` 1 with `derive`,
`serde_json` 1 and `base64` 0.23. Your app need not depend on Rozi or a window toolkit.

```rust
mod client;
mod wire;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    client::run(tui_lipan::App::new(), MyApp, ())
}
```

Pass the root's properties as the last argument. Reserve `--rozi-native-v1` as the first
argument and use stderr for logs. In that mode the helper runs a `HostedApp` and exchanges
bounded JSON lines over stdin and stdout. Otherwise it mounts the same component in the
terminal. The desktop forwards key presses, clicks, focus changes, scroll and resize events
and draws styled cells and visible image crops through its own GPU renderer. It keeps only
the newest pending frame. A message can occupy up to 4 MiB including the newline. A frame
can carry up to 32 image regions totalling 524,288 pixels at a nominal 10 × 20 pixels per cell.

This prototype targets small local tools. It flattens child surfaces into one grid and
approximates cursors with reverse video. It does not forward clipboard access, IME composition,
dragging, accessibility actions or other host services. The private v1 stream is independent
of the Rozi session protocol. Use matching copies of the helper and desktop.
