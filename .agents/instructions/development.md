# Development

See [CONTRIBUTING.md](../../CONTRIBUTING.md) for toolchain setup, focused tests and branch policy.
For performance claims use [the benchmark recipes](../../dev/benchmarks.md) on an idle machine.
Keep watchers on a separate `CARGO_TARGET_DIR` so they cannot hold the main build lock.

## Isolated run

Run from the root after `cargo build`. In a terminal, detach with `Ctrl+B`, then `d`.

```sh
lab=$(mktemp -d /tmp/rz.XXXXXX)
./target/debug/rozi --runtime-dir "$lab" sessions new lab --detach --no-resurrect --cwd "$PWD"
./target/debug/rozi --runtime-dir "$lab" sessions attach lab
./target/debug/rozi --runtime-dir "$lab" sessions kill lab
```

The first argument selects a private root and clears inherited `ROZI_*` routing, including
`ROZI_SOCKET` and `ROZI_CONFIG`. Use `--config` after it for an explicit config. A detached
server can answer `--session lab` requests. Whole-UI inspection requires an attached client.
Keep the path short for Unix sockets. This isolates rozi's files only. Give programs running
inside panes a disposable home and working directory if they can change personal files.

## `lipan` commands

`lipan` is tui-lipan's CLI. Use the same revision as the framework. For a temporary
Git patch, run `cargo install --git https://github.com/tui-lipan/tui-lipan --rev REV lipan-cli`
with the revision in `Cargo.toml`. A release CLI can report the same version and lack newer flags.
For a registry dependency, use `cargo install lipan-cli --locked --version VERSION` with
the version from `Cargo.lock`. Look up a widget offline with
`lipan describe SearchPalette`, or find widgets by feature with `lipan widgets --feature terminal --json`.

Run every command that starts rozi through [the wrapper](../../tools/ui-scenarios/lipan). It
attaches the client to a private session and stops that session afterwards. Bare `lipan` would
leave a session server running. It builds in `target/lipan`, about a minute the first time.

| Goal | After `tools/ui-scenarios/lipan` |
| --- | --- |
| Rebuild and reload the client on save, beside a person | `dev` |
| Recheck scenarios on save without a terminal | `dev --verify tools/ui-scenarios --json` |
| One pass with an exit status | `verify --scenario FILE --accessibility --json` |
| Find the width where a screen breaks | `diagnose --sweep 40..120:10x24 --json` |
| Step through input and inspect controls | `debug --json`, one command per line on stdin |

- With `dev --json`, wait for `verify_finished` with `ok: true` on your latest edit. Ignore
  `verify_superseded` and read `build_failed.error`.
- A reload replaces the client only. Panes and their programs carry on, and so does the old
  session server. Restart the command after changing server or protocol code.
- [rozi-ui-snapshot](../skills/rozi-ui-snapshot/SKILL.md#check-a-flow) covers writing scenarios.

## CI-specific checks

Use [ci.yml](../../.github/workflows/ci.yml) for exact flags. CI resolves with `--locked`.

- CI also tests [binary history snapshots](../../dev/terminal-engines.md) with `--features native-engine`.
  On macOS, [the test runner](../../tools/test) serializes tests to avoid PTY exhaustion except
  for Git unit tests and selected headless UI suites. Keep those suites PTY-free. A cross-compile
  cannot verify PTY or IPC behavior.
- Pull requests skip macOS for [version-only releases](../../tools/ci/release_scope.py) or when
  [the scope rule](../../tools/ci/macos_scope.py) finds no platform-relevant change. Keep its
  neutral areas free of platform code. Start CI by hand on the branch to force macOS.
  The required check is `test results`, not a per-platform job.
  [A retry workflow](../../.github/workflows/retry-runner-shortage.yml) reruns jobs that GitHub
  cancelled for lack of a runner.
- The required `windows installer` check tests the MSI with stand-in programs. The release workflow
  repeats it with the real ones.
- For release-only code use `cargo check --locked --release`. Build the gated launcher with
  `cargo build --locked --release --features windows-launcher --bin rozi-launcher`.
- Regenerate control and session schemas with
  `cargo run --locked --features schema-gen --bin rozi-api-schema`. Review the generated diff
  in `docs/schema/` and `schemas/session-wire.schema.json` with the type change.
- Exercise tag-only release steps on packaging pull requests in [release.yml](../../.github/workflows/release.yml)
  using fixtures such as `tests/fixtures/release-notes.md`. Version-only PRs skip preview packaging.
  Run the notes check on the merged commit before tagging. Keep nightly targets and ABI floors in
  sync. Preserve the `key=value` version output consumed by packaging. Treat release-health failures
  as signing or distribution issues. Follow [the release process](../../dev/release-process.md).
