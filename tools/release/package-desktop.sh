#!/usr/bin/env bash
# Package the native Linux binary separately from the terminal distribution.
set -euo pipefail

version="${1:?pass the release version}"
target="${2:?pass the Linux target}"
binary="${3:?pass the desktop binary}"
output="${4:?pass the output directory}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-.+][0-9A-Za-z.-]+)?$ ]]
case "$target" in
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) ;;
    *) echo "Unsupported desktop release target: $target" >&2; exit 1 ;;
esac
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
id=dev.tui_lipan.rozi
stem="rozi-desktop-$version-$target"
stage="$(mktemp -d)"
trap 'rm -rf -- "$stage"' EXIT

install -Dm755 "$binary" "$stage/$stem/rozi-desktop"
install -Dm644 "$repo/LICENSE" "$stage/$stem/LICENSE"
install -Dm644 "$repo/THIRD_PARTY_NOTICES.md" "$stage/$stem/THIRD_PARTY_NOTICES.md"
install -Dm644 "$repo/packaging/desktop/$id.desktop" "$stage/$stem/$id.desktop"
install -Dm644 "$repo/packaging/desktop/$id.metainfo.xml" "$stage/$stem/$id.metainfo.xml"
install -Dm644 "$repo/docs/public/logo.svg" "$stage/$stem/$id.svg"
mkdir -p "$output"
tar -czf "$output/$stem.tar.gz" -C "$stage" "$stem"
