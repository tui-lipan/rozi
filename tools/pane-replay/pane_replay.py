#!/usr/bin/env python3
"""Replay one synthetic two-pane workload in private rozi sessions and compare the results.

A busy pane writes mixed-width history, is resized, then writes and repaints more. An idle pane
prints once and stays quiet. Each run gets its own session, home and runtime directory. After the
last write the tool captures both panes from the session server and from the attached client, and
fails unless every run ends with the same text, cursor and scrollback. See README.md beside this
file. Needs a Unix host and an already built rozi.
"""

import argparse
import difflib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import re
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time

SESSION = "replay"
# Terminal sizes in cells. The busy pane starts at the first size and ends at the second.
BUSY_SIZES = [(72, 24), (45, 18)]
IDLE_SIZE = (36, 12)
IDLE_X = 78
# What a floating pane's border and title bar take from its rectangle.
CHROME = (2, 3)
# The smallest window that shows both panes whole. The tool's own clients start at this size.
WINDOW = (120, 36)
ROWS_PER_PHASE = 120
MARKER = "READY PHASE "
REPAINTS = 60
TIMEOUT = 20

# Every row starts with its number, so a lost, repeated or reordered row shows up in the diff.
ROW_KINDS = [
    "plain ascii",
    "\x1b[1;32mbold green\x1b[0m then \x1b[38;5;208mindexed\x1b[0m and \x1b[48;2;40;60;90mrgb\x1b[0m",
    "wide 漢字かな交じり文 한국어 텍스트",
    "emoji 🦀 🚀 family 👩‍👩‍👧 flag 🇵🇱 heart ❤️",
    "combining e\u0301 a\u0308 n\u0303 o\u0302\u0323",
    "ascii that wraps " + "0123456789" * 9,
    "wide that wraps " + "界" * 50,
    "tabs\tstop\there",
    "",
]


def row(number):
    return f"{number:04d} {ROW_KINDS[number % len(ROW_KINDS)]}"


def wait_until(ready, description, timeout=TIMEOUT):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = ready()
        if value:
            return value
        time.sleep(.05)
    raise RuntimeError(f"timed out waiting for {description}")


