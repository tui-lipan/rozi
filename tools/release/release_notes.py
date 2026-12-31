#!/usr/bin/env python3
"""Prepare deterministic release evidence and validate release notes."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tomllib
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Callable, Sequence


# Desktop lists what only rozi-desktop users see, after the changes every user sees.
SECTIONS = ("Added", "Changed", "Fixed", "Desktop", "Compatibility", "Security")
FORBIDDEN_PUNCTUATION = {
    "—": "em dash",
}
# Typographic quotes have one correct ASCII spelling, so they are straightened, not rejected.
STRAIGHT_QUOTES = str.maketrans({"“": '"', "”": '"', "‘": "'", "’": "'"})
RELEASE_METADATA_PATHS = {
    "Cargo.lock",
    "Cargo.toml",
    "docs/installation.md",
}
SUMMARY_MAX_CHARS = 4_000
# Earlier releases a build embeds next to its own notes, for What's new to show as tabs. The dialog
# shows at most this many (`MAX_RELEASES` in src/ops/release_notes.rs), so a release without notes
# of its own still shows as many.
EARLIER_RELEASES = 20
# The reviewed notes of the release being prepared, as `<version>.md`.
PREPARED_NOTES_DIR = "dev/release-notes"
PLAIN_TAG_RE = re.compile(r"v(\d+)\.(\d+)\.(\d+)")
# Reviewer-facing sections that never reach the notes, whichever section a PR uses for its summary.
NON_RELEASE_SECTIONS = {
    "checklist",
    "notes for reviewers",
    "screenshots",
    "test plan",
    "testing",
    "validation",
    "verification",
}
UPGRADE_SECTION_RE = re.compile(r"\b(breaking|migrat|upgrad|compatibility)", re.IGNORECASE)
BREAKING_SECTION_RE = re.compile(r"\bbreaking\b", re.IGNORECASE)
NO_BREAKING_RE = re.compile(r"^(none|n/a|no\b)", re.IGNORECASE)
TITLE_RE = re.compile(r"^(?P<type>[a-z]+)(?:\((?P<scope>[^)]*)\))?(?P<breaking>!)?: \S")
# Commit types that are user-visible unless every changed path says otherwise.
USER_FACING_TYPES = {"feat", "fix", "perf"}
# Scopes that no user runs, whatever the type: `fix(tests)` may still touch `src/`.
NON_USER_FACING_SCOPES = {"ci", "test", "tests"}
COMMIT_TYPES = USER_FACING_TYPES | {
    "bench",
    "build",
    "chore",
    "ci",
    "deps",
    "docs",
    "refactor",
    "release",
    "revert",
    "style",
    "test",
}
NON_USER_FACING_PATH_PREFIXES = (
    ".agents/",
    ".githooks/",
    ".github/",
    ".opencode/",
    "benches/",
    "dev/",
    "docs/",
    "services/",
    "tests/",
    "tools/",
)
MARKDOWN_LINK_RE = re.compile(r"\[([^\[\]]*)\]\(([^()\s]*)\)")
# Every entry ends with the links of the candidates it covers: `([#1](url), [#2](url))`.
LINK_GROUP_RE = re.compile(
    r"\(\[[^\[\]]*\]\([^()\s]*\)(?:,\s+\[[^\[\]]*\]\([^()\s]*\))*\)$"
)
# How the writer leaves out a candidate it may skip; stripped from the published notes.
SKIP_RE = re.compile(r"^<!-- skip ([0-9a-f]{8}): (.*\S) -->$")
# A bullet, or its continuation at exactly two spaces, holding plain text: deeper indentation is a
# code block, and a list marker, quote, heading, or fence starts a block of its own.
ENTRY_LINE_RE = re.compile(r"^(?:- |  )(?![-*+>]\s|#{1,6}\s|\d+[.)]\s|~~~)\S")
URL_RE = re.compile(r"https?://")
# A call argument such as `selected(None)` follows an identifier; a placeholder link does not.
PLACEHOLDER_LINK_RE = re.compile(r"(?<!\w)\(\[?none\]?\)", re.IGNORECASE)
TRAILER_RE = re.compile(
    r"^(Signed-off-by|Co-authored-by|Reviewed-by|Acked-by):",
    re.IGNORECASE,
)
HEADING_RE = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
FENCE_RE = re.compile(r"^\s*(```|~~~)")
PR_TRAILER_RE = re.compile(r"\(#(\d+)\)\s*$")


class ReleaseNotesError(RuntimeError):
    """A release-note invariant was not satisfied."""


@dataclass(frozen=True)
class Commit:
    sha: str
    subject: str
    summary: str
    paths: tuple[str, ...]
    included: bool
    exclusion_reason: str | None
    breaking: bool = False


def run(command: Sequence[str]) -> str:
    try:
        result = subprocess.run(
            command,
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
    except subprocess.CalledProcessError as error:
        detail = error.stderr.strip() or error.stdout.strip() or f"exit {error.returncode}"
        raise ReleaseNotesError(f"{' '.join(command)} failed: {detail}") from error
    return result.stdout


def git(*arguments: str) -> str:
    return run(("git", *arguments))


def github_releases(repository: str) -> list[dict[str, Any]]:
    pages = json.loads(
        run(
            (
                "gh",
                "api",
                "--paginate",
                "--slurp",
                f"repos/{repository}/releases?per_page=100",
            )
        )
    )
    if not isinstance(pages, list):
        raise ReleaseNotesError("GitHub releases response is not a list")
    releases: list[dict[str, Any]] = []
    for page in pages:
        if not isinstance(page, list):
            raise ReleaseNotesError("GitHub releases response contains a malformed page")
        releases.extend(item for item in page if isinstance(item, dict))
    return releases


def select_previous_release(releases: Sequence[dict[str, Any]], to_tag: str) -> str:
    candidates = [
        release
        for release in releases
        if not release.get("draft", False)
        and isinstance(release.get("tag_name"), str)
        and release["tag_name"].startswith("v")
        and release["tag_name"] != to_tag
        and (release.get("published_at") or release.get("created_at"))
    ]
    if not candidates:
        raise ReleaseNotesError("no previous published, non-draft v-tagged release exists")
    previous = max(
        candidates,
        key=lambda release: (
            release.get("published_at") or release.get("created_at"),
            release.get("id", 0),
        ),
    )
    return str(previous["tag_name"])


def plain_version(tag: str) -> tuple[int, int, int] | None:
    match = PLAIN_TAG_RE.fullmatch(tag)
    return None if match is None else (int(match[1]), int(match[2]), int(match[3]))


def select_earlier_releases(
    releases: Sequence[dict[str, Any]], to_tag: str, count: int
) -> list[tuple[str, str]]:
    """The newest `count` published releases before `to_tag` with notes worth a tab, newest first.

    A release with no section published only the fixed no-changes line, which says nothing a tab
    should show.
    """
    target = plain_version(to_tag)
    if target is None:
        raise ReleaseNotesError(f"{to_tag} is not a vX.Y.Z release tag")
    candidates = []
    for release in releases:
        tag = release.get("tag_name")
        version = plain_version(tag) if isinstance(tag, str) else None
        body = release.get("body")
        if (
            version is None
            or version >= target
            or release.get("draft", False)
            or release.get("prerelease", False)
            or not isinstance(body, str)
        ):
            continue
        body = body.replace("\r\n", "\n")
        if any(line.startswith("## ") for line in body.splitlines()):
            candidates.append((version, tag, body))
    candidates.sort(reverse=True)
    return [(tag, body) for _, tag, body in candidates[:count]]


def resolve_tag(tag: str) -> str:
    return git("rev-parse", "--verify", f"refs/tags/{tag}^{{commit}}").strip()


def changed_paths(sha: str) -> tuple[str, ...]:
    return tuple(
        path
        for path in git(
            "diff-tree",
            "--root",
            "--no-commit-id",
            "--name-only",
            "-r",
            sha,
        ).splitlines()
        if path
    )


def paths_are(paths: Sequence[str], predicate: Callable[[str], bool]) -> bool:
    return bool(paths) and all(predicate(path) for path in paths)


def exclusion_reason(subject: str, paths: Sequence[str]) -> str | None:
    lowered = subject.lower()
    if re.match(r"^ci(?:\([^)]*\))?:", lowered) and paths_are(
        paths,
        lambda path: path.startswith(".github/")
        or path.startswith(".agents/")
        or path.startswith(".opencode/")
        or path.startswith("tools/release/")
        or path == "dev/release-process.md",
    ):
        return "CI-only change"
    if re.match(r"^test(?:\([^)]*\))?:", lowered) and paths_are(
        paths,
        lambda path: path.startswith("tests/")
        or path.startswith("benches/")
        or "/fixtures/" in path,
    ):
        return "test-only change"
    if re.match(r"^docs(?:\([^)]*\))?:", lowered) and paths_are(
        paths,
        lambda path: path.startswith("docs/")
        or path == "README.md",
    ):
        return "documentation-only change"
    if re.match(r"^chore(?:\(release\))?:\s+release\b", lowered) and set(
        paths
    ).issubset(RELEASE_METADATA_PATHS):
        return "release metadata only"
    return None


@dataclass(frozen=True)
class Section:
    level: int
    title: str | None
    lines: tuple[str, ...]

    @property
    def name(self) -> str:
        return (self.title or "").strip().rstrip(":").strip().lower()

    def text(self) -> str:
        return "\n".join(self.lines).strip()

    def content(self) -> str:
        return "\n".join(self.lines[1:] if self.title is not None else self.lines).strip()


def clean_body(body: str) -> list[str]:
    text = re.sub(r"<!--.*?-->", "", body, flags=re.DOTALL)
    lines = text.replace("\r\n", "\n").splitlines()
    while lines and (
        not lines[-1].strip()
        or TRAILER_RE.match(lines[-1].strip())
        or set(lines[-1].strip()) <= {"-"}
    ):
        lines.pop()
    return lines


def split_sections(lines: Sequence[str]) -> list[Section]:
    """Split at headings, ignoring `#` lines inside fenced code."""
    sections: list[Section] = []
    level = 0
    title: str | None = None
    current: list[str] = []
    fence: str | None = None
    for line in lines:
        fence_match = FENCE_RE.match(line)
        if fence_match is not None:
            marker = fence_match.group(1)
            fence = marker if fence is None else (None if fence == marker else fence)
        heading = None if fence is not None else HEADING_RE.match(line)
        if heading is None:
            current.append(line)
            continue
        sections.append(Section(level, title, tuple(current)))
        level = len(heading.group(1))
        title = heading.group(2)
        current = [line]
    sections.append(Section(level, title, tuple(current)))
    return sections


def summary_range(sections: Sequence[Section]) -> range | None:
    """The Summary section together with the subsections nested under it."""
    start = next((i for i, section in enumerate(sections) if section.name == "summary"), None)
    if start is None:
        return None
    end = start + 1
    while end < len(sections) and sections[end].level > sections[start].level:
        end += 1
    return range(start, end)


def has_breaking_section(sections: Sequence[Section]) -> bool:
    return any(
        BREAKING_SECTION_RE.search(section.name)
        and section.content()
        and not NO_BREAKING_RE.match(section.content())
        for section in sections
    )


def is_breaking(subject: str, body: str) -> bool:
    title = TITLE_RE.match(subject)
    if title is not None and title.group("breaking"):
        return True
    return has_breaking_section(split_sections(clean_body(body)))


def commit_summary(body: str) -> str:
    """Keep what the notes need from a PR body and drop what only reviewers need.

    Prefers the Summary section with its subsections, then the preamble, then every
    section that is not reviewer-facing, so a PR without a Summary still reaches the
    notes. Upgrade guidance is kept wherever it is written, and survives truncation.
    """
    sections = split_sections(clean_body(body))
    chosen = summary_range(sections)
    if chosen is not None:
        main = [sections[i] for i in chosen if i != chosen.start]
        lead = sections[chosen.start].content()
    elif sections[0].text():
        main = []
        lead = sections[0].text()
    else:
        main = [section for section in sections[1:] if section.name not in NON_RELEASE_SECTIONS]
        lead = ""
    upgrade = [
        section
        for section in sections
        if UPGRADE_SECTION_RE.search(section.name) and section.content()
    ]
    body_parts = [lead] + [
        section.text()
        for section in main
        if section not in upgrade and section.name not in NON_RELEASE_SECTIONS
    ]
    upgrade_text = "\n\n".join(section.text() for section in upgrade)
    summary = "\n\n".join(part for part in body_parts if part).strip()
    room = SUMMARY_MAX_CHARS - len(upgrade_text)
    if len(summary) > room:
        summary = summary[: max(room, 0)].rsplit("\n", 1)[0].strip()
    return "\n\n".join(part for part in (summary, upgrade_text) if part)


def pull_request_url(repository: str, subject: str) -> str | None:
    match = PR_TRAILER_RE.search(subject)
    if match is None:
        return None
    return f"https://github.com/{repository}/pull/{match.group(1)}"


def candidate_link(repository: str, sha: str, subject: str) -> str:
    """The one link that may stand for this commit in the notes."""
    match = PR_TRAILER_RE.search(subject)
    if match is not None:
        return f"[#{match.group(1)}]({pull_request_url(repository, subject)})"
    return f"[{sha[:8]}](https://github.com/{repository}/commit/{sha})"


def candidate(sha: str, subject: str, body: str, paths: tuple[str, ...]) -> Commit:
    reason = exclusion_reason(subject, paths)
    return Commit(
        sha=sha,
        subject=subject,
        summary=commit_summary(body),
        paths=paths,
        included=reason is None,
        exclusion_reason=reason,
        breaking=is_breaking(subject, body),
    )


def collect_commits(from_commit: str, to_commit: str) -> list[Commit]:
    shas = git("rev-list", "--reverse", "--topo-order", f"{from_commit}..{to_commit}").splitlines()
    if not shas:
        raise ReleaseNotesError("release range contains no commits")
    commits = []
    for sha in shas:
        subject = git("show", "-s", "--format=%s", sha).strip()
        body = git("show", "-s", "--format=%b", sha)
        commits.append(candidate(sha, subject, body, changed_paths(sha)))
    return commits


def write_input(
    path: Path,
    repository: str,
    from_tag: str,
    from_commit: str,
    to_tag: str,
    to_commit: str,
    commits: Sequence[Commit],
) -> None:
    lines = [
        "# Deterministic release-note input",
        "",
        f"- FROM tag: `{from_tag}`",
        f"- FROM commit: `{from_commit}`",
        f"- TO tag: `{to_tag}`",
        f"- TO commit: `{to_commit}`",
        f"- Exact range: `{from_tag}..{to_tag}`",
        "",
        "## Candidate commits",
        "",
    ]
    included = [commit for commit in commits if commit.included]
    excluded = [commit for commit in commits if not commit.included]
    if not included:
        raise ReleaseNotesError("deterministic filtering removed every commit in the release")

    for index, commit in enumerate(included, start=1):
        lines.extend(
            [
                f"### Candidate {index}: `{commit.sha}`",
                "",
                f"Subject: {commit.subject}",
                "",
                f"Breaking: {'yes' if commit.breaking else 'no'}",
                "",
                f"Must appear: {must_appear(asdict(commit))}",
                "",
                *(["Desktop: yes", ""] if is_desktop(commit.subject) else []),
                f"Link: {candidate_link(repository, commit.sha, commit.subject)}",
                "",
                "Summary:",
                "",
                commit.summary if commit.summary else "(none)",
                "",
                "Changed files:",
                *[f"- `{changed}`" for changed in commit.paths],
                "",
            ]
        )

    lines.extend(["## Deterministically excluded commits", ""])
    if excluded:
        lines.extend(
            f"- `{commit.sha}` - {commit.subject} ({commit.exclusion_reason})"
            for commit in excluded
        )
    else:
        lines.append("- None.")
    lines.extend(["", "## Checklist: every line needs to be covered", ""])
    for commit in included:
        fields = asdict(commit)
        if not requires_note(fields):
            continue
        link = candidate_link(repository, commit.sha, commit.subject)
        skip = f" or `<!-- skip {commit.sha[:8]}: reason -->`" if may_skip(fields) else ""
        places = [
            name
            for name, needed in (
                ("Desktop", is_desktop(commit.subject)),
                ("Compatibility", commit.breaking),
            )
            if needed
        ]
        place = f" in {' and '.join(places)}" if places else ""
        lines.append(f"- {link}{place}{skip}")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def normalize_notes(raw: str) -> str:
    notes = raw.replace("\r\n", "\n").translate(STRAIGHT_QUOTES).strip()
    if not notes:
        raise ReleaseNotesError("generated release notes are empty")
    if len(notes.encode("utf-8")) > 32_768:
        raise ReleaseNotesError("generated release notes exceed 32 KiB")
    if "```" in notes:
        raise ReleaseNotesError("generated release notes contain a code fence")
    for character, label in FORBIDDEN_PUNCTUATION.items():
        if character in notes:
            raise ReleaseNotesError(f"generated release notes contain a {label}")
    if PLACEHOLDER_LINK_RE.search(notes):
        raise ReleaseNotesError(
            "generated release notes contain a `(none)` PR link: omit the link instead"
        )
    return notes


def parse_heading(line: str, line_number: int) -> str | None:
    if not line.startswith("#"):
        return None
    if not line.startswith("## "):
        raise ReleaseNotesError(f"invalid heading on line {line_number}: {line}")
    heading = line[3:].strip()
    if heading not in SECTIONS:
        raise ReleaseNotesError(f"unknown section on line {line_number}: {heading}")
    return heading


def collect_headings(lines: Sequence[str]) -> list[tuple[int, str]]:
    headings: list[tuple[int, str]] = []
    for line_number, line in enumerate(lines, start=1):
        heading = parse_heading(line, line_number)
        if heading is not None:
            headings.append((line_number, heading))
    return headings


def validate_heading_order(headings: Sequence[tuple[int, str]]) -> None:
    if not headings:
        raise ReleaseNotesError("generated release notes contain no sections")
    names = [heading for _, heading in headings]
    if len(names) != len(set(names)):
        raise ReleaseNotesError("generated release notes repeat a section")
    expected_order = sorted(names, key=SECTIONS.index)
    if names != expected_order:
        raise ReleaseNotesError(
            f"sections are out of order: expected {expected_order}, got {names}"
        )


def is_bullet_line(line: str) -> bool:
    return ENTRY_LINE_RE.match(line) is not None


def validate_section_body(heading: str, body: Sequence[str]) -> None:
    content = [line for line in body if line.strip()]
    if not content:
        raise ReleaseNotesError(f"{heading} section has no bullet")
    if not any(line.startswith("- ") for line in content):
        raise ReleaseNotesError(f"{heading} section has no bullet")
    if not content[0].startswith("- "):
        raise ReleaseNotesError(f"{heading} has indented text before its first bullet: {content[0]}")
    invalid = next((line for line in content if not is_bullet_line(line)), None)
    if invalid is not None:
        raise ReleaseNotesError(
            f"{heading} contains a line that is not a bullet or its two-space continuation: {invalid}"
        )


def validate_notes(raw: str) -> str:
    notes = normalize_notes(raw)
    lines = notes.splitlines()
    headings = collect_headings(lines)
    validate_heading_order(headings)
    first_content = next(line for line in lines if line.strip())
    if not first_content.startswith("## "):
        raise ReleaseNotesError("generated release notes have text before the first section")
    for index, (line_number, heading) in enumerate(headings):
        end = headings[index + 1][0] - 1 if index + 1 < len(headings) else len(lines)
        validate_section_body(heading, lines[line_number:end])
    return notes + "\n"


def release_body(raw: str, from_tag: str) -> str:
    """Return the published body, with a fixed note when no commit was user-facing."""
    if not raw.strip():
        return f"No user-facing changes since {from_tag}.\n"
    return validate_notes(raw)


def requires_note(commit: dict[str, Any]) -> bool:
    """Whether a release-range commit must appear in the notes."""
    if not commit.get("included"):
        return False
    title = TITLE_RE.match(commit["subject"])
    if commit.get("breaking"):
        return True
    if title is None or title.group("type") not in USER_FACING_TYPES:
        return False
    if title.group("scope") in NON_USER_FACING_SCOPES:
        return False
    return not paths_are(
        commit.get("paths", ()),
        lambda path: path.startswith(NON_USER_FACING_PATH_PREFIXES)
        or path in {"Cargo.lock", "Cargo.toml"},
    )


def is_desktop(subject: str) -> bool:
    """Whether a commit changes rozi-desktop, by the `desktop` title scope."""
    title = TITLE_RE.match(subject)
    return title is not None and title.group("scope") == "desktop"


def may_skip(commit: dict[str, Any]) -> bool:
    """Whether the writer may leave out a required commit by recording why.

    A fix pushed straight to master is often the repair of something no release shipped, and an
    entry forced out of it says something untrue. A pull request title was reviewed instead.
    """
    title = TITLE_RE.match(commit["subject"])
    return (
        not commit.get("breaking")
        and title is not None
        and title.group("type") == "fix"
        and PR_TRAILER_RE.search(commit["subject"]) is None
    )


def must_appear(commit: dict[str, Any]) -> str:
    if not requires_note(commit):
        return "no"
    return "yes, or skip with a reason" if may_skip(commit) else "yes"


def split_skips(raw: str) -> tuple[str, list[tuple[str, str]]]:
    """The notes without their skip lines, and each skip's short hash and reason."""
    lines = []
    skips: list[tuple[str, str]] = []
    for line in raw.replace("\r\n", "\n").splitlines():
        match = SKIP_RE.match(line.strip())
        if match is None:
            lines.append(line)
        else:
            skips.append((match.group(1), match.group(2)))
    return "\n".join(lines), skips


