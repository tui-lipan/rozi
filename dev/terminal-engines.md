# Terminal engines

Rozi uses tui-lipan's `TerminalScreen`. Native is the default in source, desktop, release
and nightly builds. The default `alacritty-engine` feature includes Alacritty.
The `ghostty-engine` feature also enables Alacritty because tui-lipan bundles them.
Release and nightly builds include all three engines.

## Building

The `ghostty-engine` feature builds libghostty-vt from the vendored `tui-lipan-ghostty-vt-src` crate with **Zig
0.17.x**, on `PATH` or named by `ZIG`. The first build takes about 1.5 minutes on Linux and is
cached in `target/ghostty-vt/`. tui-lipan's `docs/widgets/terminal.md` lists the build variables.

```bash
cargo build --no-default-features  # Native only
cargo build                       # Native and Alacritty
cargo build --features ghostty-engine  # All three
```

The desktop manifest accepts the same flags. The separate `native-engine` feature
enables native history snapshots. It does not select the emulator. Set
[`terminal_engine`](../docs/configuration.md#session) under `[session]` and start a fresh
session and client for the change to take effect.

Release and nightly builds set `GHOSTTY_VT_GLIBC=2.28` inside the manylinux containers and
`MACOSX_DEPLOYMENT_TARGET=13.0` on macOS, and check both floors on the result. The Linux containers
install Zig through `tools/release/install-zig.sh`, which pins its checksum.

## How the engine is chosen

`src/pane/engine.rs` owns the choice. The session server and each UI client read the key once at
startup and keep that engine for the life of the process. They need not agree: output, attach
replays, resurrection seeds and upgrade handoffs cross between processes as VT bytes. When both
the server and an attaching client run on `native` and negotiate `native-pane-snapshot-1`, attach
seeding sends a viewport-only VT replay first followed by chunked binary scrollback history
(`TLNH` v1) decoded off the UI thread, falling back per pane to full VT replay on any error,
image, or width mismatch. `rozi doctor` prints the engine the config selects, and `rozi --version`
lists the engines a build contains.

On the Ghostty engine, a pane whose output has been quiet for two seconds has its history
compressed in small steps, in the server and in each client (`src/pane/idle_compression.rs`).

## Tests

CI tests the default with and without Ghostty compiled in. Use
`ROZI_TEST_TERMINAL_ENGINE` to exercise another compiled engine in unit tests and session
fixtures. The fixtures write the choice to the scratch config for subprocesses. Production
processes ignore the environment variable.

```bash
ROZI_TEST_TERMINAL_ENGINE=alacritty cargo test --lib
ROZI_TEST_TERMINAL_ENGINE=ghostty cargo test --features ghostty-engine --lib
```

To compare engines on one repeatable pane state, or to reproduce a drawing problem in a terminal and
the desktop client, use [the pane replay](../tools/pane-replay/README.md).

## Third-party notices

Builds with `ghostty-engine` link libghostty-vt and its bundled dependencies. `THIRD_PARTY_NOTICES.md`,
shipped in every release archive, is generated from the locked `-src` crate:

```bash
python3 tools/release/third_party_notices.py
```

CI fails when it is out of date, so rerun it after updating tui-lipan.
