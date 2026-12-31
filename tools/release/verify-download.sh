#!/usr/bin/env bash
# Verify a complete GitHub release download. Each manifest rejects the other app's archives.
set -euo pipefail

dist="${1:?usage: verify-download.sh DOWNLOAD_DIR}"
work="$(mktemp -d "$dist/.verify.XXXXXX")"
trap 'rm -rf "$work"' EXIT
mkdir "$work/rozi" "$work/rozi-desktop"

# Partition every archive, including unexpected ones, so relswap can reject unlisted payloads.
shopt -s nullglob
for archive in "$dist"/*.tar.gz "$dist"/*.zip; do
  case "${archive##*/}" in
    rozi-desktop-*) app=rozi-desktop ;;
    rozi-*) app=rozi ;;
    *) echo "Unexpected release archive: $archive" >&2; exit 1 ;;
  esac
  ln "$archive" "$archive.sha256" "$work/$app/"
done

for app in rozi rozi-desktop; do
  options=()
  if [[ "$app" == rozi-desktop ]]; then
    options=(--macos-bundle rozi.app)
  fi
  relswap verify --name "$app" "${options[@]}" \
    --manifest "$dist/$app-release.json" \
    --signatures "$dist/$app-release.signatures.json" \
    --keys release-keys.json --artifacts-dir "$work/$app"
done
