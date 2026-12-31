import argparse
import contextlib
import io
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from tools.release.release_notes import (
    SUMMARY_MAX_CHARS,
    Commit,
    ReleaseNotesError,
    check_pull_request,
    check_release,
    commit_summary,
    exclusion_reason,
    is_breaking,
    pull_request_url,
    release_body,
    requires_note,
    select_earlier_releases,
    select_previous_release,
    split_skips,
    validate_coverage,
    validate_notes,
    write_input,
)


class PreviousReleaseTests(unittest.TestCase):
    def test_selects_latest_published_v_tag_other_than_target(self):
        releases = [
            {
                "id": 4,
                "tag_name": "v0.0.23",
                "draft": False,
                "prerelease": True,
                "published_at": "2026-09-20T12:00:00Z",
            },
            {
                "id": 3,
                "tag_name": "nightly",
                "draft": False,
                "prerelease": True,
                "published_at": "2026-09-20T11:00:00Z",
            },
            {
                "id": 2,
                "tag_name": "v0.0.22",
                "draft": False,
                "prerelease": False,
                "published_at": "2026-09-19T12:00:00Z",
            },
            {
                "id": 1,
                "tag_name": "v0.0.21",
                "draft": True,
                "prerelease": False,
                "published_at": "2026-09-18T12:00:00Z",
            },
        ]

        self.assertEqual(select_previous_release(releases, "v0.0.23"), "v0.0.22")


def published(tag, body="## Fixed\n\n- One.\n", **fields):
    return {"tag_name": tag, "body": body, "draft": False, "prerelease": False, **fields}


class EarlierReleasesTests(unittest.TestCase):
    def test_takes_the_newest_releases_before_the_target_by_version(self):
        releases = [
            published("v0.0.9"),
            published("v0.0.41"),
            published("v0.0.10"),
            published("v0.0.40"),
            published("v0.0.39"),
        ]
        self.assertEqual(
            [tag for tag, _ in select_earlier_releases(releases, "v0.0.41", 3)],
            ["v0.0.40", "v0.0.39", "v0.0.10"],
        )

    def test_skips_drafts_prereleases_other_tags_and_releases_without_sections(self):
        releases = [
            published("v0.0.40", draft=True),
            published("v0.0.39", prerelease=True),
            published("nightly"),
            published("v0.0.38-rc.1"),
            published("v0.0.37", "No user-facing changes since v0.0.36.\n"),
            published("v0.0.36", None),
            published("v0.0.35", "## Added\r\n\r\n- Two.\r\n"),
        ]
        self.assertEqual(
            select_earlier_releases(releases, "v0.0.41", 7),
            [("v0.0.35", "## Added\n\n- Two.\n")],
        )

    def test_refuses_a_target_that_is_not_a_release_tag(self):
        with self.assertRaises(ReleaseNotesError):
            select_earlier_releases([published("v0.0.40")], "nightly", 7)


class FilteringTests(unittest.TestCase):
    def test_filters_only_obvious_isolated_changes(self):
        self.assertEqual(
            exclusion_reason("ci: tune cache", [".github/workflows/ci.yml"]),
            "CI-only change",
        )
        self.assertEqual(
            exclusion_reason(
                "ci: write release notes from commit summaries",
                [".opencode/commands/changelog.md", "tools/release/release_notes.py"],
            ),
            "CI-only change",
        )
        self.assertEqual(
            exclusion_reason("test: add fixture", ["tests/fixtures/input.txt"]),
            "test-only change",
        )
        self.assertEqual(
            exclusion_reason("docs: explain sessions", ["docs/sessions.md"]),
            "documentation-only change",
        )
        self.assertEqual(
            exclusion_reason(
                "chore: release 0.0.23",
                ["Cargo.toml", "Cargo.lock", "docs/installation.md"],
            ),
            "release metadata only",
        )

    def test_keeps_changes_that_may_be_user_visible(self):
        self.assertIsNone(exclusion_reason("perf: reduce redraws", ["src/view/pane.rs"]))
        self.assertIsNone(
            exclusion_reason(
                "chore(deps): update renderer",
                ["Cargo.toml", "Cargo.lock"],
            )
        )
        self.assertIsNone(
            exclusion_reason(
                "test: cover reconnect",
                ["src/session/remote.rs"],
            )
        )


