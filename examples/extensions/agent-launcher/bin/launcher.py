#!/usr/bin/env python3
"""List the coding agents installed on this host in a right-click submenu, and open the chosen one.

`watch` runs on every host and publishes that host's agents; `open` runs on the active session's
host when the user picks one.
"""

from __future__ import annotations

import json
import os
import shlex
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROZI = os.environ.get("ROZI_BIN", "rozi")
POLL_SECONDS = 30.0

# id: (label, executables). Cursor's `cursor` opens its editor, so only `cursor-agent` counts.
AGENTS: dict[str, tuple[str, tuple[str, ...]]] = {
    "claude": ("Claude Code", ("claude",)),
    "codex": ("Codex", ("codex",)),
    "opencode": ("OpenCode", ("opencode",)),
    "gemini": ("Gemini CLI", ("gemini",)),
    "copilot": ("GitHub Copilot", ("copilot",)),
    "cursor": ("Cursor Agent", ("cursor-agent",)),
    "antigravity": ("Antigravity", ("agy", "antigravity")),
    "amp": ("Amp", ("amp",)),
    "aider": ("Aider", ("aider",)),
    "cline": ("Cline", ("cline",)),
    "devin": ("Devin CLI", ("devin",)),
    "droid": ("Droid", ("droid",)),
    "goose": ("Goose", ("goose",)),
    "grok": ("Grok", ("grok",)),
    "hermes": ("Hermes", ("hermes",)),
    "kilo": ("Kilo Code", ("kilo",)),
    "kimi": ("Kimi Code", ("kimi",)),
    "kiro": ("Kiro CLI", ("kiro-cli",)),
    "maki": ("Maki", ("maki",)),
    "mastracode": ("Mastra Code", ("mastracode",)),
    "omp": ("OMP", ("omp",)),
    "pi": ("Pi", ("pi",)),
    "qoder": ("Qoder CLI", ("qodercli", "qoder")),
}

# A service's PATH is often shorter than a login shell's; these are where installers put agents.
EXTRA_DIRECTORIES = (
    "~/.local/bin",
    "~/.local/share/mise/shims",
    "~/.npm-global/bin",
    "~/.bun/bin",
    "~/.cargo/bin",
    "~/.volta/bin",
    "/opt/homebrew/bin",
    "/usr/local/bin",
)


def settings() -> dict[str, object]:
    try:
        value = json.loads(os.environ.get("ROZI_EXTENSION_CONFIG", "{}"))
    except json.JSONDecodeError:
        return {}
    return value if isinstance(value, dict) else {}


def strings(config: dict[str, object], key: str) -> list[str]:
    value = config.get(key)
    return [item for item in value if isinstance(item, str)] if isinstance(value, list) else []


def search_path() -> str:
    directories = os.environ.get("PATH", "").split(os.pathsep)
    directories += [str(Path(directory).expanduser()) for directory in EXTRA_DIRECTORIES]
    return os.pathsep.join(directory for directory in directories if directory)


def find(agent: str) -> str | None:
    """The agent's executable on this host."""
    for name in AGENTS[agent][1]:
        if path := shutil.which(name, path=search_path()):
            return path
    return None


def custom_agents(config: dict[str, object]) -> dict[str, tuple[str, str]]:
    """`custom` settings, `Label=command line`, by row id."""
    found = {}
    for index, item in enumerate(strings(config, "custom")):
        label, _, command = item.partition("=")
        if label.strip() and command.strip():
            found[f"custom:{index}"] = (label.strip(), command.strip())
    return found


def rows(config: dict[str, object]) -> list[dict[str, str]]:
    wanted = strings(config, "agents") or list(AGENTS)
    listed = [
        {"id": agent, "label": AGENTS[agent][0]}
        for agent in wanted
        if agent in AGENTS and find(agent)
    ]
    listed += [{"id": row, "label": label} for row, (label, _) in custom_agents(config).items()]
    return listed


def extra_args(config: dict[str, object], agent: str) -> list[str]:
    for item in strings(config, "args"):
        name, _, args = item.partition("=")
        if name.strip() == agent:
            return shlex.split(args)
    return []


def split_command(entry: str, config: dict[str, object], source: str) -> list[str] | None:
    """The `rozi split` that opens `entry`. The row only names an agent: what runs is looked up
    here again, on this host."""
    command = [ROZI, "split", "--focus", "--format", "json"]
    if source:
        # rozi starts this process in the clicked pane's directory.
        command += ["--target", source, "--cwd", os.getcwd()]
    if entry in AGENTS:
        path = find(entry)
        return [*command, "--argv", path, *extra_args(config, entry)] if path else None
    if entry in (custom := custom_agents(config)):
        return [*command, "--", custom[entry][1]]
    return None


def notify(message: str) -> None:
    subprocess.run([ROZI, "notify", message, "--title", "Agent launcher", "--level", "error"],
                   check=False)


def open_agent() -> int:
    config = settings()
    entry = os.environ.get("ROZI_MENU_ENTRY", "")
    source = os.environ.get("ROZI_SOURCE_PANE", "")
    try:
        command = split_command(entry, config, source)
    except ValueError as error:
        notify(f"The args setting for {entry} is not valid: {error}")
        return 0
    if command is None:
        notify(f"{entry or 'No agent'} is not installed on this host")
        return 0
    # In an empty workspace there is no pane to follow, so start where a new pane would.
    cwd = None if source else Path.home()
    result = subprocess.run(command, capture_output=True, text=True, check=False, cwd=cwd)
    if result.returncode != 0:
        notify(result.stderr.strip() or "The pane could not be opened")
        return 0
    if config.get("place") == "floating":
        try:
            answer = json.loads(result.stdout)
            pane = answer.get("data", answer)["id"]
        except (json.JSONDecodeError, KeyError, AttributeError):
            return 0
        subprocess.run([ROZI, "pane", "set", "--target", str(pane), "--floating", "true"],
                       stdout=subprocess.DEVNULL, check=False)
    return 0


def watch() -> int:
    publisher = subprocess.Popen(
        [ROZI, "menu", "publish", "--menu", "agents"], stdin=subprocess.PIPE, text=True
    )
    assert publisher.stdin is not None
    config, published = settings(), None
    while publisher.poll() is None:
        if (current := rows(config)) != published:
            try:
                publisher.stdin.write(json.dumps({"rows": current}) + "\n")
                publisher.stdin.flush()
            except OSError:
                break
            published = current
        time.sleep(POLL_SECONDS)
    return 0


def main(argv: list[str]) -> int:
    if os.environ.get("ROZI_EXTENSION") != "agent-launcher":
        print("agent-launcher must be started by Rozi", file=sys.stderr)
        return 2
    actions = {"watch": watch, "open": open_agent}
    if len(argv) != 1 or argv[0] not in actions:
        print("usage: launcher.py watch|open", file=sys.stderr)
        return 2
    return actions[argv[0]]()


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
