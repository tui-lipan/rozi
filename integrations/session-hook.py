#!/usr/bin/env python3
"""Pass the conversation ID and the final reply from a Codex or Claude Code hook to rozi."""

# `str | None` needs Python 3.10 without this, and macOS comes with 3.9.
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time

# The most rozi keeps of one reply.
MAX_REPLY_BYTES = 1024 * 1024


def request_ids(prompt: str) -> list[str]:
    header = prompt.partition("\n")[0]
    request = re.fullmatch(r"Request (rq_[a-f0-9]{6})(?: (?:for |from ).*|, following rq_[a-f0-9]{6})?:", header)
    if request:
        return [request[1]]
    frame = re.fullmatch(r"(?:Message(?: (?:for |from ).*)?|([0-9]+) messages) \(no reply needed\)((?: rq_[a-f0-9]{6})+)", header)
    if frame and str(frame[2].count(" ")) == (frame[1] or "1"):
        return frame[2].split()
    return []


def claude_receipts(path: str) -> list[str]:
    try:
        with open(path, "rb") as transcript:
            size = transcript.seek(0, os.SEEK_END)
            transcript.seek(max(0, size - MAX_REPLY_BYTES))
            if size > MAX_REPLY_BYTES:
                transcript.readline(MAX_REPLY_BYTES)
            lines = transcript.read(MAX_REPLY_BYTES).splitlines()
        ids = []
        for line in reversed(lines):
            record = json.loads(line)
            if record.get("type") == "user":
                content = record["message"]["content"]
                if isinstance(content, list):
                    content = "".join(p["text"] for p in content if p.get("type") == "text")
                if content:
                    ids.extend(request_ids(content))
                    break
            if record.get("type") == "attachment":
                attachment = record["attachment"]
                if attachment.get("type") == "queued_command":
                    ids.extend(request_ids(attachment["prompt"]))
        return ids[:64]
    except (OSError, ValueError, TypeError, KeyError, AttributeError, RecursionError):
        return []


def final_reply(payload: dict, agent: str) -> str | None:
    """The reply a Stop hook brings, as the JSON `--response-stdin` takes."""
    text = payload.get("last_assistant_message")
    if payload.get("hook_event_name") != "Stop" or not isinstance(text, str) or not text.strip():
        return None
    whole = text.encode("utf-8", "replace")
    turn = payload.get("turn_id")
    response = {
        "text": whole[:MAX_REPLY_BYTES].decode("utf-8", "ignore"),
        "turn_id": turn if isinstance(turn, str) else None,
        "source": "native-hook",
        "fidelity": "semantic",
        "complete": len(whole) <= MAX_REPLY_BYTES,
        "truncated": len(whole) > MAX_REPLY_BYTES,
    }
    path = payload.get("transcript_path")
    if agent == "claude" and isinstance(path, str) and (ids := claude_receipts(path)):
        response["read_requests"] = ids
    return json.dumps(response)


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
    reply = final_reply(payload, sys.argv[1])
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