class SummaryTests(unittest.TestCase):
    def test_keeps_the_summary_section_and_drops_checklists(self):
        body = """\
## Summary

Remote sessions now reconnect after a dropped SSH link.

## Checklist

- [x] `cargo test` passes

Signed-off-by: Ada <ada@example.com>
"""
        self.assertEqual(
            commit_summary(body),
            "Remote sessions now reconnect after a dropped SSH link.",
        )

    def test_uses_the_preamble_when_there_is_no_summary_heading(self):
        body = """\
Live System theme updates refresh all 16 ANSI slots.

## Notes for reviewers

This uses one persistent parser.

---------
Co-authored-by: Ada <ada@example.com>
"""
        self.assertEqual(
            commit_summary(body),
            "Live System theme updates refresh all 16 ANSI slots.",
        )

    def test_strips_html_comments(self):
        body = """\
<!-- PR titles land in master's history -->

## Summary

Extension pickers open without a delay.
"""
        self.assertEqual(
            commit_summary(body),
            "Extension pickers open without a delay.",
        )


    def test_keeps_subsections_nested_under_the_summary(self):
        body = """\
## Summary

Text actions are bindable.

### Breaking changes

`FrameworkAction` is non-exhaustive. Add a wildcard arm.

## Checklist

- [x] tests pass
"""
        summary = commit_summary(body)
        self.assertIn("Text actions are bindable.", summary)
        self.assertIn("Add a wildcard arm.", summary)
        self.assertNotIn("tests pass", summary)

    def test_uses_every_release_section_when_there_is_no_summary_or_preamble(self):
        body = """\
## Problem

Keys took the type color.

## Changes

Keys now use the variable color.

## Testing

Replayed against fixtures.
"""
        summary = commit_summary(body)
        self.assertIn("Keys took the type color.", summary)
        self.assertIn("Keys now use the variable color.", summary)
        self.assertNotIn("fixtures", summary)

    def test_keeps_upgrade_guidance_outside_the_summary(self):
        body = """\
## Summary

Palettes gain slots.

## Migration

Set `tag` on struct literals.
"""
        self.assertIn("Set `tag` on struct literals.", commit_summary(body))

    def test_ignores_heading_like_lines_in_fenced_code(self):
        body = """\
## Summary

Run this:

```bash
# not a heading
cargo test
```

The tail of the summary.
"""
        summary = commit_summary(body)
        self.assertIn("cargo test", summary)
        self.assertIn("The tail of the summary.", summary)

    def test_truncation_keeps_breaking_changes(self):
        body = (
            "## Summary\n\n"
            + "\n".join("filler line" for _ in range(SUMMARY_MAX_CHARS))
            + "\n\n### Breaking changes\n\nAdd a wildcard arm.\n"
        )
        summary = commit_summary(body)
        self.assertLessEqual(len(summary), SUMMARY_MAX_CHARS + 2)
        self.assertIn("Add a wildcard arm.", summary)


class BreakingTests(unittest.TestCase):
    def test_reads_the_title_marker_and_the_section(self):
        self.assertTrue(is_breaking("fix(syntect)!: recolor (#1)", "## Summary\n\nText."))
        self.assertTrue(
            is_breaking("feat: add", "## Summary\n\nText.\n\n### Breaking changes\n\nMigrate.")
        )

    def test_ignores_prose_and_empty_or_negative_sections(self):
        self.assertFalse(is_breaking("fix: x", "There are no breaking API changes."))
        self.assertFalse(is_breaking("fix: x", "### Breaking changes\n\nNone."))
        self.assertFalse(is_breaking("fix: x", "### Breaking changes\n"))


SHA = "28a023847e5c594490e1a414ddce5146d57dd4f3"
COMMIT_LINK = f"([28a02384](https://github.com/o/r/commit/{SHA}))"


