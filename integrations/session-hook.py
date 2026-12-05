#!/usr/bin/env python3
"""Pass the conversation ID from a Codex or Claude Code hook to rozi."""

import json
import os
import subprocess
import sys
import time


def main() -> None:
    if len(sys.argv) != 2 or sys.argv[1] not in {"claude", "codex"}:
        return
    if os.environ.get("ROZI_TERMINAL") != "1" or not os.environ.get("ROZI_PANE"):
        return
    try:
        payload = json.loads(sys.stdin.buffer.read(65_536))
    except (ValueError, RecursionError):
        return
    session = payload.get("session_id") if isinstance(payload, dict) else None
    if not isinstance(session, str) or not session or session.startswith("-"):
        return

    command = [
        os.environ.get("ROZI_BIN") or "rozi",
        "--here", "agents", "report", "--from-hook", "--agent", sys.argv[1],
        "--native-session", session,
    ]
    # SessionStart can run before the pane shows enough information to identify the agent.
    for delay in (0, 0.1, 0.2, 0.4, 0.8):
        time.sleep(delay)
        try:
            result = subprocess.run(
                command,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                timeout=1,
                check=False,
            )
        except (OSError, ValueError, subprocess.TimeoutExpired):
            return
        if result.returncode == 0:
            return
        try:
            error = json.loads(result.stdout)
        except ValueError:
            return
        if not isinstance(error, dict) or error.get("code") != "conflict":
            return


if __name__ == "__main__":
    main()
