#!/usr/bin/env python3
"""desk.py WIDTHxHEIGHT SCALE SETTLE_MS STEPS SHOT RECORDING -- COMMAND [-- COMMAND_B]

Runs COMMAND, a rozi-desktop, as the only window of a private, invisible sway desktop of WIDTH x
HEIGHT physical pixels, waits SETTLE_MS, then plays STEPS in real time. It is clip.py for the
native window: keys come from a virtual keyboard, the pointer is sway's own, and what is saved are
the pixels the compositor put on its screen. Nothing appears on your own desktop.

SHOT is the PNG written after the last step and RECORDING the video of the steps; pass `-` for
either one to skip it. With COMMAND_B the desktop holds two windows side by side, A and B.

STEPS are separated by newlines and read as in clip.py:

  key:NAME      one key as `rozi send-keys` names it: Enter, Escape, C-b, M-l, Up
  type:TEXT     literal text, one character every 45 ms
  float:X,Y,MS  drag the floating pane by its title so its centre lands on clip.py's cell X,Y
  sleep:MS      wait
  run:COMMAND   run a shell command and wait for it
  record:       start RECORDING here instead of before the first step

With two windows, `a:` or `b:` in front of a key or type step focuses that window first.
"""
import glob
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time

TYPE_DELAY = 0.045
# A clip.py cell in logical pixels, so both tools read a `float:` step alike.
CLIP_CELL = (8, 16)
MODS = {"C": "ctrl", "M": "alt", "S": "shift", "D": "logo"}
KEYS = {
    "Enter": "Return", "Escape": "Escape", "Tab": "Tab", "Space": "space", "BSpace": "BackSpace",
    "PageUp": "Prior", "PageDown": "Next", "Up": "Up", "Down": "Down", "Left": "Left",
    "Right": "Right", "Home": "Home", "End": "End",
}


def sleep_until(moment: float) -> None:
    time.sleep(max(0.0, moment - time.monotonic()))


class Desk:
    def __init__(self, size: str, scale: str, commands: list[list[str]]) -> None:
        self.width, self.height = (int(v) / float(scale) for v in size.split("x"))
        self.size, self.scale = size, scale
        self.procs: list[subprocess.Popen] = []
        # Short: sway's socket path must fit in 108 bytes.
        self.dir = tempfile.mkdtemp(prefix="rzd.", dir="/tmp")
        self.env = {k: v for k, v in os.environ.items()
                    if k not in {"DISPLAY", "WAYLAND_DISPLAY", "SWAYSOCK"}}
        self.commands = commands

    def start(self) -> None:
        runtime = self.env["XDG_RUNTIME_DIR"]
        before = set(glob.glob(f"{runtime}/wayland-*"))
        config = os.path.join(self.dir, "sway.conf")
        with open(config, "w", encoding="utf-8") as file:
            file.write(
                f"xwayland disable\n"
                f"output HEADLESS-1 mode --custom {self.size}@60Hz\n"
                f"output HEADLESS-1 scale {self.scale}\n"
                f"output HEADLESS-1 bg #06070f solid_color\n"
                "default_border none\nfocus_follows_mouse no\nseat * hide_cursor 400\n"
            )
        log = open(os.path.join(self.dir, "sway.log"), "wb")
        self.procs.append(subprocess.Popen(
            ["sway", "--unsupported-gpu", "-c", config],
            env={**self.env, "WLR_BACKENDS": "headless", "WLR_LIBINPUT_NO_DEVICES": "1"},
            stdout=log, stderr=log, stdin=subprocess.DEVNULL))
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            sockets = glob.glob(f"{runtime}/sway-ipc.*.{self.procs[0].pid}.sock")
            displays = [p for p in set(glob.glob(f"{runtime}/wayland-*")) - before
                        if not p.endswith(".lock")]
            if sockets and displays:
                break
            time.sleep(0.1)
        else:
            sys.exit(f"desk.py: sway did not start, see {self.dir}/sway.log")
        self.env.update(SWAYSOCK=sockets[0], WAYLAND_DISPLAY=os.path.basename(displays[0]))
        # A seat has a keyboard only while a virtual one is connected.
        self.procs.append(subprocess.Popen(["wtype", "-s", "3600000", "-k", "Shift_L"], env=self.env))
        self.sway("seat - cursor set 1 1")
        for index, command in enumerate(self.commands):
            app_log = open(os.path.join(self.dir, f"app-{index}.log"), "wb")
            self.procs.append(subprocess.Popen(command, env=self.env, stdout=app_log, stderr=app_log,
                                               stdin=subprocess.DEVNULL))
            self.wait_windows(index + 1)
            # The first client takes layout control; give it time to attach before the second.
            time.sleep(1.5)

    def sway(self, *args: str) -> str:
        return subprocess.run(["swaymsg", *args], env=self.env, check=True, capture_output=True,
                              text=True).stdout

    def windows(self) -> list[dict]:
        found = []

        def walk(node: dict) -> None:
            if node.get("app_id"):
                found.append(node)
            for child in node.get("nodes", []):
                walk(child)

        walk(json.loads(self.sway("-t", "get_tree", "-r")))
        return found

    def wait_windows(self, count: int) -> None:
        deadline = time.monotonic() + 20
        while len(self.windows()) < count:
            if time.monotonic() > deadline:
                sys.exit(f"desk.py: no window appeared, see {self.dir}")
            time.sleep(0.1)

    def key(self, name: str) -> None:
        mods = []
        while len(name) > 2 and name[1] == "-" and name[0] in MODS:
            mods.append(MODS[name[0]])
            name = name[2:]
        if name == "BTab":
            mods.append("shift")
            name = "Tab"
        args = [a for mod in mods for a in ("-M", mod)]
        args += ["-k", KEYS.get(name, name)]
        args += [a for mod in reversed(mods) for a in ("-m", mod)]
        # Without the trailing wait the keyboard leaves before the key's release.
        subprocess.run(["wtype", *args, "-s", "30"], env=self.env, check=True)

    def type(self, text: str) -> None:
        for ch in text:
            due = time.monotonic() + TYPE_DELAY
            subprocess.run(["wtype", "--", ch], env=self.env, check=True)
            sleep_until(due)

    def drag(self, x0: float, y0: float, x1: float, y1: float, ms: int) -> None:
        self.sway(f"seat - cursor set {round(x0)} {round(y0)}")
        time.sleep(0.12)
        self.sway("seat - cursor press BTN_LEFT")
        start, seconds = time.monotonic(), ms / 1000
        while (t := (time.monotonic() - start) / seconds) < 1:
            # Eased in and out, so the drag moves like a hand rather than at constant speed.
            t = t * t * (3 - 2 * t)
            self.sway(f"seat - cursor set {round(x0 + (x1 - x0) * t)} {round(y0 + (y1 - y0) * t)}")
            time.sleep(0.008)
        self.sway(f"seat - cursor set {round(x1)} {round(y1)}")
        time.sleep(0.05)
        self.sway("seat - cursor release BTN_LEFT")

    def drag_float(self, col: int, row: int, ms: int) -> None:
        layout = json.loads(subprocess.run(["rozi", "layout", "get", "--format", "json"], env=self.env,
                                           capture_output=True, text=True, check=True).stdout)["data"]
        client = layout["client"]
        cell_w = self.width / client["viewport"]["cols"]
        cell_h = self.height / client["viewport"]["rows"]
        rect = next(p["view_rect"] for w in layout["workspaces"]
                    if w["index"] == client["active_workspace"]
                    for p in w["panes"] if p["floating"])
        centre_x = (rect["x"] + rect["width"] / 2) * cell_w
        centre_y = (rect["y"] + rect["height"] / 2) * cell_h
        title_y = (rect["y"] + 0.5) * cell_h
        dx, dy = col * CLIP_CELL[0] - centre_x, row * CLIP_CELL[1] - centre_y
        self.drag(centre_x, title_y, centre_x + dx, title_y + dy, ms)

    def focus(self, side: str) -> None:
        window = sorted(self.windows(), key=lambda n: n["rect"]["x"])["ab".index(side)]
        if not window["focused"]:
            self.sway(f"[con_id={window['id']}] focus")
            time.sleep(0.05)

    def stop(self) -> None:
        for proc in reversed(self.procs):
            proc.terminate()
        for proc in self.procs:
            try:
                proc.wait(5)
            except subprocess.TimeoutExpired:
                proc.kill()
        shutil.rmtree(self.dir, ignore_errors=True)