def range_commit(subject, paths=("src/lib.rs",), included=True, breaking=False, sha=SHA):
    return {
        "sha": sha,
        "subject": subject,
        "paths": list(paths),
        "included": included,
        "breaking": breaking,
    }


def notes_with(*sections):
    return "\n\n".join(f"## {name}\n- Entry. {link}" for name, link in sections) + "\n"


class CoverageTests(unittest.TestCase):
    LINK = "([#7](https://github.com/o/r/pull/7))"

    def test_requires_library_changes_of_user_facing_types(self):
        self.assertTrue(requires_note(range_commit("fix: x (#7)")))
        self.assertTrue(requires_note(range_commit("perf(a): x (#7)")))
        self.assertTrue(requires_note(range_commit("ci: x (#7)", breaking=True)))
        self.assertFalse(requires_note(range_commit("ci: x (#7)")))
        self.assertFalse(requires_note(range_commit("fix(tests): x (#7)")))
        self.assertFalse(requires_note(range_commit("fix: x (#7)", paths=("tests/a.rs",))))
        self.assertFalse(requires_note(range_commit("fix: x (#7)", included=False)))
        self.assertFalse(requires_note(range_commit("fix(deps): x (#7)", paths=("Cargo.lock",))))

    def test_accepts_notes_covering_the_range(self):
        validate_coverage(notes_with(("Fixed", self.LINK)), [range_commit("fix: x (#7)")], "o/r")
        validate_coverage(notes_with(("Added", COMMIT_LINK)), [range_commit("feat: x")], "o/r")

    def test_accepts_one_entry_for_several_candidates_on_wrapped_lines(self):
        notes = (
            "## Added\n- Entry.\n"
            "  ([#7](https://github.com/o/r/pull/7),\n"
            f"  [28a02384](https://github.com/o/r/commit/{SHA}))\n"
        )
        commits = [range_commit("feat: x (#7)", sha="a" * 40), range_commit("feat: y")]
        validate_coverage(notes, commits, "o/r")

    def test_rejects_a_dropped_change(self):
        for commit, name in (
            (range_commit("fix: x (#7)"), r"\[#7\]"),
            (range_commit("feat: x"), r"\[28a02384\]"),
        ):
            with self.assertRaisesRegex(ReleaseNotesError, name + r".* is missing"):
                validate_coverage(notes_with(("Fixed", "Other.")), [commit], "o/r")

    def test_rejects_a_breaking_change_outside_compatibility(self):
        commits = [range_commit("feat: x (#7)", breaking=True)]
        with self.assertRaisesRegex(ReleaseNotesError, "not in Compatibility"):
            validate_coverage(notes_with(("Fixed", self.LINK)), commits, "o/r")
        validate_coverage(notes_with(("Compatibility", self.LINK)), commits, "o/r")

    def test_lists_a_desktop_change_in_desktop(self):
        commits = [range_commit("feat(desktop): x (#7)")]
        with self.assertRaisesRegex(ReleaseNotesError, "not in Desktop"):
            validate_coverage(notes_with(("Added", self.LINK)), commits, "o/r")
        validate_coverage(notes_with(("Desktop", self.LINK)), commits, "o/r")
        # A desktop change that also reaches the terminal has an entry for each part.
        validate_coverage(notes_with(("Fixed", self.LINK), ("Desktop", self.LINK)), commits, "o/r")
        # Any other change may sit in Desktop when only rozi-desktop users see it.
        validate_coverage(notes_with(("Desktop", self.LINK)), [range_commit("feat: x (#7)")], "o/r")

    def test_a_breaking_desktop_change_needs_desktop_and_compatibility(self):
        commits = [range_commit("feat(desktop)!: x (#7)", breaking=True)]
        with self.assertRaisesRegex(ReleaseNotesError, "not in Compatibility"):
            validate_coverage(notes_with(("Desktop", self.LINK)), commits, "o/r")
        with self.assertRaisesRegex(ReleaseNotesError, "not in Desktop"):
            validate_coverage(notes_with(("Compatibility", self.LINK)), commits, "o/r")
        notes = notes_with(("Desktop", self.LINK), ("Compatibility", self.LINK))
        validate_coverage(notes, commits, "o/r")

    def test_rejects_links_that_are_not_a_candidates(self):
        candidates = [range_commit("fix: x (#7)"), range_commit("ci: y (#8)", included=False)]
        for link in (
            # What 0.2.2 published: a commit hash in a pull request URL.
            f"([#{SHA}](https://github.com/o/r/pull/{SHA}))",
            "([#8](https://github.com/o/r/pull/8))",
            "([#7](https://github.com/o/r/pull/8))",
            "([#7](https://example.com/o/r/pull/7))",
        ):
            notes = notes_with(("Fixed", self.LINK), ("Security", link))
            with self.assertRaisesRegex(ReleaseNotesError, "not the link of a candidate"):
                validate_coverage(notes, candidates, "o/r")

    def test_rejects_entries_without_links_at_their_end(self):
        commits = [range_commit("fix: x (#7)")]
        with self.assertRaisesRegex(ReleaseNotesError, "does not end with"):
            validate_coverage(notes_with(("Fixed", self.LINK), ("Security", "")), commits, "o/r")
        with self.assertRaisesRegex(ReleaseNotesError, "only at the end"):
            notes = notes_with(("Fixed", f"{self.LINK} More. {self.LINK}"))
            validate_coverage(notes, commits, "o/r")
        with self.assertRaisesRegex(ReleaseNotesError, "a URL outside"):
            notes = notes_with(("Fixed", f"See https://example.com. {self.LINK}"))
            validate_coverage(notes, commits, "o/r")

    def test_rejects_an_empty_release_when_a_change_needs_a_note(self):
        with self.assertRaisesRegex(ReleaseNotesError, "is missing"):
            validate_coverage(release_body("", "v0.0.1"), [range_commit("fix: x (#7)")], "o/r")

    def test_accepts_an_empty_release_of_tooling_changes(self):
        commits = [range_commit("ci: x (#7)"), range_commit("fix: y (#8)", paths=("dev/a.md",))]
        validate_coverage(release_body("", "v0.0.1"), commits, "o/r")


