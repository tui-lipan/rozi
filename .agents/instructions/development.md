# Development

See [CONTRIBUTING.md](../../CONTRIBUTING.md) for toolchain setup, focused tests and branch policy.
For performance claims use [the benchmark recipes](../../dev/benchmarks.md) on an idle machine.
Keep watchers on a separate `CARGO_TARGET_DIR` so they cannot hold the main build lock.

## Isolated run

Run from the root after `cargo build`. In a terminal, detach with `Ctrl+A`, then `d`.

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

## CI-specific checks

Use [ci.yml](../../.github/workflows/ci.yml) for exact flags. CI resolves with `--locked`.

- CI also tests [binary history snapshots](../../dev/terminal-engines.md) with `--features native-engine`.
  CI serializes macOS tests with `RUST_TEST_THREADS=1` to avoid PTY exhaustion. A cross-compile
  cannot verify PTY or IPC behavior.
- Pull requests run macOS only when [the scope rule](../../tools/ci/macos_scope.py) finds a
  platform-relevant change. Keep its neutral areas free of platform code, and start CI by hand
  on the branch to force macOS. The required check is `test results`, not a per-platform job.
  [A retry workflow](../../.github/workflows/retry-runner-shortage.yml) reruns jobs that GitHub
  cancelled for lack of a runner.
- The required `windows installer` check tests the MSI with stand-in programs. The release workflow
  repeats it with the real ones.
- For release-only code use `cargo check --locked --release`. Build the gated launcher with
  `cargo build --locked --release --features windows-launcher --bin rozi-launcher`.
- Regenerate control and session schemas with
  `cargo run --locked --features schema-gen --bin rozi-api-schema`. Review the generated diff
  in `docs/schema/` and `schemas/session-wire.schema.json` with the type change.
- Exercise tag-only release steps on pull requests in [release.yml](../../.github/workflows/release.yml)
  using fixtures such as `tests/fixtures/release-notes.md`. Keep nightly targets and ABI floors in
  sync. Preserve the `key=value` version output consumed by packaging. Treat release-health failures
  as signing or distribution issues. Follow [the release process](../../dev/release-process.md).
