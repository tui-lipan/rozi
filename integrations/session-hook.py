#!/usr/bin/env python3
"""Pass the conversation ID and the final reply from a Codex or Claude Code hook to rozi."""

# `str | None` needs Python 3.10 without this, and macOS comes with 3.9.
from __future__ import annotations

import json
import os
import subprocess
import sys
import time

# The most rozi keeps of one reply.
MAX_REPLY_BYTES = 1024 * 1024


def final_reply(payload: dict) -> str | None:
    """The reply a Stop hook brings, as the JSON `--response-stdin` takes."""
    text = payload.get("last_assistant_message")
    if payload.get("hook_event_name") != "Stop" or not isinstance(text, str) or not text.strip():
        return None
    whole = text.encode("utf-8", "replace")
    turn = payload.get("turn_id")
    return json.dumps({
        "text": whole[:MAX_REPLY_BYTES].decode("utf-8", "ignore"),
        "turn_id": turn if isinstance(turn, str) else None,
        "source": "native-hook",
        "fidelity": "semantic",
        "complete": len(whole) <= MAX_REPLY_BYTES,
        "truncated": len(whole) > MAX_REPLY_BYTES,
    })


def main() -> None:
    if len(sys.argv) != 2 or sys.argv[1] not in {"claude", "codex"}:
        return
    if os.environ.get("ROZI_TERMINAL") != "1" or not os.environ.get("ROZI_PANE"):
        return
    try:
        payload = json.loads(sys.stdin.buffer.read(16 * MAX_REPLY_BYTES))
    except (ValueError, RecursionError):
        return
    session = payload.get("session_id") if isinstance(payload, dict) else None
    if not isinstance(session, str) or not session or session.startswith("-"):
        return
    reply = final_reply(payload)
    if payload.get("hook_event_name") == "Stop" and reply is None:
        return

    command = [
        os.environ.get("ROZI_BIN") or "rozi",
        "--here", "agents", "report", "--from-hook", "--agent", sys.argv[1],
        "--native-session", session,
    ]
    if reply is not None:
        command.append("--response-stdin")
    # SessionStart can run before the pane shows enough information to identify the agent. At the
    # end of a turn the agent waits for this hook, so it does not hold it up.
    for delay in (0, 0.1, 0.2, 0.4, 0.8) if reply is None else (0, 0.2):
        time.sleep(delay)
        try:
            result = subprocess.run(
                command,
                input=(reply or "").encode(),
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