class SkipTests(unittest.TestCase):
    SKIP = ("28a02384", "a reason")

    def test_a_fix_pushed_to_master_needs_an_entry_or_a_reason(self):
        # 0.2.2 listed a repair of a build that was only ever broken between two commits.
        raw = "## Fixed\n- Entry.\n\n<!-- skip 28a02384: broken only inside the range -->\n"
        notes, skips = split_skips(raw)
        self.assertNotIn("skip", notes)
        self.assertEqual(skips, [("28a02384", "broken only inside the range")])
        fix = [range_commit("fix: pushed directly")]
        empty = release_body("", "v0.0.1")
        with self.assertRaisesRegex(ReleaseNotesError, "is missing"):
            validate_coverage(empty, fix, "o/r")
        validate_coverage(empty, fix, "o/r", skips)

    def test_other_required_candidates_cannot_be_skipped(self):
        for commit in (
            range_commit("fix: x (#7)"),
            range_commit("feat: x"),
            range_commit("fix: x", breaking=True),
        ):
            with self.assertRaisesRegex(ReleaseNotesError, "is missing"):
                validate_coverage(release_body("", "v0.0.1"), [commit], "o/r", [self.SKIP])

    def test_rejects_skips_that_do_not_name_one_omitted_eligible_candidate(self):
        fix = range_commit("fix: pushed directly")
        entry = notes_with(("Fixed", COMMIT_LINK))
        pr_entry = notes_with(("Fixed", "([#7](https://github.com/o/r/pull/7))"))
        empty = release_body("", "v0.0.1")
        for notes, commit, skips, problem in (
            (empty, fix, [self.SKIP, ("0123abcd", "x")], "does not name one commit"),
            (empty, fix, [self.SKIP, self.SKIP], "more than once"),
            (entry, fix, [self.SKIP], "has an entry"),
            (pr_entry, range_commit("fix: x (#7)"), [self.SKIP], "takes no skip line"),
            (empty, range_commit("ci: x", included=False), [self.SKIP], "takes no skip line"),
        ):
            with self.assertRaisesRegex(ReleaseNotesError, problem):
                validate_coverage(notes, [commit], "o/r", skips)


