"""Focused decoder and boundary tests for session-responsiveness.py."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location(
    "session_responsiveness", Path(__file__).with_name("session-responsiveness.py")
)
suite = importlib.util.module_from_spec(spec)
spec.loader.exec_module(suite)


class DecoderAndBoundaryTests(unittest.TestCase):
    def test_host_stream_tracker_decodes_split_escapes_and_sync_frame_end(self):
        tracker = suite.HostStreamTracker()
        tok = suite.probe_token(0, "a")
        mark = tracker.mark()
        chunks = [
            (100, b"\x1b[?20"),
            (200, b"26h\x1b[2;1H\x1b[38;2;1;2;3m" + tok[:3].encode()),
            (300, tok[3:].encode() + b"\x1b]2;title\x07"),
            (400, b"\x1b[?2026"),
            (500, b"l"),
        ]
        for ts, data in chunks:
            tracker.feed(ts, data)
        self.assertEqual(tracker.wait_token(tok, mark, timeout=0.05), (300, 500))
        self.assertEqual(tracker.sync_frames, 1)

    def test_unterminated_sync_frame_does_not_count_as_visible(self):
        tracker = suite.HostStreamTracker()
        tok = suite.probe_token(0, "a")
        tracker.feed(100, b"\x1b[?2026h" + tok.encode())
        self.assertEqual(tracker.wait_token(tok, 0, timeout=0.04), (None, None))
        tracker.feed(250, b"\x1b[?2026l")
        self.assertEqual(tracker.wait_token(tok, 0, timeout=0.05), (100, 250))

    def test_bounded_stream_prunes_flood_and_still_matches_new_token(self):
        tracker = suite.HostStreamTracker(max_chars=256, keep_chars=128)
        for i in range(20):
            tracker.feed(i * 10, b"x" * 64)
        self.assertLessEqual(len(tracker._buf), 256)
        tok = suite.probe_token(2, "z")
        mark = tracker.mark()
        tracker.feed(999, tok.encode())
        self.assertEqual(tracker.wait_token(tok, mark, timeout=0.05), (999, None))

    def test_extract_logical_history_reconstructs_wrapped_rows(self):
        raw = (
            "HR0:00000 payload-0000 012345\n"
            "6789abcdef\n"
            "HR0:00001 payload-1eef 0123456789abcdef\n"
            "READY_HIST:R0:2\n"
        )
        self.assertEqual(
            suite.extract_logical_history(raw, "R0"),
            ["HR0:00000 payload-0000 0123456789abcdef", "HR0:00001 payload-1eef 0123456789abcdef"],
        )

    def test_ppm_decoder_handles_comments_and_flip_classification(self):
        green = b"P6\n# grim crop\n2 1\n255\n" + bytes([16, 208, 32, 16, 208, 32])
        magenta = b"P6 1 1 255\n" + bytes([208, 16, 208])
        self.assertEqual(suite.classify_flip_color(suite.ppm_mean_rgb(green)), "green")
        self.assertEqual(suite.classify_flip_color(suite.ppm_mean_rgb(magenta)), "magenta")
        self.assertEqual(suite.classify_flip_color((40, 40, 40)), "other")

    def test_paste_watchdog_only_releases_on_a_stalled_probe_and_never_resends(self):
        for stalled in (True, False):
            with self.subTest(stalled=stalled), tempfile.TemporaryDirectory() as home:
                lab = mock.Mock(root=Path(home), server_pid=None)
                release = lab.root / "raw.release"
                client = mock.Mock(pid=None)
                responses = [(1, 1)] * 3
                if stalled:
                    responses.insert(1, (None, None))
                client.tracker.wait_token.side_effect = responses
                with mock.patch.object(suite.time, "sleep"):
                    suite.sample_probes(client, lab, 3, release_reader=release)
                self.assertEqual(stalled, release.exists())
                self.assertEqual(client.write.call_count, 3)
                if stalled:
                    waits = client.tracker.wait_token.call_args_list
                    self.assertEqual(waits[1].args, waits[2].args)

    def test_lab_close_retains_root_when_sessions_kill_fails(self):
        lab = suite.Lab("/bin/true")
        (lab.rt / "session-resp.sock").touch()
        fake = mock.Mock(returncode=1, stdout="", stderr="hung server")
        try:
            with mock.patch.object(suite.subprocess, "run", return_value=fake):
                with self.assertRaises(RuntimeError):
                    lab.close()
            self.assertTrue(lab.root.exists())
        finally:
            suite.shutil.rmtree(lab.root, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
