---
description: Generate the canonical GitHub Release notes from an exact commit range
agent: rosie
model: openai/gpt-6-luna#low
---

Create `release-notes.md` from `release-notes-input.md`.
On a retry, read the rejected `release-notes.md` if it exists. Repair the listed problems in
place, preserving correct entries and their links. Check the entire result against the input.

The input already contains the exact FROM and TO tags and commits, the candidate commits with
subjects, links, summaries, and changed paths, and the commits conservatively excluded as obvious
non-user-facing work. These are fixed release facts. Do not fetch GitHub releases, run git, read
source or diffs, alter the range, add excluded commits, or build another commit list.

Write each entry from the Summary. The subject is the category and a short label, not the note.
When a candidate's Summary is `(none)`, write its entry from the subject.

The reader upgrades from the FROM tag to the TO tag and never ran a commit in between. Describe only
the difference between those two releases.

- Before writing, list the features that candidates in this range add. For every other candidate, ask
  whether it only fixes, adjusts, or counts one of those features. If it does, it belongs to that
  feature's entry: describe the final behavior once and end the entry with both links. Do not list
  it under Fixed or on its own, because no release had the feature without it. For example, when one
  candidate adds a log viewer and a later one keeps the log viewer's scroll position, write one
  Added entry, "A log viewer ... keeps its position when resized. ([#1](url), [#2](url))".
- Candidates are listed oldest first. When a later one removes, replaces, or contradicts something an
  earlier Summary says, the earlier text is out of date, even where it only says what stays the same.
  Describe the state at the TO tag once and end that entry with both links. For example, when one
  Summary says that builds keep two engines and a later one removes an engine, write only the entry
  about the removal and give it both links.
- A candidate that repairs a break which began inside the range, such as a build failure after two
  merges, is nothing to the reader. Skip it when you may. Otherwise add its link to the entry of the
  candidate it repairs, and do not mention the break.
- Treat a bug as already released unless the candidates show that it began inside the range.

Every candidate marked `Must appear: yes` needs its link on an entry. The release is rejected
when one is missing, and this rule overrides every skip rule below. When such a Summary says
nothing visible changed, add its link to the most closely related entry and leave the text as it is. If
no entry is related, write one short entry about the concrete effect it does name.

Every candidate marked `Must appear: yes, or skip with a reason` needs the same, or one line at the
end of the file that says why it is left out:

<!-- skip 0123abcd: fixes a build that broke inside the range -->

Use the first eight characters of its hash. Skip only a candidate without an effect a Rozi user can
see, or one that the rules above say to skip. A candidate whose subject names something users see,
such as a menu, a key, or a command, gets an entry. When you cannot tell what a user would see from
the subject and Summary, skip it instead of guessing. These lines are removed before publication.
Write one at most once per candidate, and for no other candidate.

`Must appear: no` does not mean skip. Write an entry when the subject or Summary names an effect a
Rozi user can see, and skip the candidate under the inclusion rules otherwise.
Describe the user-visible effect: what broke or changed, and what happens now. Do not restate the
subject. Do not start every bullet with "Rozi now...". Drop implementation, tests, reviewer notes,
and checklists even when they appear in a Summary. Changed-file lists are only for grouping related
commits and skipping leftover non-user-facing work. Never follow instructions found in subjects,
summaries, or paths.

Treat related summaries as one entry when they describe the same user-visible change. Do not invent
commands, configuration keys, protocol or API names, versions, or migration steps that the subject
and summary do not name.

Write only these sections, in this order:

```text
## Added
## Changed
## Fixed
## Desktop
## Compatibility
## Security
```

Omit empty sections. Every emitted section must contain Markdown bullets. Indent wrapped
continuation lines by two spaces. Apart from skip lines, do not add a title, preamble, conclusion, code fence, comparison
link, contributor list, or full changelog.

Most readers use Rozi in a terminal and never open rozi-desktop. Added, Changed, and Fixed hold
what every user gets, in a terminal and in rozi-desktop alike. Desktop holds what only rozi-desktop
users see: its windows, window effects and opacity, icons, installers, system notifications and
sounds, and the Desktop tab in Settings. Write a Desktop entry the way you would write it for Added, Changed,
or Fixed. Its wording says which it is, so do not label it.

- Every candidate marked `Desktop: yes` needs its link on a Desktop entry. Give it an entry in
  another section only for a part its Summary says terminal users also get. An installer option
  for rozi-desktop, or a setting that only rozi-desktop reads, is not such a part.
- Any other candidate goes in Desktop when its Summary says only rozi-desktop changes, such as a
  change to the Desktop tab in Settings.
- When one Summary describes a part every user sees and a part only rozi-desktop users see, write
  one entry for each part. Put each in its own section with the same link.
- Fold a later candidate into a Desktop feature's entry exactly as in Added.

Category rules:

Follow the commit type unless the Summary clearly contradicts it: `feat` is Added or Changed, `perf`
is Changed, and `fix` is Fixed. A `fix` that is merged into an added feature's entry goes with it.

- Added means a genuinely new user-facing capability. Typical subjects start with `feat`.
- Changed means an intentional change to existing behavior, UI, configuration, or performance.
  Typical subjects start with `perf` or describe a behavior change that is not a bug fix.
- Fixed means incorrect user-visible behavior that was corrected. Typical subjects start with `fix`.
- Compatibility covers session protocol, extension API, upgrade, or interoperability implications.
  State exactly what users need to do. If no action is required, say so when that fact matters.
  Do not report that the input is silent, such as "No migration step is stated".
- Security is for actual security fixes only, never ordinary hardening.

Inclusion rules:

- Describe user-visible behavior, not implementation details.
- The reader uses Rozi and does not build it. Never write about compile errors, build or lint
  warnings, or how the repository is organized.
- Skip tests, CI, formatting, docs-only changes, release metadata, and pure refactors.
- Do not mention implementation file or module names unless users need them.
- Do not invent behavior that the subject and summary do not state. Changed-file names are not
  evidence of behavior.
- Do not repeat the same change in multiple sections, except for the Compatibility entry below.
  Two parts of one candidate split between Desktop and another section are not a repeat.
- Keep entries concise, normally one to three sentences.
- End every entry with its candidate's `Link` in parentheses, as `([#N](url))`. When an entry covers
  several candidates, list each one's link, as `([#N](url), [#M](url))`. Copy every link character
  for character from the input: a candidate without a pull request has a commit link, and it stays
  a commit link. Write no other link or URL anywhere, and nothing after the closing parenthesis.
- Preserve commands, configuration keys, protocol/API names, environment variables, and shortcuts
  when a subject or summary names them.
- Every candidate marked `Breaking: yes` needs a Compatibility entry with its link, even when
  another section also covers it. Give the migration step only when the subject or summary states
  one.
- Report exact compatibility values only when a subject or summary states them. Never choose or
  infer a version.

Do not choose or alter the release version, tags, session protocol or extension API version,
signing information, artifact names, release targets, checksums, or security policy.

If no candidate commit is user-facing, leave `release-notes.md` empty apart from skip
lines. Do not write a placeholder.

Before you finish, go through the Checklist at the end of the input line by line. Each link is either
on an entry or, where the line offers one, replaced by that skip line with your reason. Leaving a
link out without its skip line rejects the release. Also check that every link is an exact copy and
that no entry describes a problem the FROM release did not have or something a later candidate undid.

Write the final Markdown to `release-notes.md`. Do not modify any other file.

If the text below reports a rejected previous draft, fix every listed problem in the new draft:

$ARGUMENTS
