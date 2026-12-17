#!/usr/bin/env python3
"""Decide whether a pull request needs the macOS CI legs.

GitHub's hosted macOS runners are scarce: a macOS job often waits, and at times GitHub cancels it
after failing to assign any runner. Pull requests that change only platform-neutral code skip
macOS. Everything else, every push to master and every manual run keep it, and the `macos` label
forces it on a pull request.

The rule is conservative. A pull request runs macOS unless every changed file lies in a known
platform-neutral area and no changed Rust hunk in it touches platform-specific code.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from typing import Callable, Iterable

# Areas whose behavior does not differ between Linux and macOS. Anything not listed needs macOS.
NEUTRAL_PREFIXES = (
    ".agents/",
    ".opencode/",
    "benches/",
    "dev/",
    "docs/",
    "examples/",
    "integrations/",
    "schemas/",
    "services/",
    "tools/bench/",
    "tools/conformance/",
    "tools/docs-captures/",
    "tools/release/tests/",
    "tools/ui-sketches/",
    # Rendering, state and UI operations. Platform calls go through `src/platform/`.
    "src/agent_detection/",
    "src/cli/args/",
    "src/cli/help.rs",
    "src/commands/",
    "src/config/",
    "src/input/",
    "src/layout/",
    "src/ops/",
    "src/scratchpad/",
    "src/state/",
    "src/update/",
    "src/view/",
    "src/actions.rs",
    "src/api_schema.rs",
    "src/msg.rs",
    # Headless UI suites, which spawn no PTY.
    "tests/api_schema_cli.rs",
    "tests/fixtures/",
    "tests/keybinding_edit_smoke.rs",
    "tests/keybinding_scheme_smoke.rs",
    "tests/sidebar_suite.rs",
    "tests/suites/sidebar/",
    "tests/suites/ui_chrome/",
    "tests/ui_chrome_suite.rs",
)
# Process, session, IPC, update and capture code inside the neutral areas above.
PLATFORM_EXCEPTIONS = (
    "src/ops/attached_control.rs",
    "src/ops/control_listener.rs",
    "src/ops/extension_workers.rs",
    "src/ops/recording.rs",
    "src/ops/relaunch",
    "src/ops/screenshot.rs",
    "src/ops/self_update.rs",
    "src/ops/services.rs",
    "src/ops/session/",
    "src/ops/sound.rs",
    "src/ops/ui_recording.rs",
    "src/ops/update_check.rs",
    "src/update/attach.rs",
    "src/update/services.rs",
    "src/update/session/",
)
# Root-level prose, such as README.md or AGENTS.md.
NEUTRAL_ROOT_SUFFIXES = (".md",)
# Code that compiles differently per platform. Plain "unix" also matches comments: a false match
# only costs a macOS run.
PLATFORM_CODE_RE = re.compile(
    r"\bunix\b|target_os\s*=\s*\"(?:macos|ios|linux)\"|target_vendor\s*=\s*\"apple\""
)


def is_neutral_path(path: str) -> bool:
    if "/" not in path and path.endswith(NEUTRAL_ROOT_SUFFIXES):
        return True
    return path.startswith(NEUTRAL_PREFIXES) and not path.startswith(PLATFORM_EXCEPTIONS)


def macos_reasons(paths: Iterable[str], hunks: Callable[[str], str]) -> list[str]:
    """Why these changes need macOS; empty when they do not.

    `hunks` returns a file's changed lines with some context, so a change next to a `cfg` gate
    counts, and an unrelated gate elsewhere in a large file does not.
    """
    reasons = []
    for path in paths:
        if not is_neutral_path(path):
            reasons.append(f"{path} is outside the platform-neutral areas")
        elif path.endswith(".rs") and PLATFORM_CODE_RE.search(hunks(path)):
            reasons.append(f"{path} changes platform-specific code")
    return reasons


def git(*arguments: str) -> str:
    return subprocess.run(
        ("git", *arguments), check=True, capture_output=True, text=True
    ).stdout


# Lines of context around each change. A `cfg` attribute usually sits a few lines above the code
# it gates; a gated block longer than this is in `src/platform/` or carries its own exception.
CONTEXT_LINES = 8


def diff_hunks(base: str, head: str) -> Callable[[str], str]:
    def hunks(path: str) -> str:
        return git("diff", f"-U{CONTEXT_LINES}", "--no-renames", base, head, "--", path)

    return hunks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True, help="the commit the change applies to")
    parser.add_argument("--head", required=True, help="the commit with the change")
    arguments = parser.parse_args()
    paths = [
        path
        for path in git("diff", "--name-only", "--no-renames", arguments.base, arguments.head)
        .splitlines()
        if path
    ]
    reasons = macos_reasons(paths, diff_hunks(arguments.base, arguments.head))
    for reason in reasons[:20]:
        print(f"needs macOS: {reason}", file=sys.stderr)
    if not reasons:
        print(f"all {len(paths)} changed files are platform-neutral", file=sys.stderr)
    print("true" if reasons else "false")
    return 0


if __name__ == "__main__":
    sys.exit(main())