class InputTests(unittest.TestCase):
    def test_input_marks_the_entries_the_validator_requires(self):
        commits = [
            Commit("a", "fix(pane): x (#7)", "No behavior change.", ("src/a.rs",), True, None),
            Commit("b", "refactor: y", "", ("src/b.rs",), True, None),
            Commit("c", "feat(desktop)!: z (#9)", "", ("src/c.rs",), True, None, True),
        ]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory, "input.md")
            write_input(path, "o/r", "v1", "1", "v2", "2", commits)
            text = path.read_text(encoding="utf-8")
        self.assertEqual(text.count("Must appear: yes"), 2)
        self.assertEqual(text.count("Desktop: yes"), 1)
        self.assertIn("Link: [#7](https://github.com/o/r/pull/7)\n", text)
        checklist = text[text.index("## Checklist") :]
        self.assertIn("[#7]", checklist)
        self.assertNotIn("[b]", checklist)
        self.assertIn("[#9](https://github.com/o/r/pull/9) in Desktop and Compatibility\n", checklist)
        self.assertIn("Link: [b](https://github.com/o/r/commit/b)\n", text)
        self.assertLess(text.index("Must appear: yes"), text.index("Candidate 2"))


class PullRequestCheckTests(unittest.TestCase):
    def test_accepts_a_summary(self):
        self.assertEqual(check_pull_request("fix(a): b", "## Summary\n\nWhat changed."), [])

    def test_accepts_a_summary_held_in_a_subsection(self):
        body = "## Summary\n\n### Fixed\n\nWhat changed."
        self.assertEqual(check_pull_request("fix: b", body), [])

    def test_rejects_a_missing_or_template_only_summary(self):
        self.assertIn("add a `## Summary`", check_pull_request("fix: b", "## Problem\n\nX.")[0])
        template = "## Summary\n\n<!-- What does this change? -->\n\n## Checklist\n\n- [ ] x\n"
        self.assertIn("is empty", check_pull_request("feat: b", template)[0])

    def test_requires_breaking_section_for_a_bang_title(self):
        problems = check_pull_request("fix!: b", "## Summary\n\nWhat changed.")
        self.assertIn("Breaking changes", problems[0])
        body = "## Summary\n\nX.\n\n### Breaking changes\n\nMigrate by doing Y."
        self.assertEqual(check_pull_request("fix!: b", body), [])

    def test_leaves_non_user_facing_types_alone(self):
        self.assertEqual(check_pull_request("ci: b", ""), [])
        self.assertEqual(check_pull_request("docs(a): b", ""), [])
        self.assertEqual(check_pull_request("deps: b", ""), [])
        self.assertEqual(check_pull_request("bench: b", ""), [])

    def test_rejects_a_title_that_is_not_conventional(self):
        self.assertIn("Conventional Commit", check_pull_request("Fix the thing", "")[0])
        self.assertIn("Conventional Commit", check_pull_request("wip: thing", "")[0])


