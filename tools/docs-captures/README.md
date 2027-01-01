# Documentation screenshots

`capture.sh` regenerates the screenshots and clips in `docs/assets/captures/`. Each scene launches
the real rozi binary headlessly, runs a short key script against it, and saves one frame as WebP.
Each clip runs rozi in a real terminal, records the whole UI with `rozi record start ui` while a
script types into it, and encodes the recording as MP4 with a WebP poster.

The scenes the landing page shows also get a twin named `desktop-NAME`: the same config, profile, and
steps in a real `rozi-desktop` window on a private, headless sway. `desktop_twins` in `scenes.sh`
lists them.

```bash
tools/docs-captures/capture.sh                  # every scene
tools/docs-captures/capture.sh keys-record      # one or more scenes by name
tools/docs-captures/capture.sh desktop-hero     # one desktop twin, without its terminal scene
SKIP_BUILD=1 tools/docs-captures/capture.sh     # reuse the last ui-snapshot build
```

A full run takes over ten minutes. To split it, run scenes side by side with a `SANDBOX` each, such as
`SANDBOX=/tmp/rzc2`. Keep that path short: sockets live under it. Full-size PNGs of the same frames, and a copy of each clip,
go to `/tmp/rzc-preview` for review; only the WebP and MP4 files belong in the repository.

## Requirements

- Linux or macOS with `bash`, `git`, and ImageMagick 7 (`magick`)
- `python3` and `ffmpeg` with libx264, for clips
- For the desktop twins, on Linux: `sway`, `swaymsg`, `grim`, `wtype`, and `wf-recorder`. Without
  them the script says so and makes the terminal captures only
- `nvim`, `lazygit`, `btop`, `yazi`, `eza`, and `bat`, which fill the panes

The script builds a release rozi with `--features ui-snapshot`: clips need release speed to play
smoothly. A later plain `cargo build --release` replaces that binary with one that cannot write
PNGs, so drop `SKIP_BUILD` after one. It builds `rozi-desktop` beside it for the twins.

The `image-effects` and `graphics` clips also need `terminal-browser` on `PATH` and a network
connection: they show the live rozi.tui-lipan.dev in a pane.

The `agents` clip films the real Claude Code and opencode with your logins, so it uses a little of
your usage and runs only when named: `capture.sh agents desktop-agents`. Read both clips before
publishing: the agents answer differently every time, and may print a notice about your plan.

## Isolation

Scenes run under `env -i` with `HOME` and every XDG directory inside `/tmp/rzc`, which is deleted
after the run. The panes show a shallow clone of this repository in `/tmp/rzc-base`, with a fixed
author and one uncommitted edit so lazygit has a diff to show. Your config, sessions, history, and
checkout are never read or written. The `agents` clip is the exception: its agents run with your own
home, so each take leaves a conversation in their history.

## Files

| Path | Purpose |
| --- | --- |
| `scenes.sh` | The scene and clip list: name, viewport, settle time, script, and extra config |
| `clip.py` | Plays a clip's script in real time against rozi running in a pane of a private, detached rozi session |
| `desk.py` | Films or photographs `rozi-desktop` on its own headless sway, playing a clip's steps with a virtual keyboard and pointer. Never touches your desktop |
| `duo.py` | `clip.py` for two windows: two rozi clients side by side, each recorded as its pane draws it |
| `duo-frame.sh` | Draws a `duo` clip as two titled windows wired to one pill naming their session |
| `frame.sh` | Encodes a clip as a terminal window: an MP4 with a title bar, or a GIF that adds a shadow and glow |
| `sandbox/profiles/` | Workspaces the scenes launch: `solo` (the README and landing page demo, a lone shell), `live` (the Remote clip), `dev` (the workspace shot), `agents` (coding agents), `api` (overlays), `web` (layouts), `workspaces` (workspace switching), `media` (images) |
| `sandbox/nvim`, `btop`, `lazygit` | Program configs that use ANSI colors, so each rozi theme recolors them |
| `sandbox/home/.bashrc` | A short prompt and no history file |
| `sandbox/bin/icat` | Shows a PNG in a pane with the Kitty graphics protocol: `icat FILE [COLS ROWS]` |
| `sandbox/bin/real-agent`, `stage` | For the `agents` clip: starts an installed agent with your own home for its login, and gives the steps their cues |
| `pace.py` | Fits a clip whose programs take their own time to a fixed timeline (`PACE`) |
| `sandbox/bin/ssh` | Stands in for `ssh` in the `sessions` clip: every host is this machine under the sandbox's `remote/` home |
| `sandbox/bin/devserver`, `testwatch` | Stand-ins that print a server's request log and a test watcher's results |
| `sandbox/demo-change.sh` | The uncommitted edit applied to the demo checkout |

