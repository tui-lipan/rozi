import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "bin" / "file_tools.py"


class FileToolsTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(("ROZI_", "GIT_"))}
        self.env.update(HOME=str(self.root), GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        # Use Python as ROZI_BIN so the stub works without a shell on every platform.
        self.env.update(ROZI_BIN=sys.executable, PYTHONUTF8="1")
        (self.root / "prompt").write_text(
            "import json, os, sys\n"
            "with open('args', 'w') as f: json.dump(sys.argv[1:], f)\n"
            "print(json.loads(os.environ['ANSWER']))\n"
            "sys.exit(int(os.environ['STATUS']))\n"
        )
        (self.root / "notify").write_text(
            "import json, sys\n"
            "with open('notifications', 'a') as f: print(json.dumps(sys.argv[1:]), file=f)\n"
        )

    def invoke(self, command, path, target="file", answer="", status=0, fail=False):
        notifications = self.root / "notifications"
        notifications.write_text("")
        result = subprocess.run(
            [sys.executable, SCRIPT, command],
            cwd=self.root,
            timeout=10,
            env=dict(
                self.env, ROZI_FILE=str(path), ROZI_MENU_TARGET=target,
                ANSWER=json.dumps(answer), STATUS=str(status),
            ),
            capture_output=True,
            encoding="utf-8",
        )
        self.assertEqual(result.stdout, "")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")
        calls = notifications.read_text().splitlines()
        self.assertEqual(len(calls), int(fail), calls)
        if fail:
            args = json.loads(calls[0])
            title = {"rename": "Rename", "new-folder": "New folder", "stage": "Stage"}[command]
            self.assertEqual(args[:-1], ["--title", title, "--level", "error", "--"])
            self.assertTrue(args[-1])
            return args[-1]

    def test_rename_preserves_spelling_and_prefills_the_basename(self):
        path = self.root / "-old name"
        path.write_text("contents")
        name = "  Grüße .txt"
        self.invoke("rename", path, answer=name)
        self.assertEqual(
            json.loads((self.root / "args").read_text()),
            ["--title", "Rename", "--value", path.name],
        )
        self.assertEqual((self.root / name).read_text(), "contents")
        self.assertFalse(path.exists())

    def test_case_only_directory_rename(self):
        folder = self.root / "docs"
        folder.mkdir()
        self.invoke("rename", folder, "directory", "Docs")
        self.assertIn("Docs", os.listdir(self.root))

    def test_new_folder_placement(self):
        folder = self.root / "docs"
        folder.mkdir()
        self.invoke("new-folder", folder, "directory", "nested")
        self.assertTrue((folder / "nested").is_dir())
        file = folder / "note"
        file.touch()
        self.invoke("new-folder", file, answer="-beside")
        self.assertTrue((folder / "-beside").is_dir())
        self.invoke("new-folder", file, answer="-beside", fail=True)

    def test_rename_never_replaces_an_existing_entry(self):
        source = self.root / "source"
        source.write_text("mine")
        dest = self.root / "taken"
        dest.write_text("theirs")
        message = self.invoke("rename", source, answer=dest.name, fail=True)
        self.assertIn("already exists", message)
        self.assertEqual(source.read_text(), "mine")
        self.assertEqual(dest.read_text(), "theirs")
        first, second = self.root / "first", self.root / "second"
        first.mkdir()
        second.mkdir()
        self.invoke("rename", first, "directory", second.name, fail=True)
        self.assertTrue(first.exists() and second.exists())

    def test_failed_notification_preserves_the_original_error(self):
        (self.root / "notify").write_text("import sys\nsys.exit('unavailable')\n")
        result = subprocess.run(
            [sys.executable, SCRIPT, "stage"], cwd=self.root, timeout=10,
            env=dict(self.env, ROZI_FILE=str(self.root), ROZI_MENU_TARGET="git-file"),
            capture_output=True, text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stderr, "Stage: Refusing to stage an entire directory\n")

    def test_symlink_to_directory_and_dangling_destination(self):
        target = self.root / "target"
        target.mkdir()
        link = self.root / "link"
        try:
            link.symlink_to(target, target_is_directory=True)
        except OSError as error:
            self.skipTest(str(error))
        self.invoke("new-folder", link, "directory", "beside")
        self.assertTrue((self.root / "beside").is_dir())
        self.assertFalse((target / "beside").exists())
        dangling = self.root / "dangling"
        dangling.symlink_to(self.root / "absent")
        self.invoke("rename", link, "directory", dangling.name, fail=True)
        self.assertTrue(dangling.is_symlink())
        self.invoke("rename", link, "directory", "moved")
        moved = self.root / "moved"
        self.assertTrue(moved.is_symlink() and moved.samefile(target))

    def test_bad_names_cancel_and_prompt_failure_leave_the_row_alone(self):
        path = self.root / "file"
        path.touch()
        for name in ("", ".", "..", "a/b", "a\\b", "a\0b"):
            with self.subTest(name=name):
                self.invoke("rename", path, answer=name, fail=True)
        self.invoke("rename", path, answer="unused", status=1)
        self.invoke("rename", path, answer="unused", status=2, fail=True)
        self.assertTrue(path.exists())
        self.invoke("new-folder", "", answer="unused", fail=True)
        self.assertFalse((self.root / "unused").exists())

    @unittest.skipUnless(shutil.which("git"), "Git is not installed")
    def test_stage_only_the_selected_untracked_and_deleted_paths(self):
        def git(*args):
            return subprocess.check_output(
                ["git", *args], cwd=self.root, env=self.env, timeout=10, text=True
            )

        git("init", "-q")
        deleted = self.root / "gone" / "old"
        deleted.parent.mkdir()
        deleted.touch()
        git("add", "gone")
        git("-c", "user.name=Tests", "-c", "user.email=t@example.org", "commit", "-qm", "base")
        deleted.unlink()
        deleted.parent.rmdir()
        self.invoke("stage", deleted, "git-file")
        self.assertEqual(git("diff", "--cached", "--name-status"), "D\tgone/old\n")

        (self.root / "other.rs").touch()
        (self.root / "x").touch()
        names = ["-new file"]
        if os.name != "nt":
            names.extend(["*.rs", ":(top)x"])
        for name in names:
            path = self.root / name
            path.touch()
            self.invoke("stage", path, "git-file")
        self.assertEqual(git("ls-files").splitlines(), sorted(names))
        self.invoke("stage", self.root / "missing", "git-file", fail=True)
        self.invoke("stage", self.root, "git-file", fail=True)


if __name__ == "__main__":
    unittest.main()
