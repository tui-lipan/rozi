# Actions, configuration and external contracts

## Bindings and settings

- Define `Action`, `Action::id()` and `BINDABLE_ACTIONS` in [input/mod.rs](../../src/input/mod.rs).
  Add labels, groups and defaults to [BUILTIN_COMMANDS](../../src/commands/catalog.rs).
  Entries sit in `CommandGroup` order, which Commands and Keybindings display. The which-key strip
  truncates, so it ranks groups separately in `section_priority`.
  `cargo test --lib every_bindable_action_has_exactly_one_builtin_command` checks parity.
  Keep binding resolution and availability in [the registry](../../src/commands/registry.rs)
  for Help and palettes. Parse `[keys]` run/send commands in [config/input.rs](../../src/config/input.rs).
- A catalog entry's `default_keys` are command keys: each works after the prefix and with the held
  modifier. A key that needs no prefix, such as `Shift+PageUp`, is a literal chord from
  `binding_exprs` (see `scroll_binding` and `zoom_bindings`). Adding a bound action changes the
  row count `help_filter_uses_picker_style_body_chrome` expects.
- Every bindable action appears in the Keybindings dialog (`Ctrl+A ?`). Its Global, Modes, Unbound
  and All tabs show and change every key and write `[keys]`. A command with no default key is
  found and bound there, so it needs no palette row to be discoverable.
- A catalog entry's `PaletteListing` says where the palette offers it. `Listed` is a row while
  browsing. `SearchOnly` is a row only once the user types, for a family too large to browse such as
  the four swaps. `Hidden` is never a row. `palette_listing` covers the generated `workspace.*` ids,
  which `Action::from_id` cannot resolve. Preferences stay behind **Settings…**, whose aliases in `command_palette_aliases` answer their names, and
  `preferences_are_grouped_behind_settings` enforces it. When the palette shows a row, use the
  narrowest of the registry's three rules:
  - `command_available` disables the action itself. Its key no longer matches and falls through
    to the terminal, and the palette drops the row.
  - `palette_visible` hides a row that does nothing in the current state while its key still runs
    and explains why.
  - `action_disabled_reason` greys a row with its reason, for a missing role or a server
    capability the user should know about.
  Extension commands use the manifest's `hidden` and the runtime `command-visibility` in
  [command_visibility.rs](../../src/ops/command_visibility.rs) instead.
- For a new or renamed key, update the serde model in [config/file.rs](../../src/config/file.rs)
  or its sibling, [the reference](../../docs/configuration.md) and [the example](../../examples/config.toml).
  Use `#key = value` for inert defaults and `# prose` for comments. `cargo test --lib reference_example`
  checks the fully commented file and loads it with settings activated.
- Honor `ROZI_CONFIG` and `--config` at every entry point. Server settings generally persist from
  startup. In [connection.rs](../../src/session/server/connection.rs), a writable controller can
  reload agents, sleep policy and spawn policy. Headless creation rereads spawn policy for the
  next pane and recording start rereads recording defaults. Keep polling commands free of config I/O.

## Control commands

1. Decide whether each `ControlCommand` works without a UI in
   [server/headless.rs](../../src/session/server/headless.rs). Require explicit pane targets
   there. A caller's `ROZI_PANE` has no authority in another session's namespace.
2. Check [extension_workers.rs](../../src/ops/extension_workers.rs) and the
   [runtime boundary](../../src/extension_runtime/AGENTS.md). Deny placed workers client process
   launch and whole-client reads, including indirect requests through actions.
3. Check [the public API](../../docs/control.md), regenerate affected [schemas](development.md#ci-specific-checks)
   and apply [wire compatibility](../../dev/wire-compatibility.md) when a session peer sees the change.

## Spawn and caller identity

- Only `ROZI_TERMINAL` proves a process runs inside a pane. Strip inherited values before starting
  servers, hooks, services, extensions or other non-pane commands. Reject it in extension manifests.
  Client commands may also receive `ROZI=1` and the focused pane ID.
- The server stamps `ROZI_SESSION_INSTANCE` for shared panes and blanks it for local ones. Keep
  `source_session` with pane-originated recordings and agent reports/releases, even for background
  attachments. Refuse ambiguous recordings and mismatched instances. Without explicit routing,
  agent reports/releases can find the caller's server by matching `SessionInfo.instance`.
- A transferred PTY keeps its original environment. Resolve `ROZI_PANE_UUID` to the current
  pane before routing an implicit caller or `--target self`. An explicit numeric target belongs
  to its named endpoint. Strip the launch ID alongside `ROZI_TERMINAL` outside panes.
- Preserve the [pane environment](../../docs/scripting.md). Suppress the local `ROZI_SOCKET` on
  remote, headless and resurrected panes. Supply the server executable when `ROZI_BIN` is missing.
  Use the server version for terminal identity at spawn, respecting pane overrides. Only the server
  stamps `TUI_LIPAN_PANE` for [local presentation](../../dev/architecture.md#native-applications-in-shell-panes).
  Strip it from hooks, services and other processes outside panes alongside `ROZI_TERMINAL`.
- Never persist `PaneIdentity::env`. Pass selected paths through `ROZI_FILE`, never interpolate
  filenames into commands. Use `events::EventKind::ALL` and [the hook contract](../../docs/hooks.md)
  for event fields and remote context.
