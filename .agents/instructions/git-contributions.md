# Git and contributions

## Worktree safety

- Preserve unrelated changes. Never revert files you did not change.
- Do not sweep untracked local scratch files or unrelated `.agents/` material into commits.
- Before committing, inspect `git status --short`, `git diff --stat`, and `git log --oneline -10`.
- Stage explicit paths and run `git diff --check`.
- Do not force-push or run destructive Git commands without explicit approval.

## Commits and DCO

Use concise conventional prefixes, for example `fix: improve toast confirmation behavior` or
`feat: live reload config changes`.

Mark every breaking change with `!` after the type or scope, for example
`feat(sidebar)!: move tab settings into the app`. Add a `### Breaking changes` section saying what
breaks and how to migrate. It goes in the PR Summary, or in the commit body when there is no PR. A
`!` title without it fails the `PR description` check, and release notes list the section under
Compatibility.

A change is breaking only when it breaks rozi itself for someone who upgrades: its behavior, CLI,
configuration, actions, hooks, extension interface, or session protocol and snapshots. Repository
layout, developer tooling, and the paths of third-party plugins kept in this repository (such as
`integrations/opencode`) are not, even when someone must update a path in another program's config.
The interface such a plugin uses to talk to rozi is part of rozi: breaking it is breaking. Anything
distributed through a release archive or a package registry also counts, including its install path
and package name.

Raising the session wire generation (`PROTOCOL_VERSION`) or the oldest generation a build speaks
(`MIN_SUPPORTED_PROTOCOL`) is always a breaking change: running sessions on an older generation need
Upgrade session. An additive wire change behind a capability is not. See
`dev/wire-compatibility.md`.

Every commit needs a `Signed-off-by` trailer matching its author identity. The tracked
`.githooks/prepare-commit-msg` hook adds that trailer automatically from your own `user.name` and
`user.email`, and refuses the commit when either is unset. The
tracked `.githooks/pre-commit` hook additionally refuses a `Cargo.lock` whose entries have lost
their registry `source`, which is what a local `[patch.crates-io]` in a gitignored
`.cargo/config.toml` does to it. Regenerate the lockfile with that override moved aside rather than
committing through with `--no-verify`; `--locked` CI fails on such an entry immediately. Without the
hooks enabled, use `git commit -s`. See `CONTRIBUTING.md` and `DCO`.

Repair a missing sign-off automatically when that is the only history change:

```bash
git commit --amend -s --no-edit
git rebase --signoff <base>
```

This permission covers DCO repair, not rewriting content or authorship. If repaired commits are
already pushed, do not force-push without explicit approval.

Contributions use inbound equals outbound under MPL-2.0. The DCO records provenance; it does not
assign copyright or grant relicensing rights.

## Pull request descriptions

Use `.github/PULL_REQUEST_TEMPLATE.md` when creating or rewriting a pull request description.
Keep its Summary, Verification, and Checklist headings. Release notes are written from the Summary,
and the `PR description` check fails without it on `feat`, `fix`, `perf`, and `!` titles. Put test results, manual checks, and
limitations under Verification. Keep the Checklist as a separate list with no blank lines between
items so GitHub renders it compactly. Wrap continuation lines within the same item; put detailed
explanations under Verification.

- Attach captures with `gh` itself: `gh pr create` and `gh pr comment` take
  `--attach './shot.png#alt text'` (repeatable). A body reference like `![alt](./shot.png)` becomes
  the uploaded file.
- A PR that needs another project's unreleased change (a new tui-lipan version, for example) opens
  as a draft (`gh pr create --draft`) with one line above `## Summary`:
  `> **Blocked:** waits for <project> <version or PR link>.`
  Once that release ships, update the dependency, delete the line and run `gh pr ready`.

Release notes compare two releases, so a change that only repairs something broken since the last
release, such as a build that stopped compiling, takes `build`, `test`, or `chore` as its type
rather than `fix`. For a direct push, give a `feat`, `fix`, or `perf` commit a body that says what
users see: it is the only Summary the notes get.

## Pushing and releases

Commit, push, tag, publish, or create a release only when the user asks. Before any of those actions,
inspect the exact commits and refs involved. Release archives include `README.md`, `LICENSE`,
`THIRD_PARTY_NOTICES.md`, and `examples/`; `.github/workflows/release.yml` is the source of truth for the current matrix and
signing flow.