def entries(notes: str) -> list[tuple[str, str]]:
    """Each bullet with its section, continuation lines joined."""
    found: list[tuple[str, str]] = []
    section = ""
    in_bullet = False
    for line in notes.splitlines():
        if line.startswith("## "):
            section = line[3:].strip()
            in_bullet = False
        elif line.startswith("- "):
            found.append((section, line[2:].strip()))
            in_bullet = True
        elif in_bullet and line.startswith("  ") and line.strip():
            found[-1] = (section, f"{found[-1][1]} {line.strip()}")
    return found


def entry_links(entry: str) -> tuple[str, list[str]]:
    """The entry's text, and the links in the group that ends it."""
    group = LINK_GROUP_RE.search(entry)
    if group is None:
        return entry, []
    links = [f"[{label}]({url})" for label, url in MARKDOWN_LINK_RE.findall(group.group())]
    return entry[: group.start()], links


def link_problems(text: str, links: Sequence[str], allowed: set[str]) -> list[str]:
    problems = []
    if not links:
        problems.append(f"entry does not end with its candidate links: {text}")
    problems.extend(
        f"{link} is not the link of a candidate in this range"
        for link in links
        if link not in allowed
    )
    if MARKDOWN_LINK_RE.search(text):
        problems.append(f"candidate links belong only at the end of the entry: {text}")
    elif URL_RE.search(text):
        problems.append(f"entry has a URL outside its candidate links: {text}")
    return problems


