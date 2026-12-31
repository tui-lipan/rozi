#!/usr/bin/env bash
# Draft the notes of a release that has no tag yet: tools/release/draft-notes.sh <version> [commit]
#
# Writes dev/release-notes/<version>.md for the release pull request. It needs full history with
# tags, the GitHub CLI, OpenCode 2, and access to the model that .opencode/commands/changelog.md
# names.
set -euo pipefail
cd "$(dirname "$0")/../.."

version="${1:?usage: tools/release/draft-notes.sh <version> [commit]}"
commit="${2:-HEAD}"
for path in release-notes-input.md release-notes.md; do
  if [[ -e "$path" || -L "$path" ]]; then
    echo "move the existing $path before drafting release notes" >&2
    exit 1
  fi
done
work="$(mktemp -d)"
trap 'rm -rf "$work" release-notes-input.md release-notes.md' EXIT

python3 tools/release/release_notes.py prepare \
  --repository tui-lipan/rozi \
  --to-tag "v$version" \
  --to-commit "$commit" \
  --input release-notes-input.md \
  --metadata "$work/range.json"

# The writer may read its input and revise its own draft. Only the draft is writable.
export OPENCODE_CONFIG="$PWD/.opencode/release-notes.json"
export OPENCODE_DISABLE_AUTOUPDATE=true

# `opencode run` does not expand project commands, so pass the command's prompt and model to it.
command=.opencode/commands/changelog.md
model="$(sed -n 's/^model: //p' "$command")"
prompt="$(awk 'body > 1; /^---$/ { body++ }' "$command")"
# The prompt ends with the placeholder for the validator's feedback.
prompt="${prompt%\$ARGUMENTS}"

# An empty draft is a valid answer: a release of packaging or tooling fixes has nothing to tell
# users. The writer is not deterministic. Each retry gets the previous validation error, so it
# repairs the draft instead of rolling the dice again. A writer crash (such as a model server
# error) spends an attempt and backs off, keeping the last validator feedback.
feedback=""
for attempt in 1 2 3 4; do
  if ! env -u GH_TOKEN -u GITHUB_TOKEN opencode run --standalone --title "Release notes" \
    --agent rosie --model "$model" "$prompt$feedback" < /dev/null; then
    echo "attempt $attempt: the writer exited with an error" >&2
    if [ "$attempt" -lt 4 ]; then sleep $((attempt * 20)); fi
    continue
  fi
  if ! test -f release-notes.md; then
    error="release-notes.md was not written"
  elif error=$(python3 tools/release/release_notes.py validate \
    --input release-notes.md \
    --metadata "$work/range.json" \
    --output "$work/checked.md" 2>&1); then
    mkdir -p dev/release-notes
    # Keep the writer's file rather than the validated body: skip lines have to stay in it.
    cp release-notes.md "dev/release-notes/$version.md"
    echo "wrote dev/release-notes/$version.md"
    exit 0
  fi
  echo "attempt $attempt failed validation: $error" >&2
  feedback="Previous draft rejected by the validator: $error"
done
exit 1
