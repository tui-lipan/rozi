#!/usr/bin/env bash
set -euo pipefail

version="${1:?pass the release version}"
target="${2:?pass the macOS target}"
desktop="${3:?pass the desktop binary}"
cli="${4:?pass the CLI binary}"
output="${5:?pass the output directory}"
archive_output="${6:-}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
case "$target" in
    x86_64-apple-darwin) arch=x86_64 ;;
    aarch64-apple-darwin) arch=arm64 ;;
    *) echo "Unsupported macOS target: $target" >&2; exit 1 ;;
esac
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
stage="$(mktemp -d)"
keychain="$stage/signing.keychain-db"
keychain_created=false
mounted=false
mount="$stage/mount"
cleanup() {
    local status=0
    if $keychain_created; then
        security delete-keychain "$keychain" || status=1
    fi
    if $mounted; then
        hdiutil detach -quiet "$mount" || return 1
    fi
    rm -rf -- "$stage" || status=1
    return "$status"
}
trap 'status=$?; cleanup || status=1; exit "$status"' EXIT

mkdir -p "$output"
output="$(cd "$output" && pwd)"
stem="rozi-desktop-$version-$target"
image="$stage/image"
app="$image/rozi.app"
macos="$app/Contents/MacOS"
resources="$app/Contents/Resources"
mkdir -p "$macos" "$resources"
install -m 755 "$desktop" "$macos/rozi-desktop"
install -m 755 "$cli" "$macos/rozi"
install -m 644 "$repo/LICENSE" "$repo/THIRD_PARTY_NOTICES.md" "$resources/"
install -m 644 "$repo/packaging/desktop/macos/Info.plist" "$app/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$version" "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
for executable in "$macos/rozi-desktop" "$macos/rozi"; do
    test "$(lipo -archs "$executable")" = "$arch"
    minos="$(otool -l "$executable" | awk '/LC_BUILD_VERSION/ { found = 1 } found && $1 == "minos" { print $2; found = 0 }')"
    test "$minos" = 13.0
done

iconset="$stage/rozi.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$repo/assets/logo-macos.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "$repo/assets/logo-macos.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns -o "$resources/rozi.icns" "$iconset"
# macOS 26 and later draw the Icon Composer icon in every icon appearance; earlier versions keep
# reading rozi.icns.
mkdir "$stage/icon"
xcrun actool "$repo/packaging/desktop/macos/rozi.icon" --compile "$stage/icon" \
    --app-icon rozi --platform macosx --target-device mac --minimum-deployment-target 13.0 \
    --output-partial-info-plist "$stage/icon/Info.plist" >"$stage/icon/actool.log" ||
    { cat "$stage/icon/actool.log" >&2; exit 1; }
if ! icon_name="$(plutil -extract CFBundleIconName raw -o - "$stage/icon/Info.plist")" ||
    [[ ! -f "$stage/icon/Assets.car" ]]; then
    echo "actool did not compile the rozi icon" >&2
    cat "$stage/icon/actool.log" >&2
    exit 1
fi
install -m 644 "$stage/icon/Assets.car" "$resources/Assets.car"
plutil -replace CFBundleIconName -string "$icon_name" "$app/Contents/Info.plist"
ln -s /Applications "$image/Applications"

notarize() {
    if ! xcrun notarytool submit "$1" --key "$stage/notary.p8" \
        --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID" \
        --wait --timeout 30m --output-format json > "$stage/notary.json"; then
        cat "$stage/notary.json" >&2
        return 1
    fi
    local submission
    submission="$(plutil -extract id raw -o - "$stage/notary.json")"
    if [[ "$(plutil -extract status raw -o - "$stage/notary.json")" != Accepted ]]; then
        xcrun notarytool log "$submission" --key "$stage/notary.p8" \
            --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID" >&2
        return 1
    fi
    xcrun stapler staple "$2"
    xcrun stapler validate "$2"
}

identity=-
if [[ -n "${APPLE_DEVELOPER_ID_P12:-}${APPLE_DEVELOPER_ID_P12_PASSWORD:-}${APPLE_NOTARY_KEY_ID:-}${APPLE_NOTARY_ISSUER_ID:-}${APPLE_NOTARY_KEY:-}" ]]; then
    : "${APPLE_DEVELOPER_ID_P12:?missing Developer ID certificate}"
    : "${APPLE_DEVELOPER_ID_P12_PASSWORD:?missing Developer ID certificate password}"
    : "${APPLE_NOTARY_KEY_ID:?missing notarization key ID}"
    : "${APPLE_NOTARY_ISSUER_ID:?missing notarization issuer ID}"
    : "${APPLE_NOTARY_KEY:?missing notarization key}"
    umask 077
    printf '%s' "$APPLE_DEVELOPER_ID_P12" | base64 -D > "$stage/developer-id.p12"
    printf '%s\n' "$APPLE_NOTARY_KEY" > "$stage/notary.p8"
    password="$(openssl rand -hex 32)"
    security create-keychain -p "$password" "$keychain"
    keychain_created=true
    security unlock-keychain -p "$password" "$keychain"
    security import "$stage/developer-id.p12" -k "$keychain" -f pkcs12 \
        -P "$APPLE_DEVELOPER_ID_P12_PASSWORD" -T /usr/bin/codesign
    security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain"
    identity="$(security find-identity -v -p codesigning "$keychain" |
        awk '/"Developer ID Application:/ {print $2}')"
    [[ "$identity" =~ ^[[:xdigit:]]{40}$ ]]
    sign=(--sign "$identity" --keychain "$keychain" --timestamp)
else
    stem+="-unsigned"
    sign=(--sign - --timestamp=none)
fi

# The companion is independent code inside the application seal. Sign it first.
codesign --force "${sign[@]}" --options runtime "$macos/rozi"
codesign --force "${sign[@]}" --options runtime "$app"
codesign --verify --deep --strict --verbose=2 "$app"
if [[ "$identity" != - ]]; then
    ditto -c -k --keepParent "$app" "$stage/notary.zip"
    notarize "$stage/notary.zip" "$app"
    spctl --assess --type execute --verbose=2 "$app"
fi

if [[ -n "$archive_output" ]]; then
    mkdir -p "$archive_output"
    archive_output="$(cd "$archive_output" && pwd)"
    archive_stem="rozi-desktop-$version-$target"
    archive_stage="$stage/archive"
    mkdir -p "$archive_stage/$archive_stem"
    ditto "$app" "$archive_stage/$archive_stem/rozi.app"
    COPYFILE_DISABLE=1 tar --no-xattrs -czf "$archive_output/$archive_stem.tar.gz" -C "$archive_stage" "$archive_stem"
fi

dmg="$output/$stem.dmg"
hdiutil create -quiet -volname rozi -srcfolder "$image" -format UDZO "$dmg"
if [[ "$identity" != - ]]; then
    codesign "${sign[@]}" "$dmg"
    codesign --verify --strict "$dmg"
    notarize "$dmg" "$dmg"
    spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
fi
hdiutil verify "$dmg"
mkdir "$mount"
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$mount" "$dmg"
mounted=true
codesign --verify --deep --strict --verbose=2 "$mount/rozi.app"
hdiutil detach -quiet "$mount"
mounted=false
