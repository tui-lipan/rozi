# Agent launcher extension

Adds **Open agent pane** to the right-click menu of a pane and of an empty workspace. The submenu
lists the coding agents installed on the host of the session on screen; choosing one opens it beside
the clicked pane, in that pane's directory.

This extension uses the Python standard library and the public `rozi` CLI.

## Requirements

- rozi with the `context-menus` and `remote-extension-runtime` capabilities, on the client and every
  host it runs on
- Python 3.10 or newer available as `python3` on each host

## Install

```sh
rozi extensions check ./agent-launcher
rozi extensions install --link ./agent-launcher
rozi run-action reload-extensions
```

## Settings

```toml
[extensions.agent-launcher]
agents = ["claude", "codex"]             # which agents, in this order; empty lists all installed
args = ["claude=--model opus"]           # arguments for an agent
custom = ["Local model=ollama run qwen"] # extra entries, always listed: "Label=command line"
place = "floating"                       # or "tiled"
```

An agent is found on the host's `PATH` and in common install directories such as `~/.local/bin`.
List one installed elsewhere, such as through nvm, with `custom`.

## How it works

- The `agents` menu is a stream menu: its rows come from `rozi menu publish`.
- The `watch` service uses `placement = "each-host"`, so each host publishes its own agents. rozi
  shows only those of the session on screen.
- The `open` command uses `placement = "active-session"`. It reads the chosen row from
  `ROZI_MENU_ENTRY` and the clicked pane from `ROZI_SOURCE_PANE`, finds the program again on that
  host, and runs `rozi split`.

## Test

```sh
python3 -m unittest discover -s tests
```

Installed extensions are trusted local executable code: they run with your permissions and are
not sandboxed.
