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

## Native applications in shell panes

Build both executables and run the desktop client with a private session from the repository root.

```sh
cargo build --locked
cargo build --locked --manifest-path desktop/Cargo.toml
lab=$(mktemp -d /tmp/rz.XXXXXX)
target/debug/rozi --runtime-dir "$lab" sessions new lab --detach --no-resurrect --cwd "$lab"
desktop/target/debug/rozi-desktop --runtime-dir "$lab" sessions attach lab
target/debug/rozi --runtime-dir "$lab" sessions kill lab
```

Desktop enables `native-pane` by default. To build without it, add `--no-default-features`
to the Desktop build. The CLI keeps its usual terminal renderer.

In a regular shell pane, launch a full-screen application built with tui-lipan's
`native-pane` feature. A compatible application can supply its desktop presentation,
including images and layers, inside that same pane. Open another split for a second
app. Each connection carries its own drawing operations and returns pointer, scroll
and input method events while the frame is visible. A bounded writer queue keeps
socket writes off the UI thread. Keyboard shortcuts, focus, paste, selection and
resize still use the terminal. Exit the application to return to the shell.

Use a fresh session server and PTY. On Unix the server names a private socket in
`TUI_LIPAN_PANE` for each ordinary PTY, even when a CLI started the session. The
[name](../src/platform/native_pane.rs) depends on the session instance, pane ID and
PTY generation. [Desktop](../src/ops/native_panes.rs) listens only for the local
controller's active workspace and accepts applications from the same user. The
application connects and learns the cell dimensions in device pixels. Desktop keeps
the latest complete frame per application. Workspace, attachment and cell metric
changes let the application reconnect.

Desktop also retires the connection when [native pane permissions](../docs/configuration.md#desktop)
change. The accessibility flag in the hello and the frame handle come from the same
permission. An app from before that flag closes the connection and retries, so Desktop offers
it the plain hello once. Positioned drops use the handle's separate opt-in and the existing host drop
registration. tui-lipan also checks that the presented frame advertises direct drops.
Without that flag, the event goes to rozi's usual terminal router.
A completed drop goes to the presenting connection even during synchronized
typing. The UI acknowledges it and focuses that pane only after the writer accepts it.

The PTY stays live throughout. Followers, remote connections, scratch and popups
use the terminal view. Copy mode, search and hints use the underlying terminal
grid. A missing or malformed stream, mismatched size or app exit returns the pane
to terminal rendering. The presentation stream stays out of session history and
the session wire protocol.
