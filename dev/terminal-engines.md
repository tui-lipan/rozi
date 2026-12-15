# Terminal engines

rozi runs panes on tui-lipan's `TerminalScreen`. Plain source builds default to Alacritty.
The `ghostty-engine` feature makes Ghostty the default in release and nightly builds.
The optional `native-engine` feature adds tui-lipan's experimental Rust engine without
changing either default.

## Building

The `ghostty-engine` feature builds libghostty-vt from the vendored `tui-lipan-ghostty-vt-src` crate with **Zig
0.17.x**, on `PATH` or named by `ZIG`. The first build takes about 1.5 minutes on Linux and is
cached in `target/ghostty-vt/`. tui-lipan's `docs/widgets/terminal.md` lists the build variables.

```bash
cargo build --features ghostty-engine
cargo build --features native-engine
cargo build --features ghostty-engine,native-engine
```

The desktop manifest forwards both features. To try the Rust engine, select
[`[session] terminal_engine = "native"`](../docs/configuration.md#session) in each
process's config before launch. To switch back, remove the setting and start a fresh
session and client. Existing session servers keep their original engine.

Release and nightly builds set `GHOSTTY_VT_GLIBC=2.28` inside the manylinux containers and
`MACOSX_DEPLOYMENT_TARGET=13.0` on macOS, and check both floors on the result. The Linux containers
install Zig through `tools/release/install-zig.sh`, which pins its checksum.

## How the engine is chosen

`src/pane/engine.rs` owns the choice. The session server and each UI client read the key once at
startup and keep that engine for the life of the process. They need not agree: output, attach
replays, resurrection seeds and upgrade handoffs cross between processes as VT bytes. `rozi doctor`
prints the engine the config selects, and `rozi --version` lists the engines a build contains.

On the Ghostty engine, a pane whose output has been quiet for two seconds has its history
compressed in small steps, in the server and in each client (`src/pane/idle_compression.rs`).

## Tests

Tests run on the build's default engine: Ghostty with `--features ghostty-engine`, Alacritty
without. CI's OS matrix runs the whole suite with the feature. Its `alacritty engine` job runs the
whole suite without it on Linux, as a plain source build. Use `ROZI_TEST_TERMINAL_ENGINE`
to run the unit tests on any engine compiled into the binary.

```bash
ROZI_TEST_TERMINAL_ENGINE=alacritty cargo test --features ghostty-engine --lib
ROZI_TEST_TERMINAL_ENGINE=native cargo test --features native-engine --lib
```

Integration tests under `tests/` start real processes, which read the scratch config and so run on
the build's default engine.

## Third-party notices

Builds with `ghostty-engine` link libghostty-vt and its bundled dependencies. `THIRD_PARTY_NOTICES.md`,
shipped in every release archive, is generated from the locked `-src` crate:

```bash
python3 tools/release/third_party_notices.py
```

CI fails when it is out of date, so rerun it after updating tui-lipan.