def skip_problems(
    skips: Sequence[tuple[str, str]],
    commits: Sequence[dict[str, Any]],
    links: dict[str, str],
    cited: set[str],
) -> list[str]:
    """What is wrong with each skip: it must name one omitted candidate that may be left out."""
    problems = []
    seen: set[str] = set()
    for short, _ in skips:
        matches = [commit for commit in commits if commit["sha"].startswith(short)]
        if short in seen:
            problems.append(f"skip {short} is declared more than once")
        elif len(matches) != 1:
            problems.append(f"skip {short} does not name one commit in this range")
        elif not (requires_note(matches[0]) and may_skip(matches[0])):
            problems.append(f"skip {short} names a commit that takes no skip line")
        elif links[matches[0]["sha"]] in cited:
            problems.append(f"skip {short} names a commit that has an entry")
        seen.add(short)
    return problems


def validate_coverage(
    notes: str,
    commits: Sequence[dict[str, Any]],
    repository: str,
    skips: Sequence[tuple[str, str]] = (),
) -> None:
    """Fail when the notes drop a change, hide a break, or link anything but a candidate."""
    links = {
        commit["sha"]: candidate_link(repository, commit["sha"], commit["subject"])
        for commit in commits
        if commit.get("included")
    }
    problems = []
    cited: set[str] = set()
    by_section: dict[str, set[str]] = {}
    for section, entry in entries(notes):
        text, entry_group = entry_links(entry)
        problems.extend(link_problems(text, entry_group, set(links.values())))
        cited.update(entry_group)
        by_section.setdefault(section, set()).update(entry_group)
    compatibility = by_section.get("Compatibility", set())
    problems.extend(skip_problems(skips, commits, links, cited))
    skipped = {short for short, _ in skips}
    for commit in commits:
        if not requires_note(commit):
            continue
        link = links[commit["sha"]]
        if commit["sha"][:8] in skipped and may_skip(commit):
            continue
        if link not in cited:
            hint = ""
            if may_skip(commit):
                hint = f" (add an entry, or `<!-- skip {commit['sha'][:8]}: reason -->`)"
            problems.append(f"{link} is missing: {commit['subject']}{hint}")
        elif commit.get("breaking") and link not in compatibility:
            problems.append(f"{link} is breaking but not in Compatibility: {commit['subject']}")
    for commit in commits:
        link = links.get(commit["sha"])
        desktop = by_section.get("Desktop", set())
        if link in cited and is_desktop(commit["subject"]) and link not in desktop:
            problems.append(
                f"{link} changes rozi-desktop but is not in Desktop: {commit['subject']}"
            )
    if problems:
        raise ReleaseNotesError(
            "release notes do not match the release range:\n- " + "\n- ".join(problems)
        )


