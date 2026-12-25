# Framework and dependency changes

Use released crates in rozi. Work on reusable framework behavior and defects in the sibling
`../tui-lipan` checkout. Inspect its worktree separately and preserve both repositories' edits.
Avoid app-local workarounds.

## Local iteration

Use the ignored `.cargo/config.toml` for an override, preserving any existing settings.

```toml
[patch.crates-io]
tui-lipan = { path = "../tui-lipan" }
```

For terminal changes run `cargo check --features terminal` and `cargo clippy --features terminal`
in the framework, then the affected rozi checks. The patch can remove registry sources and
checksums from the locks. Remove your override and regenerate your lock changes with Cargo
before handoff. [The pre-commit hook](../../.githooks/pre-commit) checks the root lock only.

A committed git patch is a last resort for an unreleased upstream fix. Pin a pushed revision,
explain the exception in the manifest and allow its source in `deny.toml`. Cargo strips patches
on publication. Replace the patch with a released dependency and remove the exception before
publishing rozi. See [blocked PRs](git-contributions.md#pull-requests).

## Dependency checklist

- For tui-lipan, `desktop/` also needs a `tui-lipan-desktop` release on the same 0.x version, since
  the two share types. Until it is out, the desktop build fails and the bump is a
  [blocked PR](git-contributions.md#pull-requests).
- Update both `Cargo.lock` and `desktop/Cargo.lock`. The desktop crate depends on rozi by path.
  For a version pin, run `cargo update -p <crate> --precise <version>` in both directories.
  Run `cargo check --locked` in `desktop/` and verify the intended sources in both locks.
- Run the [dependency checks](../../CONTRIBUTING.md#dependency-changes) for licenses, sources,
  advisories and bans.
- After a tui-lipan bump, install the matching [`lipan`](development.md#lipan-commands), run its
  scenarios and read the release notes for new agent tools worth adding to these guides.
- After a tui-lipan bump and before a rozi release, run the browser case of the
  [owned Ghostty graphics benchmark](../../dev/benchmarks.md) on Linux. Compare `graphics_direct`
  and `frames_composed` to the previous release. Most frames switching to composition is a regression.
