# Actions, configuration and external contracts

## Bindings and settings

- Define `Action`, `Action::id()` and `BINDABLE_ACTIONS` in [input/mod.rs](../../src/input/mod.rs).
  Add labels, groups and defaults to [BUILTIN_COMMANDS](../../src/commands/catalog.rs).
  `cargo test --lib every_bindable_action_has_exactly_one_builtin_command` checks parity.
  Keep binding resolution and availability in [the registry](../../src/commands/registry.rs)
  for Help and palettes. Parse `[keys]` run/send commands in [config/input.rs](../../src/config/input.rs).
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
- Preserve the [pane environment](../../docs/scripting.md). Suppress the local `ROZI_SOCKET` on
  remote, headless and resurrected panes. Supply the server executable when `ROZI_BIN` is missing.
  Use the server version for terminal identity at spawn, respecting pane overrides.
- Never persist `PaneIdentity::env`. Pass selected paths through `ROZI_FILE`, never interpolate
  filenames into commands. Use `events::EventKind::ALL` and [the hook contract](../../docs/hooks.md)
  for event fields and remote context.