## Add a scene

Call `scene NAME VIEWPORT SETTLE_MS SCRIPT [EXTRA_CONFIG]` in `scenes.sh`. `SCRIPT` uses the
`TUI_LIPAN_SNAPSHOT_SCRIPT` steps, such as `key:ctrl+b; type:?; wait:500`. `EXTRA_CONFIG` is TOML
appended to the generated `config.toml`; start it with a table header. Set `PROFILE`, `LAYOUT`,
`STARTUP`, or `SETUP` in front of the call to change the workspace; `capture.sh` documents each.

Scenes switch off the session switching animation: a still frame is taken on a frozen clock, so
the animation would never get past its first, empty frame. Clips keep it.

Use `160x45` for whole-workspace shots and `120x34` for overlays, where the text needs to stay
readable at page width. Review the PNG in `/tmp/rzc-preview` before embedding the WebP.

`desktop_scene NAME VIEWPORT SETTLE_MS STEPS [EXTRA_CONFIG]` takes a still of the desktop window with
no terminal version, for what only it can show. `STEPS` are a clip's. Name it `desktop-…`.

A full-screen program that starts small, such as btop, redraws for its pane only once the clock
moves. Use `"$fit"` as the script for scenes that show one.

## Add a clip

Call `clip NAME VIEWPORT SETTLE_MS STEPS [EXTRA_CONFIG]` in `scenes.sh`. It writes `NAME.mp4` and
`NAME-poster.webp`. `STEPS` has one step per line and runs in real time, not on the virtual clock
scenes use. `mouse:down,5,0`, `mouse:drag,130,20`, and `mouse:up,130,20` send a held
left-button drag at zero-based terminal cells, including several moves before release:

| Step | Effect |
| --- | --- |
| `key:C-b` | One key as `rozi send-keys` names it: `Enter`, `Escape`, `C-l`, `M-l`, `Up` |
| `type:TEXT` | Types `TEXT`, one character every 45 ms |
| `sleep:MS` | Waits |
| `run:COMMAND` | Runs a shell command in the sandbox, where `rozi` is this build |
| `float:X,Y,MS` | Alt-drags the floating pane on screen so its centre lands on cell `X,Y`, eased over `MS` |

A `rozi` typed into a pane is this build too. Clips are recorded at up to 60 frames a second
and written as a constant 60 fps MP4, without the recording indicator. A variable-rate file
lets one short gap advertise thousands of frames a second, and browsers then stutter through
the motion. The recording starts after `SETTLE_MS` and stops after the last step, so the clip
holds exactly the steps. Set `POSTER` to the second shown before the clip plays; the default
is its last frame. Set `FRAME` to a window title to record the MP4 as a terminal window with that
title bar (`frame.sh`); the page that plays it draws the corners, shadow, and glow. Set `GIF` to a
repository path to also write the clip as a GIF, which carries the whole window, shadow, and glow
itself. The `hero` clip uses both: its MP4 plays on the landing page and `assets/demo.gif` is the
repository README's demo. `READY` holds steps
played before the recording starts, and `PACE` the seconds each stretch between two
`run:stage mark NAME` steps lasts in the clip, so a wait never drags and both front ends reach each
moment together. The unfitted take stays in `/tmp/rzc-preview` for `pace.py`. A blinking dot may be in its off phase at a given second, so check the poster in
`/tmp/rzc-preview` after each run.

For a shared session, `duo NAME VIEWPORT SETTLE_MS STEPS TITLE_A TITLE_B [EXTRA_CONFIG] [CONFIG_B]`
attaches two clients to the session `SETUP` starts: window A takes control and window B follows,
with `CONFIG_B` appended to its own copy of the config. Put `a:` or `b:` in front of a `key:` or
`type:` step to send it to one window. `duo-frame.sh` turns the two recordings into one
2560x1440 MP4: two windows titled `TITLE_A` and `TITLE_B`, wired to the session they share. Use a
square viewport such as `80x40`. `together` is the example.

rozi runs in a pane of a second rozi session, started detached with `sessions new --detach` and
sized exactly with `split --size`. That pane answers terminal queries as a terminal emulator does;
through a bare pseudo-terminal, typed keys reach the focused pane but never rozi's own bindings.
The session keeps its config, state, and runtime files under the sandbox's `terminal/`, so the rozi
being recorded never lists it.

## Embed a screenshot

Pages show captures with the `CaptureGallery` component, which falls back to plain images on
GitHub. See [Screenshots](../../.agents/instructions/documentation.md#screenshots) in the
documentation instructions.