def main() -> None:
    argv = sys.argv[1:]
    if "--" not in argv or argv.index("--") != 6:
        sys.exit(__doc__)
    size, scale, settle_ms, steps, shot, recording = argv[:6]
    rest, commands = argv[7:], [[]]
    for arg in rest:
        if arg == "--":
            commands.append([])
        else:
            commands[-1].append(arg)

    desk = Desk(size, scale, commands)
    recorder = None

    def record() -> subprocess.Popen:
        proc = subprocess.Popen(
            ["wf-recorder", "-y", "-D", "-o", "HEADLESS-1", "-c", "libx264rgb", "-x", "bgr0",
             "-p", "preset=ultrafast", "-p", "crf=4", "-f", recording],
            env=desk.env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL)
        time.sleep(0.5)
        return proc

    try:
        desk.start()
        time.sleep(int(settle_ms) / 1000)
        if recording != "-" and "record:" not in steps.split():
            recorder = record()
        for step in steps.splitlines():
            step = step.strip()
            if not step:
                continue
            if step[:2] in ("a:", "b:"):
                desk.focus(step[0])
                step = step[2:]
            kind, _, arg = step.partition(":")
            if kind == "key":
                desk.key(arg.strip())
            elif kind == "type":
                desk.type(arg)
            elif kind == "float":
                col, row, ms = (int(v) for v in arg.split(","))
                desk.drag_float(col, row, ms)
            elif kind == "sleep":
                time.sleep(int(arg) / 1000)
            elif kind == "run":
                subprocess.run(arg, shell=True, check=True)
            elif kind == "record":
                recorder = record()
            else:
                sys.exit(f"desk.py: unknown step {step!r}")
        if recorder:
            recorder.send_signal(signal.SIGINT)
            recorder.wait(20)
        if shot != "-":
            subprocess.run(["grim", "-o", "HEADLESS-1", shot], env=desk.env, check=True)
    finally:
        if recorder and recorder.poll() is None:
            recorder.kill()
        desk.stop()


if __name__ == "__main__":
    main()
