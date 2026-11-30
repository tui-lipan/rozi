#!/usr/bin/env python3
"""duo.py TERMINAL_DIR COLS ROWS SETTLE_MS STEPS OUT_A OUT_B -- COMMAND_A -- COMMAND_B

Runs two commands side by side, each in its own pane of COLS x ROWS, records both panes' screens,
waits SETTLE_MS, then plays STEPS in real time against them. It is clip.py for two windows: two
rozi clients attached to one session, each recorded as the terminal around it draws it.

The panes belong to a detached rozi session whose config, state, and runtime directories are under
TERMINAL_DIR, as in clip.py. Each pane's screen is recorded with `rozi record start pane` into
OUT_A and OUT_B.

STEPS are separated by newlines. A step that targets one window starts with `a:` or `b:`:

  a:key:NAME    one key to window A, as `rozi send-keys` names it: Enter, C-a, M-Enter
  b:type:TEXT   literal text to window B, one character every 45 ms
  sleep:MS      wait
  run:COMMAND   run a shell command and wait for it
"""
import json
import os
import subprocess
import sys
import time

TYPE_DELAY = 0.045


def main() -> None:
    argv = sys.argv[1:]
    if argv.count("--") != 2 or argv.index("--") != 7:
        sys.exit(__doc__)
    terminal_dir, cols, rows, settle_ms, steps, out_a, out_b = argv[:7]
    split = argv.index("--", 8)
    commands = {"a": argv[8:split], "b": argv[split + 1:]}
    outputs = {"a": out_a, "b": out_b}

    xdg = ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR")
    terminal_env = dict(os.environ)
    for name in xdg:
        terminal_env[name] = os.path.join(terminal_dir, name.lower())
    os.makedirs(terminal_env["XDG_RUNTIME_DIR"], mode=0o700, exist_ok=True)

    def terminal(*args: str) -> str:
        return subprocess.run(["rozi", "--session", "clip-terminal", *args], env=terminal_env,
                              check=True, capture_output=True, text=True).stdout

    terminal_new = ["rozi", "sessions", "new", "clip-terminal", "--detach"]
    subprocess.run(terminal_new, env=terminal_env, check=True, capture_output=True)
    # Each command gets the caller's directories back, and not the pane's own ROZI variables, which
    # would make the rozi it starts a client of the terminal session.
    restore = [f"{name}={os.environ[name]}" for name in xdg if name in os.environ]
    panes: dict[str, str] = {}
    try:
        for side in ("a", "b"):
            panes[side] = str(json.loads(terminal(
                "split", "--size", f"{cols}x{rows}", "--argv",
                "env", *restore, "TERM=xterm-256color",
                "bash", "-c", 'unset "${!ROZI@}"; exec "$@"', "bash", *commands[side],
            ))["data"]["id"])
            # The first client takes layout control; give it time to attach before the second.
            time.sleep(1.5)

        time.sleep(int(settle_ms) / 1000)
        # Both start together, after the settle, so the clip holds exactly the steps.
        for side in ("a", "b"):
            terminal("record", "start", "pane", "--target", panes[side], "--max-fps", "60",
                     "--output", outputs[side])
        for step in steps.splitlines():
            step = step.strip()
            if not step:
                continue
            side = None
            if step[:2] in ("a:", "b:"):
                side, step = step[0], step[2:]
            kind, _, arg = step.partition(":")
            if kind in ("key", "type") and side is None:
                sys.exit(f"duo.py: {step!r} needs a window, a: or b:")
            if kind == "key":
                terminal("send-keys", "--target", panes[side], arg.strip())
            elif kind == "type":
                for ch in arg:
                    terminal("send-text", "--target", panes[side], ch)
                    time.sleep(TYPE_DELAY)
            elif kind == "sleep":
                time.sleep(int(arg) / 1000)
            elif kind == "run":
                subprocess.run(arg, shell=True, check=True)
            else:
                sys.exit(f"duo.py: unknown step {step!r}")
        for side in ("a", "b"):
            terminal("record", "stop", "--target", panes[side])
    finally:
        subprocess.run(["rozi", "sessions", "kill", "clip-terminal"], env=terminal_env,
                       check=False, capture_output=True)


if __name__ == "__main__":
    main()
