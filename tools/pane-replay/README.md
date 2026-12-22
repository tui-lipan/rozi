# Pane replay

`pane_replay.py` replays one synthetic workload in private rozi sessions and checks that every run
ends with the same text, cursor and scrollback. Use it when a renderer or terminal engine draws
something wrong and you need the same pane state again, in a terminal or in the desktop window.

```bash
cargo build
python3 tools/pane-replay/pane_replay.py target/debug/rozi
```

It runs the workload twice, takes a few seconds, and prints one JSON line per run with a SHA-256 of
the final state. It ends with `SAME`, or prints a diff and exits `1`. It needs Python 3.11 or newer
on a Unix host.

## The workload

| Pane | What it does |
| --- | --- |
| Busy | At 72×24, writes 120 numbered rows and repaints its bottom row 60 times. It is then resized to 45×18 and does both again. It ends with an underline cursor in the middle of a row of wide characters. |
| Idle | At 36×12, prints three short rows, then writes nothing. |

The numbered rows mix ASCII, 16-color, indexed and RGB styles, CJK, emoji sequences, combining
marks, tabs, blank rows, and rows that wrap at both widths. No row holds a time, path, user name or
random value. Both panes float at fixed sizes when the client has enough room.

The busy pane waits for its new size, and the resize waits for the first half to arrive on both
the server and the client. Output therefore never races the resize. The number of frames the client
draws in between still varies: the tool compares the final state, not timing.

## What is compared

Each run captures both panes from the session server and from the attached client, which keeps its
own copy of every terminal. A run fails if:

- a numbered row is missing, repeated or out of order, or the cursor is not where the workload
  left it;
- the client's copy differs from the server's;
- the pane size, cursor, styled screen or scrollback text differs from the first run.

Scrollback is compared as text, so a color that is wrong only in history is not caught. The
client's theme palette and the pixels are not compared. For those, use the checks below.

## Check a terminal

```bash
python3 tools/pane-replay/pane_replay.py target/debug/rozi --clients pty,manual --hold
```

The first run is the reference, with a client on a pseudo-terminal the tool owns. For the second,
the tool prints an attach command. Run it in the terminal under test. Use a window of at least
120×36 cells. A smaller window can shrink the panes and cause a timeout. Compare what you see with
the [expected screen](#expected-screen), then press Enter in the first terminal to finish.

## Check the desktop client

```bash
cargo build --bin rozi
cargo build --manifest-path desktop/Cargo.toml --target-dir target
python3 tools/pane-replay/pane_replay.py target/debug/rozi --clients pty,desktop \
  --desktop target/debug/rozi-desktop --hold
```

The tool requests a 120×36 window. If the window manager tiles it smaller, enlarge it so both
panes fit. The desktop and command-line builds must both include the requested engine.

## Expected screen

- Idle pane: `READY IDLE` on its third row. It is not focused, so it shows no cursor.
- Busy pane: starts at row `0230` and ends with `\ frame 059 進捗` and a solid bar.
- `READY PHASE 1` follows three `界` in the wrapped part of row `0231`, with a steady underline
  cursor after it. The row below is all `界`.
- Row `0235` is bold green, orange, then text on a blue-gray background.
- Scrolling the busy pane back shows every number down to `0000`, with rows rewrapped to 45 columns.

## Options

| Option | Effect |
| --- | --- |
| `--clients LIST` | One client per run: `pty`, `manual` or `desktop`. Default `pty,pty`. |
| `--engine NAME` | `native` (default), `alacritty` or `ghostty`, for the server and the client. The binary must [include it](../../dev/terminal-engines.md#building). |
| `--output DIR` | Saves each run's `state.json`, `scrollback.txt` and `ui.png`. To compare two engines or builds, diff their `state.json`. |
| `--hold` | Keeps a manual or desktop client open until you press Enter. |

Every run has its own `HOME`, config, state and runtime directory under `/tmp/rzr.*`. No shell
starts in either pane, so no shell history or startup file is read. The tool stops the session and
removes the directory when it ends. If it cannot stop the session, it keeps the directory and
prints the command that failed.

Run the tool's own tests with `python3 -m unittest discover -s tools/pane-replay`.