def guest(role, gates):
    """Runs inside a pane. Waits for each gate file, so output never races a resize."""
    attributes = termios.tcgetattr(0)
    attributes[3] &= ~(termios.ECHO | termios.ICANON)
    termios.tcsetattr(0, termios.TCSANOW, attributes)
    sys.stdout.reconfigure(encoding="utf-8")

    def write(text):
        sys.stdout.write(text)
        sys.stdout.flush()

    def wait_for_size(size):
        wait_until(lambda: tuple(os.get_terminal_size()) == size, f"{size}", timeout=600)

    if role == "idle":
        wait_until((gates / "phase0").exists, "the first phase", timeout=600)
        wait_for_size(IDLE_SIZE)
        write("idle pane\r\nwide 漢字 and 🦀\r\nREADY IDLE")
    else:
        for phase, (columns, rows) in enumerate(BUSY_SIZES):
            wait_until((gates / f"phase{phase}").exists, f"phase {phase}", timeout=600)
            wait_for_size((columns, rows))
            write("\r\n" if phase else "")
            start = phase * ROWS_PER_PHASE
            for number in range(start, start + ROWS_PER_PHASE):
                write(row(number) + "\r\n")
            # Repaint in place, one small write per frame, as a progress display would.
            for frame in range(REPAINTS):
                spinner = "|/-\\"[frame % 4]
                write(f"\x1b[{rows};1H\x1b[2K{spinner} frame {frame:03d} 進捗 "
                      + "█" * (frame * 20 // REPAINTS))
                time.sleep(.01)
            # The marker is the last write and the cursor rests on its end, so a capture that
            # shows the whole marker also has the final cursor. Before the resize it is on the
            # bottom row, like a shell's: engines drop rows below the cursor when a pane shrinks.
            last = phase == len(BUSY_SIZES) - 1
            write(("\x1b[4 q\x1b[5;7H\x1b[K" if last else "\r\n") + f"{MARKER}{phase}")
    while True:
        signal.pause()


class Lab:
    """One private session. Closing it stops only what it started."""

    def __init__(self, binary, engine):
        self.binary = binary
        self.root = Path(tempfile.mkdtemp(prefix="rzr.", dir="/tmp")).resolve()
        self.home = self.root / "home"
        self.runtime = self.root / "rt"
        for directory in (self.home, self.runtime, self.runtime / "config"):
            directory.mkdir(mode=0o700)
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(("ROZI", "XDG_CONFIG", "XDG_STATE", "XDG_DATA", "XDG_CACHE"))}
        # Skip Rozi's login shell probe, which can source the caller's ENV even with a private HOME.
        self.env.update(HOME=str(self.home), SHELL="", TERM="xterm-256color")
        self.client = None
        self.master = None
        # JSON strings are valid TOML basic strings for these values.
        (self.runtime / "config" / "config.toml").write_text(f"""\
shell = {json.dumps(self.guest_argv("idle"))}
[shell_integration]
mode = "off"
[session]
autosave = false
resurrect = false
terminal_engine = {json.dumps(engine)}
[animations]
enabled = false
[updates]
check = false
count_usage = false
release_notes = false
[desktop]
window_size = [{WINDOW[0]}, {WINDOW[1]}]
""")

    def guest_argv(self, role):
        return [sys.executable, str(Path(__file__).resolve()), "--guest", role, str(self.home)]

    def rozi(self, *arguments):
        result = subprocess.run([self.binary, "--runtime-dir", str(self.runtime), *arguments],
                                env=self.env, stdin=subprocess.DEVNULL, capture_output=True,
                                text=True, timeout=TIMEOUT + 10)
        if result.returncode:
            raise RuntimeError(f"rozi --runtime-dir {self.runtime} {shlex.join(arguments)}: "
                               f"{result.stderr or result.stdout}")
        return result.stdout

    def client_sockets(self):
        return list(self.runtime.rglob("control-*.sock"))

    def attach(self, kind, desktop):
        attach = ["--runtime-dir", str(self.runtime), "sessions", "attach", SESSION]
        if kind == "manual":
            private = [f"{key}={self.env[key]}" for key in ("HOME", "SHELL")]
            print("Attach from the terminal under test, at "
                  f"{WINDOW[0]}x{WINDOW[1]} cells or larger:\n\n  "
                  + shlex.join(["env", *private, self.binary, *attach]) + "\n", flush=True)
            timeout = 600
        elif kind == "desktop":
            self.client = subprocess.Popen([desktop, *attach], env=self.env,
                                           stdin=subprocess.DEVNULL)
            timeout = 60
        else:
            self.master, slave = pty.openpty()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", WINDOW[1], WINDOW[0], 0, 0))
            self.client = subprocess.Popen([self.binary, *attach], env=self.env, stdin=slave,
                                           stdout=slave, stderr=slave,
                                           preexec_fn=lambda: os.login_tty(0))
            os.close(slave)
            threading.Thread(target=self.drain, daemon=True).start()
            timeout = TIMEOUT
        return wait_until(self.client_sockets, f"the {kind} client", timeout)[0]

    def drain(self):
        try:
            while os.read(self.master, 65536):
                pass
        except OSError:
            pass

    def close(self):
        if self.client is not None:
            self.client.terminate()
            try:
                self.client.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.client.kill()
                self.client.wait()
        else:
            # A client attached by hand outlives its session and saves state as it leaves, so
            # detach it and let it finish before removing the directory.
            for socket in self.client_sockets():
                self.rozi("--socket", str(socket), "run-action", "quit")
            wait_until(lambda: not self.client_sockets(), f"the client to leave {self.runtime}")
        if self.master is not None:
            os.close(self.master)
        # If this fails the directory stays, because its name is what stops the session by hand.
        if list(self.runtime.rglob(f"session-{SESSION}*.sock")):
            self.rozi("sessions", "kill", SESSION)
        shutil.rmtree(self.root)


def capture(lab, endpoint, pane):
    """The state a second run must reproduce. The palette belongs to the client's theme."""
    text = json.loads(lab.rozi(*endpoint, "capture-pane", "--target", str(pane),
                               "--scrollback", "full", "--format", "json"))["data"]["text"]
    frame = json.loads(lab.rozi(*endpoint, "capture-pane", "--target", str(pane),
                                "--render", "spans", "--format", "json"))["data"]["frame"]
    return {"size": [frame["width"], frame["height"]], "cursor": frame["cursor"],
            "screen": frame["rows"], "scrollback": text.splitlines()}


def replay(lab, kind, desktop, output, hold):
    lab.rozi("sessions", "new", SESSION, "--detach", "--no-resurrect", "--cwd", str(lab.home))
    server = ("--session", SESSION)
    lab.rozi(*server, "split", "--cwd", str(lab.home), "--argv", *lab.guest_argv("busy"))

    def list_panes(endpoint):
        listed = json.loads(lab.rozi(*endpoint, "list-panes", "--format", "json"))["data"]
        return {"busy" if pane["argv"] else "idle": pane["reference"] for pane in listed}

    references = list_panes(server)
    panes = {name: reference["pane_id"] for name, reference in references.items()}
    client = ("--socket", str(lab.attach(kind, desktop)))
    # A starting client answers with a pane of its own until it has joined the session.
    wait_until(lambda: list_panes(client) == references, "the client to join the session")

    def frame(endpoint, name):
        return json.loads(lab.rozi(*endpoint, "capture-pane", "--target", str(panes[name]),
                                   "--render", "spans", "--format", "json"))["data"]["frame"]

    def place(name, x, size):
        rect = f"{x},0,{size[0] + CHROME[0]},{size[1] + CHROME[1]}"

        def placed():
            # Floats are stored as fractions of the canvas, so ask again if the window changed size.
            lab.rozi(*client, "pane", "set", "--target", str(panes[name]), "--floating", "true",
                     "--rect", rect)
            return all((drawn["width"], drawn["height"]) == size
                       for drawn in (frame(server, name), frame(client, name)))
        wait_until(placed, f"the {name} pane to be {size[0]}x{size[1]}. "
                   f"Enlarge the client to at least {WINDOW[0]}x{WINDOW[1]} cells and retry")

    def wait_for(name, marker):
        for endpoint in (server, client):
            lab.rozi(*endpoint, "capture-pane", "--target", str(panes[name]),
                     "--wait-for", marker, "--timeout", f"{TIMEOUT}s")

    # rozi draws a cursor only in the focused pane, and the busy pane's is the one to look at.
    lab.rozi(*client, "focus", str(panes["busy"]))
    place("idle", IDLE_X, IDLE_SIZE)
    for phase, size in enumerate(BUSY_SIZES):
        place("busy", 0, size)
        (lab.home / f"phase{phase}").touch()
        wait_for("busy", f"{MARKER}{phase}")
        wait_for("idle", "READY IDLE")
    state = {f"{name}/{side}": capture(lab, endpoint, panes[name])
             for name in panes for side, endpoint in (("server", server), ("client", client))}
    if output is not None:
        output.mkdir(parents=True, exist_ok=True)
        (output / "state.json").write_text(json.dumps(state, ensure_ascii=False, indent=1) + "\n")
        (output / "scrollback.txt").write_text("\n".join(state["busy/client"]["scrollback"]) + "\n")
        lab.rozi(*client, "capture-ui", "--render", "png", "--output", str(output / "ui.png"))
    if hold:
        input("Final state is on screen. Press Enter to stop this run. ")
    return state


def check_complete(state):
    """Two empty captures are equal too, so check the workload arrived before comparing runs."""
    problems = []
    for side in ("server", "client"):
        busy = state[f"busy/{side}"]
        if tuple(busy["size"]) != BUSY_SIZES[-1]:
            problems.append(f"busy/{side}: ended at {busy['size']}, not {BUSY_SIZES[-1]}")
        # The space keeps the digits of a wrapped row from passing as a row number.
        numbers = [int(line[:4]) for line in busy["scrollback"] if re.match(r"\d{4}( |$)", line)]
        expected = list(range(ROWS_PER_PHASE * len(BUSY_SIZES)))
        if numbers != expected:
            problems.append(f"busy/{side}: rows missing {sorted(set(expected) - set(numbers))}, "
                            f"or repeated or out of order ({len(numbers)} of {len(expected)})")
        cursor = busy["cursor"] or {}
        if (cursor.get("x"), cursor.get("y")) != (6 + len(MARKER) + 1, 4):
            problems.append(f"busy/{side}: cursor is not at the end of the marker: {cursor}")
    return problems


def differences(expected, actual, label):
    lines = []
    for key in expected:
        if expected[key] != actual[key]:
            before, after = (json.dumps(side[key], ensure_ascii=False, indent=1).splitlines()
                             for side in (expected, actual))
            lines += list(difflib.unified_diff(before, after, f"{label[0]} {key}",
                                               f"{label[1]} {key}", lineterm="", n=1))[:40]
    return lines


def main():
    if sys.argv[1:2] == ["--guest"]:
        guest(sys.argv[2], Path(sys.argv[3]))
    # Unwind on a plain kill or a `timeout`, so the session never outlives the tool.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("binary", help="built rozi to test")
    parser.add_argument("--clients", default="pty,pty",
                        help="comma-separated client per run: pty, manual or desktop "
                             "(default: pty,pty)")
    parser.add_argument("--desktop", help="built rozi-desktop, for desktop runs")
    parser.add_argument("--engine", default="native", choices=["native", "alacritty", "ghostty"],
                        help="terminal engine for the server and client (default: native)")
    parser.add_argument("--output", type=Path, help="save each run's state, scrollback and UI PNG")
    parser.add_argument("--hold", action="store_true",
                        help="keep manual and desktop clients open until you press Enter")
    args = parser.parse_args()
    clients = args.clients.split(",")
    if not set(clients) <= {"pty", "manual", "desktop"}:
        parser.error("--clients takes pty, manual and desktop")
    if "desktop" in clients and not args.desktop:
        parser.error("a desktop run needs --desktop PATH")
    binary = str(Path(args.binary).resolve(strict=True))
    desktop = args.desktop and str(Path(args.desktop).resolve(strict=True))
    # A client missing the requested engine can silently fall back to another one.
    for executable in ([binary, desktop] if "desktop" in clients else [binary]):
        version = subprocess.check_output([executable, "--version"], text=True)
        engines = next((line for line in version.splitlines() if line.startswith("terminal_engines=")), "")
        if args.engine not in engines.partition("=")[2].split(","):
            parser.error(f"{executable} does not advertise the {args.engine} engine")

    failed = False
    reference = None
    for number, kind in enumerate(clients, 1):
        lab = Lab(binary, args.engine)
        try:
            output = args.output and args.output / f"run{number}-{kind}"
            state = replay(lab, kind, desktop, output, args.hold and kind != "pty")
        finally:
            lab.close()
        problems = check_complete(state)
        for name in ("busy", "idle"):
            problems += differences(state[f"{name}/server"], state[f"{name}/client"],
                                    (f"run {number} {name}/server", f"run {number} {name}/client"))
        if reference is None:
            reference = state
        for key in reference:
            problems += differences(reference[key], state[key], (f"run 1 {key}", f"run {number} {key}"))
        digest = hashlib.sha256(json.dumps(state, sort_keys=True).encode()).hexdigest()
        busy = state["busy/client"]
        print(json.dumps({"run": number, "client": kind, "engine": args.engine, "sha256": digest,
                          "busy_size": busy["size"], "busy_cursor": busy["cursor"],
                          "busy_lines": len(busy["scrollback"]), "ok": not problems}), flush=True)
        for problem in problems:
            print(problem, file=sys.stderr)
        failed |= bool(problems)
    print("DIFFERENT" if failed else f"SAME: {len(clients)} runs ended in one state")
    return failed


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
    except RuntimeError as error:
        sys.exit(f"pane_replay.py: {error}")
