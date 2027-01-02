"""Focused boundary and decoder tests for session-responsiveness.py."""
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "session_responsiveness", Path(__file__).with_name("session-responsiveness.py"))
suite = importlib.util.module_from_spec(spec)
spec.loader.exec_module(suite)


class DecoderAndBoundaryTests(unittest.TestCase):
    def test_host_stream_tracker_decodes_split_escapes_and_sync_frame_end(self):
        tracker = suite.HostStreamTracker()
        tok = suite.probe_token(0, "a")
        mark = tracker.mark()
        # Split ?2026h, SGR, token, OSC title, and ?2026l across arbitrary read boundaries.
        chunks = [
            (100, b"\x1b[?20"),
            (200, b"26h\x1b[2;1H\x1b[38;2;1;2;3m" + tok[:3].encode()),
            (300, tok[3:].encode() + b"\x1b]2;title\x07"),
            (400, b"\x1b[?2026"),
            (500, b"l"),
        ]
        for ts, data in chunks:
            tracker.feed(ts, data)
        bytes_ns, sync_ns = tracker.wait_token(tok, mark, timeout=0.1)
        self.assertEqual((bytes_ns, sync_ns), (300, 500))
        self.assertEqual(tracker.sync_frames, 1)

    def test_host_stream_tracker_handles_unsynced_token_without_blocking(self):
        tracker = suite.HostStreamTracker()
        tok = suite.probe_token(1, "b")
        tracker.feed(777, f"\x1b[2;1H{tok}".encode())
        self.assertEqual(tracker.wait_token(tok, 0, timeout=0.1), (777, None))

    def test_consecutive_probe_tokens_differ_at_every_cell(self):
        for seq in range(20):
            a = suite.probe_token(seq, "x")
            b = suite.probe_token(seq + 1, "x")
            self.assertEqual(len(a), 8)
            self.assertTrue(all(x != y for x, y in zip(a, b)))

    def test_ppm_decoder_handles_comments_and_flip_classification(self):
        green = b"P6\n# grim crop\n2 1\n255\n" + bytes([16, 208, 32, 16, 208, 32])
        magenta = b"P6 1 1 255\n" + bytes([208, 16, 208])
        self.assertEqual(suite.classify_flip_color(suite.ppm_mean_rgb(green)), "green")
        self.assertEqual(suite.classify_flip_color(suite.ppm_mean_rgb(magenta)), "magenta")
        self.assertEqual(suite.classify_flip_color((40, 40, 40)), "other")

    def test_runtime_dir_is_always_first_argument(self):
        cmd = suite.rozi_cmd("/bin/rozi", "/tmp/rt", "sessions", "attach", "resp")
        self.assertEqual(cmd[:3], ["/bin/rozi", "--runtime-dir", "/tmp/rt"])


if __name__ == "__main__":
    unittest.main()
