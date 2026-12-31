import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from tools.ci.release_scope import version_only


class ReleaseScopeTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(directory.name)
        self.git("init", "--quiet")
        for version in ("0.1.0", "0.1.1"):
            for prefix, name in (("", "rozi"), ("desktop/", "rozi-desktop")):
                manifest = Path(prefix + "Cargo.toml")
                manifest.parent.mkdir(exist_ok=True)
                entry = f'name = "{name}"\nversion = "{version}"\n'
                manifest.write_text("[package]\n" + entry)
                lock = "[[package]]\n" + entry
                if prefix:
                    lock += Path("Cargo.lock").read_text()
                Path(prefix + "Cargo.lock").write_text(lock)
            notes = Path(f"dev/release-notes/{version}.md")
            notes.parent.mkdir(parents=True, exist_ok=True)
            notes.write_text("## Added\n")
            wire = Path(f"tests/fixtures/wire/{version}/manifest.json")
            wire.parent.mkdir(parents=True)
            wire.write_text('{"generation": 52}')
            self.commit()

    def git(self, *args):
        subprocess.run(("git", "-c", "user.name=t", "-c", "user.email=t@example.com",
                        "-c", "commit.gpgsign=false", *args), check=True)

    def commit(self):
        self.git("add", ".")
        self.git("commit", "-qm", "prepare")

    def test_release_metadata_can_skip_preview(self):
        self.assertTrue(version_only("HEAD^", "HEAD"))

    def test_build_inputs_still_trigger_preview(self):
        self.git("tag", "metadata")
        edits = {
            "desktop/Cargo.lock": '[[package]]\nname = "extra"\nversion = "1.0.0"\n',
            "Cargo.toml": '[features]\nextra = []\n',
            "build.rs": "fn main() {}\n",
            "desktop/src/main.rs": "fn main() {}\n",
        }
        for path, change in edits.items():
            with self.subTest(path=path):
                self.git("checkout", "-q", "--detach", "metadata")
                file = Path(path)
                file.parent.mkdir(parents=True, exist_ok=True)
                with file.open("a") as output:
                    output.write(change)
                self.commit()
                self.assertFalse(version_only("HEAD~2", "HEAD"))
