"""Tests for the agent-launcher extension.

Run from the extension directory:

    python -m unittest discover -s tests
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "bin"))

import launcher  # noqa: E402

INSTALLED = {"claude": "/opt/claude", "codex": "/opt/codex", "cursor": "/usr/bin/cursor"}


class LauncherTest(unittest.TestCase):
    def setUp(self) -> None:
        patch = mock.patch.object(
            launcher.shutil, "which", side_effect=lambda name, path=None: INSTALLED.get(name)
        )
        patch.start()
        self.addCleanup(patch.stop)

    def test_lists_installed_agents_and_not_the_cursor_editor(self) -> None:
        self.assertEqual([row["id"] for row in launcher.rows({})], ["claude", "codex"])

    def test_settings_choose_order_and_add_custom_entries(self) -> None:
        config = {"agents": ["codex", "claude", "nope"], "custom": ["Review=make a=b", "broken"]}
        self.assertEqual(
            [(row["id"], row["label"]) for row in launcher.rows(config)],
            [("codex", "Codex"), ("claude", "Claude Code"), ("custom:0", "Review")],
        )
        self.assertEqual(launcher.split_command("custom:0", config, "")[-2:], ["--", "make a=b"])

    def test_opens_beside_the_clicked_pane_with_its_arguments(self) -> None:
        command = launcher.split_command("claude", {"args": ["claude=--model 'a b'"]}, "7")
        self.assertIn("--target", command)
        self.assertEqual(command[command.index("--target") + 1], "7")
        self.assertEqual(command[-4:], ["--argv", "/opt/claude", "--model", "a b"])
        self.assertNotIn("--target", launcher.split_command("claude", {}, ""))

    def test_an_entry_that_names_no_known_agent_runs_nothing(self) -> None:
        for entry in ("", "gemini", "/bin/sh", "custom:0", "--argv"):
            self.assertIsNone(launcher.split_command(entry, {}, "7"), entry)


if __name__ == "__main__":
    unittest.main()
