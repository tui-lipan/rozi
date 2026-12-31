#!/usr/bin/env python3
"""Right-click commands for the Files and Git trees."""

import os
from pathlib import Path
import subprocess
import sys

ROZI = os.environ.get("ROZI_BIN", "rozi")


def prompt(title: str, current: str | None = None) -> str | None:
    args = [ROZI, "prompt", "--title", title]
    if current is not None:
        args.extend(["--value", current])
    result = subprocess.run(args, capture_output=True, encoding="utf-8")
    if result.returncode == 1 and not result.stderr:
        return None
    if result.returncode:
        raise ValueError(result.stderr.strip() or "rozi prompt failed")

    name = result.stdout.removesuffix("\n")
    if name in ("", ".", "..") or any(c in name for c in "/\\\0"):
        raise ValueError("Enter a single file or folder name")
    if os.name == "nt" and (":" in name or name.endswith((" ", "."))):
        raise ValueError("Invalid Windows name")
    return name


def rename(path: Path, name: str) -> None:
    if name == path.name:
        return
    dest = path.with_name(name)
    if os.path.lexists(dest) and not (
        name.casefold() == path.name.casefold()
        and os.path.samestat(path.lstat(), dest.lstat())
    ):
        raise ValueError(f"{name!r} already exists")
    # On Unix, rename can overwrite an entry created after the check.
    path.rename(dest)


def stage(path: Path) -> None:
    if not path.is_symlink() and path.is_dir():
        raise ValueError("Refusing to stage an entire directory")
    # Keep the pane's cwd. Even the parent of a deleted file may be gone.
    result = subprocess.run(
        ["git", "--literal-pathspecs", "add", "--", path],
        env={k: v for k, v in os.environ.items() if k != "ROZI_EXTENSION_CREDENTIAL"},
        capture_output=True, encoding="utf-8", errors="replace",
    )
    if result.returncode:
        raise ValueError(result.stderr.strip() or "git add failed")


def main(command: str) -> None:
    path = Path(os.environ.get("ROZI_FILE", ""))
    target = os.environ.get("ROZI_MENU_TARGET")
    if not path.is_absolute() or not path.name or path.name == "..":
        raise ValueError("Select a file or directory in rozi")
    if command == "stage" and target == "git-file":
        stage(path)
    elif command == "rename" and target in ("file", "directory"):
        name = prompt("Rename", path.name)
        if name is not None:
            rename(path, name)
    elif command == "new-folder" and target in ("file", "directory"):
        name = prompt("New folder")
        if name is not None:
            inside = target == "directory" and not path.is_symlink()
            parent = path if inside else path.parent
            (parent / name).mkdir()
    else:
        raise ValueError("Choose this command from the Files or Git tree")


if __name__ == "__main__":
    command = sys.argv[1] if len(sys.argv) == 2 else ""
    try:
        main(command)
    except (OSError, ValueError) as error:
        message = " ".join(str(error).splitlines())
        title = command.replace("-", " ").capitalize() or "File tools"
        try:
            subprocess.run(
                [ROZI, "notify", "--title", title, "--level", "error", "--", message],
                capture_output=True, check=True,
            )
        except (OSError, subprocess.CalledProcessError):
            sys.exit(f"{title}: {message}")
