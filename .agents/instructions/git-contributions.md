# Git and contributions

Commit, push, tag, publish or release only on user request. Inspect the exact refs and commits
first. Never force-push or perform destructive Git operations without explicit approval.

## Commits

- Follow [CONTRIBUTING.md](../../CONTRIBUTING.md) for branches and MPL-2.0 contributions.
  Inspect `git status --short`, `git diff --stat` and `git log --oneline -10`. Stage explicit paths,
  review the staged diff and run `git diff --cached --check`.
- Every commit requires a DCO sign-off matching the author. Use `git commit -s` or enable the
  [tracked hook](../../.githooks/prepare-commit-msg). For a sign-off repair alone, use
  `git commit --amend -s --no-edit` or `git rebase --signoff <base>` as needed.
  Preserve authorship and content. Never bypass the [lock check](framework.md#local-iteration).
- Use conventional titles. For a regression introduced since the last release, use `build`,
  `test` or `chore` as applicable. A direct `feat`, `fix` or `perf` commit needs a body describing
  the user-visible effect for release notes.
- Use the `desktop` scope for a change made for rozi-desktop. Rosie lists it under Desktop in the
  release notes. When part of it also reaches the terminal app, say so in Summary to get a second
  entry for that part.

## Breaking changes

Prefer a clean break over aliases unless compatibility is requested or required by the
[wire policy](../../dev/wire-compatibility.md). For example, use `feat(sidebar)!: move tab settings`.
Put the impact and migration in the PR Summary, or the commit body without a PR.

Count changes that break an upgrade to rozi behavior, CLI, configuration, actions, hooks,
extension interfaces, sessions, snapshots or distributed packages and install paths. Raising
either `PROTOCOL_VERSION` or `MIN_SUPPORTED_PROTOCOL` always counts. A capability-gated addition,
developer tooling or moving an in-repo third-party plugin alone does not.

## Pull requests

Use the [PR template](../../.github/PULL_REQUEST_TEMPLATE.md). Keep Checklist items consecutive.
Rosie writes release notes from Summary. Put checks, coverage and limitations in Verification.
The PR description check requires Summary for `feat`, `fix`, `perf` and breaking titles.

- Attach captures with `gh pr create` or `gh pr comment` using repeatable
  `--attach './shot.png#alt text'`. A matching body reference embeds the upload in place.
- If blocked on an upstream release, use `gh pr create --draft` and put
  `> **Blocked:** waits for <project> <version or PR link>.` above Summary.
  After release, update the dependency, remove the line and run `gh pr ready`.

## Releases

Follow [the release checklist](../../dev/release-process.md#prepare-the-release) for versioning,
wire fixtures, notes, signing and publication. A release PR carries its reviewed notes in
`dev/release-notes/`. GitHub Releases is the only changelog. Keep release-note structure in
[the changelog command](../../.opencode/commands/changelog.md).
