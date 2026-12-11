"""Check rozi's agent entry points and local Markdown routes without a sibling checkout."""

import re
import subprocess
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


def links(page):
    """Resolve local inline links relative to the page, excluding code examples."""
    body = re.sub(r"^```.*?^```", "", page.read_text(encoding="utf-8"), flags=re.M | re.S)
    body = re.sub(r"`[^`\n]*`", "", body)
    for target in re.findall(r"\[[^\]\n]+\]\(([^)#\s]+)(?:#[^)]*)?\)", body):
        if not re.match(r"[a-zA-Z]+:", target):
            yield (page.parent / target).resolve()


def check():
    adapter = ROOT / "CLAUDE.md"
    if not adapter.is_file() or adapter.read_text(encoding="utf-8").strip() != "@AGENTS.md":
        yield "CLAUDE.md must import only @AGENTS.md"

    skills = ROOT / ".agents/skills"
    if (ROOT / ".claude/skills").resolve() != skills:
        yield ".claude/skills must link to ../.agents/skills"

    files = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard",
         "AGENTS.md", "*/AGENTS.md"], cwd=ROOT, text=True
    )
    guides = {ROOT / name for name in files.split("\0") if name and (ROOT / name).is_file()}
    if ROOT / "AGENTS.md" not in guides:
        yield "missing AGENTS.md"

    instructions = set((ROOT / ".agents/instructions").glob("*.md"))
    workflows = set(skills.glob("*/SKILL.md"))
    routes = set()
    for page in sorted(guides | instructions | set(skills.rglob("*.md"))):
        for target in links(page):
            if not target.exists():
                yield f"{page.relative_to(ROOT)} links to missing {target}"
            if page in guides:
                routes.add(target)
    for page in sorted((instructions | workflows) - routes):
        yield f"{page.relative_to(ROOT)} has no route from an AGENTS.md"

    for page in sorted(workflows):
        body = page.read_text(encoding="utf-8")
        header = re.match(r"---\n(.*?)\n---\n", body, re.S)
        if not header:
            yield f"{page.relative_to(ROOT)} needs YAML frontmatter"
        else:
            fields = header.group(1).splitlines()
            if f"name: {page.parent.name}" not in fields:
                yield f"{page.relative_to(ROOT)} needs a name matching its directory"
            if not any(line.startswith("description:") for line in fields):
                yield f"{page.relative_to(ROOT)} needs a description"
        if len(body.splitlines()) > 500:
            yield f"{page.relative_to(ROOT)} exceeds 500 lines, move detail to references/"


if __name__ == "__main__":
    errors = list(check())
    if errors:
        sys.exit("\n".join(errors))
    print("Agent adapters, routes and links OK")
