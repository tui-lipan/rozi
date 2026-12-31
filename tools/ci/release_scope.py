"""Recognize version-only release PRs without trusting a branch name or PR title."""

import re
import subprocess
import sys
import tomllib


def git(*args: str) -> bytes:
    return subprocess.check_output(("git", *args))


def version_only(base: str, head: str) -> bool:
    """Allow just the two package bumps, their lock entries, notes and versioned wire copies."""
    packages = {
        "Cargo.toml": ("rozi",),
        "Cargo.lock": ("rozi",),
        "desktop/Cargo.toml": ("rozi-desktop",),
        "desktop/Cargo.lock": ("rozi", "rozi-desktop"),
    }
    paths = git("diff", "--name-only", "--no-renames", "-z", base, head).decode().split("\0")[:-1]
    if not packages.keys() <= set(paths):
        return False

    def version(ref: str) -> str:
        return tomllib.loads(git("show", f"{ref}:Cargo.toml").decode())["package"]["version"]

    old, new = version(base), version(head)
    if old == new or not re.fullmatch(r"\d+\.\d+\.\d+", new):
        return False
    if f"dev/release-notes/{new}.md" not in paths:
        return False
    for path in paths:
        if path in packages:
            # Compare the complete files, including dependency features and registry checksums.
            expected = git("show", f"{base}:{path}")
            for name in packages[path]:
                before = f'name = "{name}"\nversion = "{old}"'.encode()
                if expected.count(before) != 1:
                    return False
                expected = expected.replace(before, f'name = "{name}"\nversion = "{new}"'.encode())
            if git("show", f"{head}:{path}") != expected:
                return False
        elif path not in {f"dev/release-notes/{v}.md" for v in (old, new)} and not re.fullmatch(
            r"tests/fixtures/wire/\d+\.\d+\.\d+/.*\.json", path
        ):
            return False
    return True


if __name__ == "__main__":
    print("true" if version_only(*sys.argv[1:]) else "false")
