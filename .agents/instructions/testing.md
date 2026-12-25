# Testing

## Decide what needs coverage

Before adding a test, name a realistic production trigger and consequence worth fixing promptly.
Read the production path and nearby assertions. If an existing test would catch the defect, cite
it in Verification and skip the new test. Skip trivial delegation, compiler guarantees, cosmetic
copy and inputs with no credible source. Rare orderings can still lose data or break a session.

- Extend the closest scenario first. Use the lowest layer that observes the failure through
  production code. Cross real boundaries for routing, PTYs, processes and protocol behavior.
  Use temporary files and typed channels. Substitute only an impractical external dependency.
- Assert an independently specified result. Never recreate the implementation in a test.
  Synchronize on events, bound waits, and print frames on failure only. For a regression,
  confirm the intended assertion fails before the fix and passes after it when practical.
- Before deleting or merging cases, name the surviving assertion or explain why the risk is gone.
  Check history if unclear. Compare paths including update versus composition, platforms,
  transports, reconnect, restore, permissions, concurrency and resource limits. Fix flaky tests
  that still guard distinct contracts.
- Use [`lipan` scenarios](../skills/rozi-ui-snapshot/SKILL.md#check-a-flow) while you work. CI does
  not run them and they need Unix, so guard a regression with a `TestBackend` test.
- Test widget algorithms in tui-lipan. Check the pinned version's coverage before removing
  overlap. Preserve rozi routing, composition, lifecycle and configuration assertions.

## Shared files and threads

Use [test_support](../../src/test_support.rs) on the thread doing the work, including inside
stack helpers. Unit tests get a scratch `PlatformEnv` under `cfg(test)`. Integration tests link
the production library and need the root guide's isolation call before creating `TestBackend`.
Discovery reads need isolation too. Let the helper choose a short private endpoint directory.

- Never mutate the process environment to redirect `HOME`, `XDG_*`, `APPDATA` or `ROZI_CONFIG`
  across parallel tests. Pass overrides to a child process.
- Tests in a binary share one config. Hold `lock_config_file()` across setup, dispatch and
  assertions when writing directly, reading back or relying on a known config.
- In unit tests hold `lock_persisted_state()` for the whole read/write/assert sequence on
  shared state files, including sidebar docks and session or host history. See
  `preserve_persisted_state()` for restoring the files under that guard.
- Render production views and dispatch real callbacks. Use `on_large_stack` for full `AppRoot`
  views and `on_deeper_stack` for nested panes, borders or animation. Assert functional cues
  such as focus. Use `rozi-ui-snapshot` for visual judgments without an assertion.

## Fixtures and performance

- Use [tests/common](../../tests/common/) and typed platform IPC for sessions. Never duplicate
  framing or substitute Unix sockets. Follow the [wire checklist](../../dev/wire-compatibility.md)
  for protocol and resurrection fixtures.
- Use `agent-screens` for evidence from real CLIs. Keep benchmark corpora deterministic and
  generated. Exercise actual tool or benchmark builders. Compile with `cargo check --all-targets`
  and measure on an idle machine per [the benchmark guide](../../dev/benchmarks.md).
  Keep timings out of test assertions.
