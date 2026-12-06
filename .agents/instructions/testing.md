# Testing

Unit tests usually live beside Rust modules. Integration and smoke tests live under `tests/`.
Prefer a focused test while editing, then run the baseline checks from the root guide before handoff.

## Decide whether to add a test

Name the trigger and consequence of a realistic production defect we would fix promptly. Read the
production path and nearby tests to see whether an existing assertion would fail for that defect.
For example, a remote client could apply an update from before reconnecting and overwrite the
restored pane contents. If existing tests cover the risk, skip the new test. In the pull request's
Verification section, say what covers the change or why it needs no new test.

Skip compiler-enforced guarantees, trivial delegation, getters, and incidental defaults. Skip
cosmetic details and exact copy unless they carry a functional requirement. Skip inputs with no
credible production source, low-impact edge cases, and internals of nonessential development
tools. An uncommon input, platform, or event ordering can still cause a serious failure.

## Write the smallest test that catches the defect

1. Use the lowest layer that can observe the failure through production code. Use an integration
   test when the defect depends on a boundary such as input routing, a real PTY, a subprocess,
   or the session wire protocol.
2. Extend a relevant scenario with an assertion before adding a test function. For a new config
   key, use the existing parse test when it can exercise the contract. Add cases to a table only
   when each catches a distinct failure, such as an off-by-one limit or a transport-specific error.
3. Give the test a name that states the expected behavior and the condition that matters. Assert
   the observable result with an independently specified expectation. Use a literal, a protocol
   fixture, or an invariant that does not repeat the implementation. For a UI state conveyed by
   style, assert the cue the user relies on, such as focus or selection. Use captures for cosmetic
   review.
4. Control async ordering with events or synchronization. Use timeouts to bound waits and report
   what failed. For a bug fix with a new or strengthened test, run the focused test against the
   affected code without the fix when practical, then with the fix. Check that the first failure
   comes from the intended assertion.

## Preserve coverage when changing tests

Protect distinct contracts for PTY lifecycle, terminal protocol compliance, rendering correctness,
input routing, cross-platform behavior, session persistence and restoration, event ordering and
concurrency, and remote reconnect and synchronization. Preserve coverage for authentication,
permissions, secrets, filesystem and worktree safety, data integrity, supported compatibility
paths, and documented performance, resource, build, and architectural requirements.

Before removing or consolidating a test, identify its production contract and the surviving
assertion that covers it, or explain why the defect no longer warrants a guard. Check the original
bug or CI history when the purpose is unclear. Compare production paths before collapsing cases
that look alike, including separate composition, update, platform, and transport paths. Base
removal on the protection the test provides. Use runtime and flakiness to guide improvements to
tests that still protect important behavior.

## Coverage and test design

- UI composition tests render `AppRoot` and production views. Exercise the real layout and
  callbacks, then assert the result.
- Prefer real temporary files, typed channels, and isolated processes over mocks. Use a test double
  at an external boundary when the real dependency would make the test unreliable or impractical;
  do not mock the Rozi behavior being tested or mutate global process state to substitute for it.
- Framework widget and rendering algorithms belong in `tui-lipan` tests. Check coverage against the
  version pinned in `Cargo.lock` before adding or removing overlapping tests. Keep Rozi composition,
  configuration, routing, and lifecycle assertions even when the underlying widget is covered.
- Fixture checks use the actual benchmark or tool builders. Full `AppRoot` views use
  `rozi::test_support::on_large_stack`. Nested pane, border, or animation renders use
  `rozi::test_support::on_deeper_stack`.
- Include detailed frames in assertion failures or explicit diagnostics, rather than dumping them
  on every successful run.

## Isolation

Tests must not write to the developer's config, state, cache, or runtime directories. Rozi actions
can persist sidebar preferences, session autosaves, and shell integration, while a running client
live-reloads config. An unisolated test can alter the UI the developer is using.

When a test spawns a worker, call `isolate_user_dirs()` and acquire config and persisted-state locks
on that worker thread, not the caller. The scopes below apply on the thread that performs the work.

- Isolation covers reads as well as writes. The runtime directory is what session discovery
  enumerates, so an unisolated sweep lists the developer's live sessions and grows a row list a test
  has already measured. Endpoints go in a per-process directory inside the real `XDG_RUNTIME_DIR`
  rather than under the scratch root, because a socket path must stay under `SUN_LEN`.
- Unit tests get a per-process scratch root through `PlatformEnv::from_process` under `cfg(test)`.
- Tests that read or write `last-sessions.json`, `recent-remotes`, `saved-hosts`, `reconnect-hosts`, or
  `host-sessions.json` must hold `lock_persisted_state()` on the thread that performs the I/O for
  the whole read/write/assert sequence. Persist helpers take that lock themselves; nested calls on
  the same thread reuse it.
- An integration helper that builds `AppRoot` must call
  `rozi::test_support::isolate_user_dirs()` before constructing its `TestBackend`.
- Every test in one binary shares one scratch config file, and Settings actions save into it. A
  test that reads the saved config back, writes the file itself, or needs it in a known state holds
  `rozi::test_support::lock_config_file()` for the whole sequence, on the thread that dispatches.
  Saves made by that thread's own dispatches go through; other tests' saves wait.
- Never redirect an in-process test with `std::env::set_var` for `HOME`, `XDG_*`, `APPDATA`, or
  `ROZI_CONFIG`; parallel mutation is unsound.
- Passing environment variables to an isolated child process is a separate, safe mechanism.

## Protocol and fixtures

- Session integration tests use `tests/common` and the real typed protocol and platform IPC helpers.
  Do not reimplement framing or use raw Unix sockets.
- Agent detection rules require evidence from the real CLI in `tests/fixtures/agents/<id>.toml`.
  Load `.agents/skills/agent-screens/SKILL.md` for that workflow. Adding a built-in agent requires a
  screen fixture or an explicit corpus-gap admission.

## Benchmarks

Benchmarks are local performance evidence, not timing assertions. `cargo check --all-targets`
compiles them. Run `cargo bench` on a stable, idle machine. Keep benchmark corpora generated and
deterministic; do not add captured terminal output. See `dev/benchmarks.md`.

A render with nothing to assert - a colour or layout judgement made by looking - is a sketch, not a
test. Add it as a scenario in `tools/ui-sketches/main.rs` (`cargo run --features ui-snapshot
--example ui_sketches -- <scenario>`) instead of an assertion-free `#[test]`.

For headless component captures and snapshot debugging, load the `tui-lipan-visual` skill and read
its "Rozi capture specifics" section. For live pane/UI review and recordings through rozi, use
`.agents/skills/rozi-visual/SKILL.md`.
