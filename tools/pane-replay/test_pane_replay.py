"""Checks that a lossy or empty replay cannot pass as a reproduced one."""
import copy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import pane_replay as replay


def complete_state():
    rows = [replay.row(number) for number in range(replay.ROWS_PER_PHASE * 2)]
    busy = {"size": list(replay.BUSY_SIZES[-1]), "screen": [],
            "cursor": {"x": 6 + len(replay.MARKER) + 1, "y": 4},
            # A row that wrapped inside its digits must not count as a numbered row.
            "scrollback": rows[:6] + ["0123456789"] + rows[6:]}
    return {"busy/server": busy, "busy/client": copy.deepcopy(busy)}


class ReplayTests(unittest.TestCase):
    def test_desktop_must_support_the_requested_engine(self):
        with tempfile.TemporaryDirectory() as tmp:
            cli, desktop = Path(tmp) / "rozi", Path(tmp) / "rozi-desktop"
            for binary, engines in ((cli, "alacritty,native"), (desktop, "native")):
                binary.write_text(f'#!/bin/sh\ntest "$1" = --version || exit 1\n'
                                  f'echo terminal_engines={engines}\n')
                binary.chmod(0o700)
            result = subprocess.run(
                [sys.executable, replay.__file__, cli, "--clients", "pty,desktop",
                 "--desktop", desktop, "--engine", "alacritty"],
                capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn("rozi-desktop", result.stderr)
            self.assertIn("alacritty", result.stderr)

    def test_lost_history_or_cursor_fails_on_either_side(self):
        self.assertEqual(replay.check_complete(complete_state()), [])
        for side in ("busy/server", "busy/client"):
            for key, value in (("scrollback", []), ("cursor", None), ("size", [72, 24])):
                with self.subTest(side=side, key=key):
                    state = complete_state()
                    state[side][key] = value
                    problems = replay.check_complete(state)
                    self.assertEqual(len(problems), 1, problems)
                    self.assertIn(side, problems[0])
            state = complete_state()
            del state[side]["scrollback"][100]
            self.assertIn("rows missing [99]", replay.check_complete(state)[0])

    def test_each_captured_field_is_compared(self):
        before = {"size": [45, 18], "cursor": {"x": 1}, "screen": [["a"]], "scrollback": ["a"]}
        self.assertEqual(replay.differences(before, copy.deepcopy(before), ("one", "two")), [])
        for key, value in (("size", [45, 19]), ("cursor", {"x": 2}), ("screen", [["b"]]),
                           ("scrollback", ["a", "b"])):
            with self.subTest(key=key):
                changed = replay.differences(before, {**before, key: value}, ("one", "two"))
                self.assertIn(f"--- one {key}", changed)


if __name__ == "__main__":
    unittest.main()
