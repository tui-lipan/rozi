# Agent integrations

First-party plugins that integrate supported coding agents with rozi's activity tracking.

- `opencode/`: OpenCode V2 session rows
- `session-hook.py`: report a Codex or Claude Code conversation ID directly from a
  `SessionStart` hook, and each final reply from a `Stop` hook. This also works for Codex clients that use an embedded server.

## Report a conversation and its replies

Add a command hook under `hooks.SessionStart` and `hooks.Stop` in Codex's `hooks.json` or Claude Code's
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
    ],
    "Stop": [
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

`SessionStart` lets rozi reopen the conversation. `Stop` lets
[`agents response`](../docs/agents.md#read-the-agents-response) return the reply as the agent wrote
it, instead of what the terminal shows. It needs a rozi with the `agent-replies` capability.

In Codex, review the hook through `/hooks` before using it. A running client loads the hook the
next time it starts.

For Claude Code, the Stop hook also checks the last 1 MiB of the transcript named by the hook
for rozi requests in the turn. It reports their IDs with the reply. A missing or unreadable
transcript leaves the reply intact.
