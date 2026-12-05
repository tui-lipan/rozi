# Agent integrations

First-party plugins that integrate supported coding agents with rozi's activity tracking.

- `opencode/`: OpenCode V2 session rows
- `session-hook.py`: report a Codex or Claude Code conversation ID directly from a
  `SessionStart` hook. This also works for Codex clients that use an embedded server.

## Report a conversation at startup

Add a command hook under `hooks.SessionStart` in Codex's `hooks.json` or Claude Code's
`settings.json`. Use the absolute path to the script and pass `codex` or `claude`.
Keep any existing hooks in the file.

```json
{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "python3 /absolute/path/to/session-hook.py codex"
          }
        ]
      }
    ]
  }
}
```

In Codex, review the hook through `/hooks` before using it. A running client loads the hook the
next time it starts.
