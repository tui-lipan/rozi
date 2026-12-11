---
name: rozi-extension
description: >-
  Build, test and document out-of-process rozi extensions. Use when editing extension.toml,
  implementing commands, pickers, publishers or supervised services, debugging placement and
  reload, or producing a Discover screenshot.
---

# Author a rozi extension

Target the public manifest, environment and CLI. Never import rozi internals or read private
state files. An installed extension runs with the user's permissions. Review code before launch.

## Start in isolation

From the repository root, use a built executable. For an existing extension, use its directory
and skip `new`. Link only into the lab. For processes that can change personal files, isolate
their home too, following [extension testing](../../../docs/extension-testing.md#set-up-an-isolated-lab).

```sh
lab=$(mktemp -d /tmp/rz.XXXXXX)
bin="$PWD/target/debug/rozi"
ext="$lab/my-extension"
(cd "$lab" && "$bin" --runtime-dir "$lab" extensions new my-extension)
"$bin" --runtime-dir "$lab" extensions check "$ext"
"$bin" --runtime-dir "$lab" extensions install --link "$ext"
"$bin" --runtime-dir "$lab" extensions list --verbose
```

Resolve every Hint even when the status is `loaded`. Verify public IDs, argv, cwd and injected
environment. Open a UI in the same [isolated root](../../instructions/development.md#isolated-run).
From a pane in that UI run `"$ROZI_BIN" run-action reload-extensions`, then
`"$ROZI_BIN" run-action my-extension.hello` for the scaffold. Inside a pane use its inherited
routing. Passing `--runtime-dir` again clears that context.

## Choose a production example

| Need | Start here |
| --- | --- |
| Command and picker | [hello](../../../examples/extensions/hello/) and [picker streams](../../../docs/control.md#pickers) |
| Supervision, events, publishing and host state | [project-status](../../../examples/extensions/project-status/) and [services](../../../docs/writing-extensions.md#services) |
| Agent definitions and streaming sidebar rows | [agent-board](../../../examples/extensions/agent-board/) and [stream tabs](../../../docs/writing-extensions.md#stream-tabs) |
| Validated request and result in a deployed session | [Actions](../../../docs/writing-extensions.md#actions) |
| Settings, keys, menus, links and navigation | [Manifest guide](../../../docs/writing-extensions.md) |
| Gallery image | [Screenshot recipe](references/screenshots.md) and [capture script](scripts/screenshot.sh) |

Use `rozi api describe` on the target binary to confirm capabilities. Keep stable namespaced
IDs and the scaffold's API generation. Check [stability](../../../docs/writing-extensions.md#stability)
before changing the interface. An invalid contribution can retire the entire generation.

## Launch and placement

- Use `exec` with separate arguments. Reserve `shell` for intentional shell syntax. Use
  `{extension_dir}` for bundled files. Treat paths, links, selections and rows as data.
  Pass a clicked row through `ROZI_ROW`. Look up `ROZI_MENU_ENTRY` by ID. Never execute it.
- Read merged settings from `ROZI_EXTENSION_CONFIG`. Write only to private
  `ROZI_EXTENSION_STATE_DIR` for persistent state. Instances on a machine share it, so lock
  or replace atomically and namespace session-specific files. Use a temporary directory in tests.
- Invoke `ROZI_BIN` through a process API. Let the CLI handle sockets and generation fencing.
  Never log or forward credentials. Stop on retirement or stale generation. Let rozi supervise
  services, including restarts.
- Read [host placement](../../../docs/writing-extensions.md#run-on-the-session-host) before
  choosing scope. Check optional programs on the execution host. Placed workers cannot fall
  back to client execution. Expect `out-of-scope` when switching hosts. Key attached rows by
  session instance and pane ID. Never type or capture off screen.
- Start diagnosis with `rozi extensions status`, `rozi extensions list --verbose` and
  `rozi extensions logs <ID>` on the execution host. For a restart loop, reproduce the
  resolved argv and cwd with lab settings. Use `restart = "never"` during diagnosis if needed.

## Exercise the interaction

- For `pick --json`, read cancellation and action replies. Replace rows after mutations,
  keep tab identity and echo `query_seq` for asynchronous filters. Use `ctrl-k` with
  `"confirm":true` for destructive actions.
- For [publish](../../../docs/control.md#published-activity), set the intended pane, use stable
  row IDs and name additional publishers. Use `--kind agent` only for agent runs. Read
  [subscription](../../../docs/control.md#subscriptions) fields under `data`.
- Test spaces and Unicode in paths, missing tools and losing a suggested keybinding. Avoid
  duplicate failure toasts when explicitly notifying the user.
- Check disable/re-enable, invalid manifests, stream cleanup and service reload. Runtime
  changes retire old streams. Metadata-only reloads preserve healthy services.
- Document dependencies, installation, invocation and verification. For Discover, capture
  a staged 160×50 scene and inspect the WebP for identifying details before publishing.