class PreparedNotesTests(unittest.TestCase):
    """A repository released as v0.1.0, with one feature merged since."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(directory.name)
        self.git("init", "--quiet")
        self.commit("0.1.0", "chore(release): prepare v0.1.0")
        self.git("tag", "v0.1.0")
        Path("src.rs").write_text("", encoding="utf-8")
        self.commit("0.1.0", "feat(pane): x (#7)")
        self.base = subprocess.check_output(("git", "rev-parse", "HEAD"), text=True).strip()

    def git(self, *arguments):
        identity = ("-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false")
        subprocess.run(("git", *identity, *arguments), check=True)

    def commit(self, version, subject):
        Path("Cargo.toml").write_text(f'[package]\nversion = "{version}"\n', encoding="utf-8")
        self.git("add", ".")
        self.git("commit", "--quiet", "--allow-empty", "-m", subject)

    def check(self, title="chore(release): prepare v0.2.0", body="## Summary\n\nPrepare.", merged=False):
        Path("pr.md").write_text(body, encoding="utf-8")
        releases = [published("v0.1.0", published_at="2026-01-01T00:00:00Z")]
        with (
            mock.patch("tools.release.release_notes.github_releases", return_value=releases),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            check_release(argparse.Namespace(
                repository="o/r", base=None if merged else self.base,
                title=title, body_file="pr.md", pr_number=8, if_version_changed=False,
            ))

    def prepare(self, notes):
        path = Path("dev/release-notes/0.2.0.md")
        path.parent.mkdir(parents=True)
        path.write_text(notes, encoding="utf-8")
        self.commit("0.2.0", "chore(release): prepare v0.2.0")

    def test_ignores_a_pull_request_that_keeps_the_version(self):
        self.commit("0.1.0", "feat(pane): y")
        self.check()

    def test_requires_notes_for_a_new_version(self):
        self.commit("0.2.0", "chore(release): prepare v0.2.0")
        with self.assertRaisesRegex(ReleaseNotesError, "dev/release-notes/0.2.0.md"):
            self.check()

    def test_requires_the_notes_to_cover_the_range(self):
        self.prepare("## Added\n\n- One. ([#8](https://github.com/o/r/pull/8))\n")
        with self.assertRaisesRegex(ReleaseNotesError, "pull/7\\) is missing"):
            self.check()

    def test_migration_recap_in_squash_body_needs_compatibility_before_merge(self):
        # The release PR recapped earlier migrations. The tag then required its own link.
        body = "## Summary\n\nPrepare.\n\n### Breaking changes\n\nChange the prefix."
        self.prepare("## Added\n\n- One. ([#7](https://github.com/o/r/pull/7))\n")
        with self.assertRaisesRegex(ReleaseNotesError, "pull/8.*missing"):
            self.check(body=body)
        self.git("commit", "--allow-empty", "-qm", "chore(release): prepare v0.2.0 (#8)", "-m", body)
        with self.assertRaisesRegex(ReleaseNotesError, "pull/8.*missing"):
            self.check(merged=True)

    def test_release_pr_can_cover_its_own_breaking_change(self):
        self.prepare("## Added\n\n- One. ([#7](https://github.com/o/r/pull/7))\n"
                     "\n## Compatibility\n\n- Migrate. ([#8](https://github.com/o/r/pull/8))\n")
        self.check(title="feat!: change prefix", body="### Breaking changes\n\nMigrate.")

    def test_pre_tag_check_uses_only_committed_notes(self):
        self.prepare("")
        Path("dev/release-notes/0.2.0.md").write_text(
            "## Added\n\n- One. ([#7](https://github.com/o/r/pull/7))\n", encoding="utf-8"
        )
        with self.assertRaisesRegex(ReleaseNotesError, "pull/7.*missing"):
            self.check(merged=True)

    def test_accepts_notes_that_cover_the_range(self):
        self.prepare("## Added\n\n- One. ([#7](https://github.com/o/r/pull/7))\n")
        self.check()


class PullRequestUrlTests(unittest.TestCase):
    def test_reads_the_squash_merge_trailer(self):
        self.assertEqual(
            pull_request_url(
                "tui-lipan/rozi",
                "fix: show reconnect overlay when a remote session goes quiet (#20)",
            ),
            "https://github.com/tui-lipan/rozi/pull/20",
        )

    def test_ignores_subjects_without_a_trailer(self):
        self.assertIsNone(pull_request_url("tui-lipan/rozi", "chore: release 0.0.23"))


class ValidationTests(unittest.TestCase):
    def test_accepts_nonempty_sections_in_fixed_order(self):
        notes = """\
## Added

- Rozi now opens remote sessions.

## Fixed

- Remote sessions now reconnect after a dropped SSH link.
  Existing sessions remain offline when their server is gone.

## Desktop

- Detached windows keep their panes after a restart.

## Compatibility

- Session protocol is now version 8; restart existing session servers after upgrading.
"""
        self.assertEqual(validate_notes(notes), notes)

    def test_accepts_pull_request_links(self):
        notes = """\
## Fixed

