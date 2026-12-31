# File tools extension

Right-click a row in the **Files** or **Git** tab. Each command runs on the active session's host,
locally or over SSH, and reads the selected path from `ROZI_FILE`.

| Tab | Command | Result |
| --- | --- | --- |
| Files | **Rename…** | Edit the current name in place. Checks for existing names, including dangling links. |
| Files | **New folder…** | Create a folder inside the selected directory or beside the selected file. |
| Git | **Stage** | Stage just the selected path, including an untracked file or a deletion. |

Enter a single name or press `Esc` to cancel. Renaming a symbolic link moves the link itself.
**New folder…** creates a sibling even when the link points to a directory.

## Requirements

- rozi with extension API 1 and the `file-context-menus` capability on the client
- rozi with `remote-extension-runtime` and `extension-state-dir` on the client and session host
- Python 3.10 or newer as `python3` on the session host, plus Git for **Stage**

## Install

From `examples/extensions` in a rozi pane, run

```sh
rozi extensions check ./file-tools
rozi extensions install --link ./file-tools
rozi run-action reload-extensions
```

The commands need a tree selection, so they stay out of the command palette.

## Test

From the `file-tools` directory, run

```sh
python3 -m unittest discover -s tests
```

The tests use a stub prompt and a temporary Git repository. They never start rozi.
