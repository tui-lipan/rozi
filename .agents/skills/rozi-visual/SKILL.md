---
name: rozi-visual
description: >-
  Launch isolated preview panes and capture or record rozi. Use for visible UI changes, real
  PTYs, terminal behavior, pane motion, live interaction or playable exports.
---

# Review a live rozi session

For deterministic component captures use [rozi-ui-snapshot](../rozi-ui-snapshot/SKILL.md).
For focus and component wiring use [rozi-ui](../rozi-ui/SKILL.md).

## Select the endpoint

Read `rozi skill print` and `rozi api describe` from the exact executable under review. Follow
its targeting and ownership contract. Use an absolute path when changing directories.

For private checks use [the isolated run recipe](../../instructions/development.md#isolated-run).
In the commands below replace `rozi` with the checkout binary and `--runtime-dir "$lab"`.
Add `--session lab` before pane commands for the detached server. Read IDs from `list-panes`.
For `capture-ui` and UI recordings, attach a client and address that UI from a second shell
with the same runtime directory, omitting `--session`. Stop only the owned session when done.

For a preview the user asked to see in their UI, use that UI's inherited routing instead.
Inspect its current layout first. Only target panes you created or the user named.

## Host graphics

For sized Ghostty windows use `ghostty-window-lab` if available. Set floating geometry before
mapping, isolate XDG directories, verify dimensions and close only the owned process. Stop the
detached session before closing its window.

For Kitty overlays, reconnects or native forwarding use `kitty-rendering-validation` if available.
Check outgoing host commands and a physical screenshot. A rozi PNG alone cannot establish
native forwarding. Measure release builds with compilation stopped.

## Iterate on rozi's UI with the user watching

Open `tools/ui-scenarios/lipan dev` in a preview pane, with the
[setup it needs](../../instructions/development.md#lipan-commands). Each save rebuilds the client and
swaps it in place while its private session and shells keep running. A build error leaves the last
working client up. Follow it from your own shell with `--events-jsonl /absolute/scratch/events.jsonl`
(a new file) and wait for `ready` before capturing. `recovered` means the previous build is showing.

```sh
rozi split --cwd /absolute/rozi --title 'rozi dev' --argv tools/ui-scenarios/lipan dev \
  --events-jsonl /absolute/scratch/events.jsonl
```

Detach that client to stop it. A dialog that was open closes on reload.

## Show a running application

Build the requested executable first. Launch it directly with `--argv` rather than typing a
shell command into an existing pane:

```sh
rozi split --cwd /absolute/project --title 'Preview' --argv /absolute/project/target/debug/app
```

Save `data.id` from the JSON response. `pty_ready:false` means the pane is starting, not that
creation failed; do not split again. Wait for a recognizable screen:

```sh
rozi capture-pane --target <ID> --wait-for 'Ready' --timeout 30s --format json
rozi capture-pane --target <ID> --render png --output /absolute/scratch/preview.png
```

Inspect the saved PNG for colors, borders, clipping and layering. Check for private paths,
hostnames and secrets before sharing it. Use `capture-ui --render png --output ...` for
rozi's chrome and overlays or `capture-pane` for one terminal application.

If the user wants to see the preview, use `pane reveal --target <ID>` in a Scrollable layout to
show it without changing focus. Use `split --focus` only when activating the preview is within
the request, and only through a UI endpoint. `--session NAME split --focus` cannot work.
Leave an approval preview running and tell the user its controls. Close only your own temporary
panes when they are no longer needed.

## Drive and inspect a flow

Inspect the target before input, then wait on its response:

```sh
rozi send-keys --target <ID> m --settle 500ms --timeout 10s --capture text
rozi capture-pane --target <ID> --render png --output /absolute/scratch/open.png
```

For mouse-driven app checks, locate the control in a pane capture and use its zero-based
column and row:

```sh
rozi send-mouse --target <ID> click 10 5 --settle 500ms --timeout 10s --capture text
```

`send-mouse` delivers input to the pane's application. To test rozi's own mouse handling,
run rozi as the application in a test pane and target that outer pane.

An animation with a continuously updating clock may never settle. Use recognizable text for
readiness and a recording for motion. Re-read IDs after a session or layout change.

## Drive rozi itself

To press real keys at a built client, run it as the program of a pane in an outer lab. The inner
client gets its own runtime directory and a disposable home, and `sh` with a plain prompt keeps
the username and hostname out of captures:

```sh
lab=$(mktemp -d /tmp/rz.XXXXXX) inner=$(mktemp -d /tmp/ri.XXXXXX) home=$(mktemp -d /tmp/rh.XXXXXX)
bin="$PWD/target/debug/rozi"
"$bin" --runtime-dir "$lab" sessions new host --detach --no-resurrect --cwd "$home"
"$bin" --runtime-dir "$lab" --session host split --cwd "$home" --argv env HOME="$home" \
  XDG_CONFIG_HOME="$home/c" XDG_STATE_HOME="$home/s" XDG_DATA_HOME="$home/d" \
  XDG_CACHE_HOME="$home/k" SHELL=/bin/sh PS1='$ ' "$bin" --runtime-dir "$inner" sessions new demo
```

Close the outer shell pane so the client fills the window. Then use `send-keys` and
`capture-pane` on the client's pane. Keys use tmux names such as `C-a`, `S-PageUp` and `Escape`,
and `--settle` needs `--timeout`. `--no-resurrect` works only with `--detach`, so leave it off
the attached inner client. Open any dialog with `"$bin" --runtime-dir "$inner" run-action <id>`.
The welcome card appears once per state directory; reopen it with `run-action tutorial`. Stop
`demo` in `$inner` before `host` in `$lab`.

## Record real motion

For a requested video or recording, record only the target needed for that task. Use absolute
scratch paths and a bounded duration. Set `--max-fps 60` for short animation reviews; the cap
limits capture frequency and cannot create frames that the application did not draw.

```sh
rozi record start --target <ID> --output /absolute/scratch/demo.rozirec --max-fps 60 --duration 30s
rozi record mark 'opening' --target <ID>
rozi send-keys --target <ID> d
rozi record stop --target <ID>
```

For chrome, pane movement, or overlays owned by rozi, use `record start ui` and `record stop --ui`
instead. A pane recording cannot show rozi's pane closing animation. Avoid recording unrelated
panes or personal screens. Verify completion with `record list`; do not stop another recording.
Detached recording paths refer to the session host; copy a remote file locally before export.

Live recording follows actual elapsed time, so delayed commands and subprocess output are
included. It is not a deterministic substitute for framework animation tests.

## Deliver a playable preview

Stop recording before export. Keep `.rozirec` as the source. Export a cast when text replay is
enough; it replaces displayed images with their terminal half-block approximations:

```sh
rozi record export /absolute/scratch/demo.rozirec --to cast /absolute/scratch/demo.cast
```

For a video, use `video-frames` to keep a constant canvas even when the terminal resized:

```sh
rozi record export /absolute/scratch/demo.rozirec --to video-frames /absolute/scratch/frames
ffmpeg -f concat -safe 0 -i /absolute/scratch/frames/frames.ffconcat \
  -vf 'pad=ceil(iw/2)*2:ceil(ih/2)*2' -c:v libx264 -bf 0 -pix_fmt yuv420p -fps_mode vfr \
  -movflags +faststart /absolute/scratch/demo.mp4
```

`video-frames` pads each frame to the maximum recorded width and height without stretching its
content. It renders the native frame before padding its pixels, preserving clipping at terminal
edges. `png-frames` preserves each frame's native dimensions. Both emit `frames.ffconcat`
with actual durations: use that listing, not a guessed `-framerate`, to preserve motion and
pauses. Check `rozi record --help` before using `video-frames` on an older binary.

Inspect frames at entry, exit, and the final state before handing over the artifact. Report
truncation or dropped changes if present. Delete temporary frame directories you created after
encoding; keep requested deliverables outside the repository. Repository documentation captures
must follow `tools/docs-captures/README.md` and use an isolated session.