- Remote sessions now reconnect after a dropped SSH link.
  ([#20](https://github.com/tui-lipan/rozi/pull/20))
"""
        self.assertEqual(validate_notes(notes), notes)

    def test_rejects_unknown_or_reordered_sections(self):
        with self.assertRaises(ReleaseNotesError):
            validate_notes("## Fixed\n\n- One.\n\n## Added\n\n- Two.\n")
        with self.assertRaises(ReleaseNotesError):
            validate_notes("## Internal\n\n- Refactored modules.\n")
        with self.assertRaises(ReleaseNotesError):
            validate_notes("## Desktop\n\n- One.\n\n## Fixed\n\n- Two.\n")

    def test_rejects_preamble_code_fences_and_empty_sections(self):
        with self.assertRaises(ReleaseNotesError):
            validate_notes("Release notes\n\n## Fixed\n\n- One.\n")
        with self.assertRaises(ReleaseNotesError):
            validate_notes("## Fixed\n\n```text\none\n```\n")
        with self.assertRaises(ReleaseNotesError):
            validate_notes("## Fixed\n")
        # Markdown renders the indented line under Fixed, not as the end of the Added entry.
        with self.assertRaisesRegex(ReleaseNotesError, "before its first bullet"):
            validate_notes("## Added\n- One.\n\n## Fixed\n  ([#7](u))\n- Two. ([#8](u))\n")

    def test_rejects_lines_that_render_outside_their_entry(self):
        link = "([#7](https://github.com/o/r/pull/7))"
        for line in (f"      {link}", f"  - {link}", f"  1. {link}", f"  > {link}", f"-     {link}"):
            with self.assertRaisesRegex(ReleaseNotesError, "two-space continuation"):
                validate_notes(f"## Fixed\n- A fix.\n\n{line}\n")

    def test_rejects_ai_tell_punctuation(self):
        with self.assertRaises(ReleaseNotesError):
            validate_notes("## Fixed\n\n- Rozi reconnects — without replacing the session.\n")

    def test_straightens_typographic_quotes(self):
        self.assertEqual(
            validate_notes("## Changed\n\n- Rozi calls this mode “offline” and it’s on.\n"),
            "## Changed\n\n- Rozi calls this mode \"offline\" and it's on.\n",
        )

    def test_rejects_a_placeholder_pull_request_link(self):
        for link in ("([none])", "((none))", "(none)"):
            with self.assertRaisesRegex(ReleaseNotesError, "none"):
                validate_notes(f"## Fixed\n\n- A fix. {link}\n")

    def test_accepts_none_as_a_call_argument(self):
        validate_notes("## Fixed\n\n- Call `selected(None)` to clear it.\n")


class ReleaseBodyTests(unittest.TestCase):
    def test_a_release_without_user_facing_changes_gets_a_fixed_note(self):
        self.assertEqual(
            release_body("\n  \n", "v0.0.30"),
            "No user-facing changes since v0.0.30.\n",
        )

    def test_generated_notes_are_still_validated(self):
        self.assertEqual(release_body("## Fixed\n\n- One.\n", "v0.0.30"), "## Fixed\n\n- One.\n")
        with self.assertRaises(ReleaseNotesError):
            release_body("Release notes\n", "v0.0.30")

    def test_the_earlier_packaging_fixtures_are_publishable_bodies(self):
        # Pull request Release runs embed these as earlier releases' notes.
        fixtures = Path(__file__).parents[3] / "tests" / "fixtures" / "earlier-release-notes"
        paths = sorted(fixtures.iterdir())
        self.assertTrue(paths)
        for path in paths:
            self.assertRegex(path.name, r"^v\d+\.\d+\.\d+\.md$")
            raw = path.read_text(encoding="utf-8")
            self.assertEqual(validate_notes(raw), raw, path.name)

    def test_the_packaging_fixture_is_a_publishable_body(self):
        # Pull request Release runs embed this file in place of generated notes; it has to stay a
        # body a real release could publish, unchanged by validation.
        fixture = Path(__file__).parents[3] / "tests" / "fixtures" / "release-notes.md"
        raw = fixture.read_text(encoding="utf-8")
        self.assertEqual(validate_notes(raw), raw)


if __name__ == "__main__":
    unittest.main()
