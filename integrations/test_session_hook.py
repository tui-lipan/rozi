import json
from pathlib import Path
import runpy
import tempfile
import unittest


final_reply = runpy.run_path(str(Path(__file__).with_name("session-hook.py")))["final_reply"]


class StopHook(unittest.TestCase):
    def test_only_taken_prompts_in_this_turn_count(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "turn.jsonl"
            records = [
                {"type": "user", "message": {"content": "Request rq_111111:\n\nearlier turn"}},
                {"type": "user", "message": {"content": "Request rq_222222, following rq_111111:\n\nstart"}},
                {"type": "queue-operation", "content": "Message (no reply needed) rq_333333"},
                {"type": "user", "message": {"content": [{"type": "tool_result", "content": "Request rq_444444:"}]}},
                {"type": "attachment", "attachment": {"type": "queued_command",
                    "prompt": "2 messages (no reply needed) rq_555555 rq_777777\n\nmention rq_666666"}},
            ]
            path.write_text("\n".join(map(json.dumps, records)))
            stop = {"hook_event_name": "Stop", "last_assistant_message": "done", "transcript_path": str(path)}
            self.assertEqual(json.loads(final_reply(stop, "claude"))["read_requests"], ["rq_555555", "rq_777777", "rq_222222"])
            path.write_text("{broken")
            self.assertEqual(final_reply(stop, "claude"), final_reply(stop, "codex"))
            self.assertEqual(json.loads(final_reply(stop, "claude"))["text"], "done")
