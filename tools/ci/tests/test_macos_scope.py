import unittest

from tools.ci.macos_scope import macos_reasons


def reasons(*paths, contents=None):
    contents = contents or {}
    return macos_reasons(paths, lambda path: contents.get(path, ""))


class MacosScopeTests(unittest.TestCase):
    def test_ui_docs_and_headless_suites_skip_macos(self):
        self.assertEqual(
            reasons(
                "README.md",
                "docs/guide.md",
                "src/view/overlays/settings.rs",
                "src/ops/minimize.rs",
                "tests/suites/ui_chrome/minimize_tray.rs",
            ),
            [],
        )

    def test_platform_process_and_build_changes_need_macos(self):
        for path in (
            "src/platform/pty.rs",
            "src/session/server.rs",
            "src/ops/self_update.rs",
            "src/ops/session/attach.rs",
            "src/update/session/mod.rs",
            "src/main.rs",
            "desktop/src/main.rs",
            "tests/session_suite.rs",
            "Cargo.lock",
            ".github/workflows/ci.yml",
            "assets/logo-macos.png",
        ):
            with self.subTest(path=path):
                self.assertTrue(reasons(path))

    def test_platform_code_in_a_neutral_area_needs_macos(self):
        # Each string stands for the changed hunks of the file, context included.
        for code in (
            '#[cfg(target_os = "macos")]\nfn x() {}\n',
            '#[cfg(not(target_os = "linux"))]\nfn x() {}\n',
            "#[cfg(unix)]\nfn x() {}\n",
            '#[cfg(all(target_vendor = "apple", feature = "a"))]\nfn x() {}\n',
        ):
            with self.subTest(code=code):
                found = reasons("src/view/a.rs", contents={"src/view/a.rs": code})
                self.assertEqual(found, ["src/view/a.rs changes platform-specific code"])
        plain = {"src/view/a.rs": '#[cfg(windows)]\nfn x() {}\n'}
        self.assertEqual(reasons("src/view/a.rs", contents=plain), [])


if __name__ == "__main__":
    unittest.main()
