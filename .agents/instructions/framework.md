# tui-lipan and dependency sources

Rozi normally uses the released `tui-lipan` crate. `Cargo.lock` must record the registry source and
checksum expected by the manifest.

`desktop/` is a separate crate with its own `desktop/Cargo.lock`, and it depends on Rozi by path.
Any change to Rozi's dependencies, a `tui-lipan` bump included, must update both lockfiles, or
the `desktop` CI jobs fail with `cannot update the lock file ... because --locked was passed`.
After updating the root lockfile, run the same `cargo update -p <crate> --precise <version>` in
`desktop/`, and check with `cargo check --locked` there.

Use the sibling `../tui-lipan` repository when a missing capability is reusable framework behavior,
not Rozi policy. Inspect its status separately and preserve work in both repositories.

## Unreleased framework work

A committed git dependency must point to a pushed revision. A commit that exists only in the sibling
working tree is unreachable to CI. Prefer a revision on the framework's default branch, and let a
dependency-resolving Cargo command update the lockfile. Never leave the manifest revision and lock
source disagreeing.

For local iteration only, `.cargo/config.toml` may contain the ignored override:

```toml
[patch.crates-io]
tui-lipan = { path = "../tui-lipan" }
```

The override rewrites the tui-lipan lock entries into source-less path form. Do not stage those
changes. If `Cargo.lock` was clean before your work and only the override changed it, restore your
own lockfile change before handoff. Never discard pre-existing lockfile changes.

At framework release time, publish the framework, update Rozi's version requirement, remove any
committed git patch, and confirm the lockfile again has registry sources and checksums.

The manifest currently carries no `[patch.crates-io]`, and `deny.toml` allows no git source. A
patch is a last resort for an upstream bug with no released fix: cargo strips `[patch]` when
publishing, so a patched crates.io release silently loses the fix. Whenever one is added, document
why in the manifest, add its host to `deny.toml`'s `allow-git`, and drop both as soon as a release
carries the fix.

## Cross-repository checks

For framework terminal changes, run in `../tui-lipan`:

```bash
cargo check --features terminal
cargo clippy --features terminal
```

Then rerun the relevant Rozi tests and lints. CI checks out only Rozi, so no pushed change may depend
on an uncommitted sibling checkout.

After a `tui-lipan` version bump, and before a Rozi release, run the browser case of the owned
Ghostty graphics benchmark in [dev/benchmarks.md](../../dev/benchmarks.md) on Linux. Compare its
`graphics_direct` and `frames_composed` counters with the previous release. Nearly every frame should
be direct; a run where most frames are composed is a regression, even when every test passes.