def check_pull_request(title: str, body: str) -> list[str]:
    """What stops this PR from producing a correct release note, if anything."""
    match = TITLE_RE.match(title)
    if match is None or match.group("type") not in COMMIT_TYPES:
        return [f"title is not a Conventional Commit: {title}"]
    breaking = match.group("breaking") is not None
    if match.group("type") not in USER_FACING_TYPES and not breaking:
        return []
    sections = split_sections(clean_body(body))
    problems = []
    chosen = summary_range(sections)
    if chosen is None:
        problems.append("add a `## Summary` section: release notes are written from it")
    elif not "".join(sections[i].content() for i in chosen).strip():
        problems.append("the `## Summary` section is empty: release notes are written from it")
    if breaking and not has_breaking_section(sections):
        problems.append(
            "a `!` title needs a `### Breaking changes` section saying what breaks and how to migrate"
        )
    return problems


def resolve_range(repository: str, to_tag: str, to_commit: str) -> tuple[str, str]:
    """The previous release's tag and commit, which `to_commit` has to descend from."""
    from_tag = select_previous_release(github_releases(repository), to_tag)
    from_commit = resolve_tag(from_tag)
    try:
        subprocess.run(
            ("git", "merge-base", "--is-ancestor", from_commit, to_commit),
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except subprocess.CalledProcessError as error:
        raise ReleaseNotesError(
            f"previous release {from_tag} ({from_commit}) is not an ancestor of "
            f"{to_tag} ({to_commit})"
        ) from error
    return from_tag, from_commit


def prepare(arguments: argparse.Namespace) -> None:
    if plain_version(arguments.to_tag) is None:
        raise ReleaseNotesError(f"{arguments.to_tag} is not a vX.Y.Z release tag")
    if arguments.to_commit:
        to_commit = git("rev-parse", "--verify", f"{arguments.to_commit}^{{commit}}").strip()
    else:
        to_commit = resolve_tag(arguments.to_tag)
    if arguments.expected_to_sha and to_commit != arguments.expected_to_sha:
        raise ReleaseNotesError(
            f"{arguments.to_tag} resolves to {to_commit}, expected {arguments.expected_to_sha}"
        )
    from_tag, from_commit = resolve_range(arguments.repository, arguments.to_tag, to_commit)
    commits = collect_commits(from_commit, to_commit)
    input_path = Path(arguments.input)
    metadata_path = Path(arguments.metadata)
    write_input(
        input_path,
        arguments.repository,
        from_tag,
        from_commit,
        arguments.to_tag,
        to_commit,
        commits,
    )
    metadata_path.write_text(
        json.dumps(
            {
                "schema_version": 3,
                "repository": arguments.repository,
                "from_tag": from_tag,
                "from_commit": from_commit,
                "to_tag": arguments.to_tag,
                "to_commit": to_commit,
                "commits": [asdict(commit) for commit in commits],
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    print(
        f"prepared {sum(commit.included for commit in commits)} candidate commits "
        f"from {from_tag}..{arguments.to_tag}"
    )


def earlier(arguments: argparse.Namespace) -> None:
    releases = select_earlier_releases(
        github_releases(arguments.repository), arguments.to_tag, arguments.count
    )
    output = Path(arguments.output)
    output.mkdir(parents=True, exist_ok=True)
    for tag, body in releases:
        (output / f"{tag}.md").write_text(body, encoding="utf-8")
    print(f"wrote the notes of {len(releases)} earlier releases to {output}")


def validate(arguments: argparse.Namespace) -> None:
    raw = Path(arguments.input).read_text(encoding="utf-8")
    metadata = json.loads(Path(arguments.metadata).read_text(encoding="utf-8"))
    raw, skips = split_skips(raw)
    body = release_body(raw, metadata["from_tag"])
    validate_coverage(body, metadata["commits"], metadata["repository"], skips)
    Path(arguments.output).write_text(body, encoding="utf-8")
    print(f"validated release notes in {arguments.output}")
    for sha, reason in skips:
        print(f"left out {sha}: {reason}")


def package_version(revision: str) -> str:
    return str(tomllib.loads(git("show", f"{revision}:Cargo.toml"))["package"]["version"])


def check_release(arguments: argparse.Namespace) -> None:
    """Check the prospective squash on a PR or the actual release commit before tagging."""
    version = package_version("HEAD")
    base = "HEAD^1" if arguments.if_version_changed else arguments.base
    if base and version == package_version(base):
        print("the package version does not change, so this prepares no release")
        return
    if plain_version(f"v{version}") is None:
        raise ReleaseNotesError(f"invalid release version: {version}")
    path = Path(PREPARED_NOTES_DIR, f"{version}.md")
    if not path.is_file():
        raise ReleaseNotesError(f"version {version} needs its release notes in {path}")
    head = git("rev-parse", "--verify", "HEAD").strip()
    # GitHub's test merge contains the branch commits, which will disappear on squash.
    # Model the one new commit from the PR fields that GitHub puts in the squash message.
    end = git("rev-parse", "--verify", arguments.base).strip() if arguments.base else head
    from_tag, start = resolve_range(arguments.repository, f"v{version}", end)
    commits = [] if start == end and arguments.base else collect_commits(start, end)
    if arguments.base:
        if not (arguments.title and arguments.pr_number and arguments.body_file):
            raise ReleaseNotesError("--base requires --title, --pr-number and --body-file")
        body = Path(arguments.body_file).read_text(encoding="utf-8")
        subject = f"{arguments.title.strip()} (#{arguments.pr_number})"
        paths = tuple(git("diff", "--name-only", "-z", end, head).rstrip("\0").split("\0"))
        commits.append(candidate(head, subject, body, paths))
        if commits[-1].breaking:
            print("The release PR itself needs a Compatibility link. If the heading only "
                  "recaps earlier changes, move those instructions to the reviewed notes.")
    # A local edit cannot repair a missing entry in the commit about to be tagged.
    notes, skips = split_skips(git("show", f"{head}:{path.as_posix()}"))
    validate_coverage(
        release_body(notes, from_tag),
        [asdict(commit) for commit in commits],
        arguments.repository,
        skips,
    )
    print(f"{path} covers {from_tag}..v{version}")


def check_pr(arguments: argparse.Namespace) -> None:
    body = Path(arguments.body_file).read_text(encoding="utf-8")
    problems = check_pull_request(arguments.title, body)
    if problems:
        raise ReleaseNotesError("pull request description:\n- " + "\n- ".join(problems))
    print("pull request description can produce a release note")


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser(description=__doc__)
    commands = root.add_subparsers(dest="command", required=True)

    prepare_parser = commands.add_parser("prepare")
    prepare_parser.add_argument("--repository", required=True)
    prepare_parser.add_argument("--to-tag", required=True)
    prepare_parser.add_argument("--to-commit", help="the range's end while the tag does not exist")
    prepare_parser.add_argument("--expected-to-sha")
    prepare_parser.add_argument("--input", required=True)
    prepare_parser.add_argument("--metadata", required=True)
    prepare_parser.set_defaults(function=prepare)

    earlier_parser = commands.add_parser("earlier")
    earlier_parser.add_argument("--repository", required=True)
    earlier_parser.add_argument("--to-tag", required=True)
    earlier_parser.add_argument("--count", type=int, default=EARLIER_RELEASES)
    earlier_parser.add_argument("--output", required=True)
    earlier_parser.set_defaults(function=earlier)

    validate_parser = commands.add_parser("validate")
    validate_parser.add_argument("--input", required=True)
    validate_parser.add_argument("--output", required=True)
    validate_parser.add_argument("--metadata", required=True)
    validate_parser.set_defaults(function=validate)

    check_release_parser = commands.add_parser("check-release")
    check_release_parser.add_argument("--repository", required=True)
    mode = check_release_parser.add_mutually_exclusive_group()
    mode.add_argument("--base", help="validate a prospective squash against this PR base")
    mode.add_argument("--if-version-changed", action="store_true", help="check HEAD on a version bump")
    check_release_parser.add_argument("--title")
    check_release_parser.add_argument("--body-file")
    check_release_parser.add_argument("--pr-number", type=int)
    check_release_parser.set_defaults(function=check_release)

    check_pr_parser = commands.add_parser("check-pr")
    check_pr_parser.add_argument("--title", required=True)
    check_pr_parser.add_argument("--body-file", required=True)
    check_pr_parser.set_defaults(function=check_pr)
    return root


def main() -> int:
    arguments = parser().parse_args()
    try:
        arguments.function(arguments)
    except (OSError, ValueError, KeyError, ReleaseNotesError) as error:
        print(f"release notes: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
