#!/usr/bin/env bash
set -euo pipefail

# Bootstrap helper for Unix hosts; managed installation is delegated to the extracted release
# payload. It never edits a shell startup file.
# Trust-boundary caveat: "Downloading an archive and its checksum from the same HTTPS release location protects against corruption, but does not provide independent authenticity if the release account or release assets are compromised."

readonly RELEASE_REPO="${ROZI_RELEASE_REPO:-tui-lipan/rozi}"
readonly DEFAULT_LATEST_URL="https://github.com/${RELEASE_REPO}/releases/latest"
readonly MAX_ARCHIVE_BYTES=268435456
readonly MAX_CHECKSUM_BYTES=1048576
readonly MAX_LISTING_BYTES=16777216
readonly MAX_ARCHIVE_MEMBERS=10000
readonly CAVEAT='Downloading an archive and its checksum from the same HTTPS release location protects against corruption, but does not provide independent authenticity if the release account or release assets are compromised.'

# A terminal gets one rewritten active row. Colour is a separate choice so NO_COLOR keeps the
# compact interaction without escape-coded styling. Redirected and CI output remains a normal,
# append-only transcript.
if [[ -t 1 && "${TERM:-dumb}" != "dumb" ]]; then
  INTERACTIVE=1
else
  INTERACTIVE=0
fi
if ((INTERACTIVE)) && [[ -z "${NO_COLOR:-}" ]]; then
  # The rozi palette, matching `platform::ansi::palette` and the logo's rose-to-violet gradient.
  # The four bands are the gradient itself: the wordmark, the download meter and the success line
  # all sample them, and they are the same four values install.ps1 carries.
  C_RESET=$'\033[0m'
  C_DIM=$'\033[38;2;142;147;180m'
  C_ACCENT=$'\033[38;2;253;74;128m'
  C_BAND2=$'\033[38;2;228;66;156m'
  C_BAND3=$'\033[38;2;203;58;185m'
  C_VIOLET=$'\033[38;2;178;51;213m'
  # The unfilled remainder of the meter. Near the app's border colour so a track reads as chrome
  # rather than as data - painting it in the accent hides where the fill actually ends.
  C_TRACK=$'\033[38;2;52;56;88m'
  C_OK=$'\033[38;2;74;222;128m'
  C_WARN=$'\033[38;2;251;191;36m'
  C_ERROR=$'\033[38;2;255;95;87m'
else
  C_RESET=''
  C_DIM=''
  C_ACCENT=''
  C_BAND2=''
  C_BAND3=''
  C_VIOLET=''
  C_TRACK=''
  C_OK=''
  C_WARN=''
  C_ERROR=''
fi
readonly INTERACTIVE C_RESET C_DIM C_ACCENT C_BAND2 C_BAND3 C_VIOLET C_TRACK C_OK C_WARN C_ERROR

# Deliberately ASCII. A Windows console under a non-UTF-8 code page mangles box-drawing and block
# characters, and this wordmark has a PowerShell twin that must look identical.
# Paint text with the rose-to-violet gradient, sampled in four bands across `width` - one escape per
# band rather than per character. `width` is separate from the text's own length so several lines
# can share one ramp: the wordmark's bands have to line up vertically, which they cannot if each
# line scales the ramp to itself.
format_gradient() {
  local text="$1" width="${2:-0}" column band previous=-1 painted=''
  if [[ -z "$C_ACCENT" ]]; then
    printf '%s' "$text"
    return 0
  fi
  ((width > 0)) || width=${#text}
  local -a bands=("$C_ACCENT" "$C_BAND2" "$C_BAND3" "$C_VIOLET")
  for ((column = 0; column < ${#text}; column++)); do
    band=$((column * 4 / width))
    ((band > 3)) && band=3
    if ((band != previous)); then
      painted+="${bands[band]}"
      previous=$band
    fi
    painted+="${text:column:1}"
  done
  printf '%s%s' "$painted" "$C_RESET"
}

banner() {
  local line width=18
  local -a art=(
    '                _ '
    '  _ __ ___ ___ (_)'
    " | '__/ _ \_  /| |"
    ' | | | (_) / / | |'
    ' |_|  \___/___||_|'
  )
  for line in "${art[@]}"; do
    printf '%s\n' "$(format_gradient "$line" "$width")"
  done
  printf '\n'
}

# Human sizes, so a finished download reports what arrived rather than restating the file name the
# version and target already imply.
format_bytes() {
  local bytes="$1"
  if ((bytes >= 1048576)); then
    LC_ALL=C awk -v b="$bytes" 'BEGIN { printf "%.1f MB", b / 1048576 }'
  elif ((bytes >= 1024)); then
    LC_ALL=C awk -v b="$bytes" 'BEGIN { printf "%.0f KB", b / 1024 }'
  else
    printf '%s B' "$bytes"
  fi
}
# The spinner turns in a background subshell, because the work it reports is blocking: a checksum,
# an HTTPS request and the payload's own install all hold the script, so a row the main shell
# redraws can only advance where the work happens to loop. Only the download ever moved.
SPINNER_FRAMES=('◐' '◓' '◑' '◒')
SPINNER_INTERVAL=0.05
SPINNER_PID=''
CURRENT_OPERATION=''
readonly SPINNER_FRAMES SPINNER_INTERVAL

status_row() {
  local symbol="$1" color="$2" operation="$3" detail="$4"
  if ((INTERACTIVE)); then
    printf '\r\033[2K%s%s%s %-12s%s' "$color" "$symbol" "$C_RESET" "$operation" "$detail"
  else
    printf '%s %-12s%s\n' "$symbol" "$operation" "$detail"
  fi
}

# Stop the spinner and leave the row for whatever writes next. Idempotent, and called before every
# write to the row: a second writer mid-frame interleaves escapes with the finished line.
stop_spinner() {
  [[ -n "$SPINNER_PID" ]] || return 0
  local pid="$SPINNER_PID"
  SPINNER_PID=''
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
}

status_active() {
  stop_spinner
  CURRENT_OPERATION="$1"
  status_row "${SPINNER_FRAMES[0]}" "$C_ACCENT" "$1" "$2"
  ((INTERACTIVE)) || return 0
  local operation="$1" detail="$2"
  (
    local index=1
    while :; do
      sleep "$SPINNER_INTERVAL"
      printf '\r\033[2K%s%s%s %-12s%s' \
        "$C_ACCENT" "${SPINNER_FRAMES[index % 4]}" "$C_RESET" "$operation" "$detail"
      index=$((index + 1))
    done
  ) &
  SPINNER_PID=$!
}

# The same row one frame on, for a caller that already owns it - the download meter, which paints a
# bar the spinner knows nothing about.
SPINNER_INDEX=0
status_spin() {
  ((INTERACTIVE)) || return 0
  SPINNER_INDEX=$(((SPINNER_INDEX + 1) % 4))
  status_row "${SPINNER_FRAMES[SPINNER_INDEX]}" "$C_ACCENT" "$1" "$2"
}

status_done() {
  stop_spinner
  status_row '✓' "$C_OK" "$1" "$2"
  ((INTERACTIVE)) && printf '\n'
  CURRENT_OPERATION=''
}

status_failed() {
  stop_spinner
  status_row '✗' "$C_ERROR" "$1" "$2"
  ((INTERACTIVE)) && printf '\n'
  CURRENT_OPERATION=''
}

fail() {
  # Unconditionally, before anything else prints: a failure can land while a row is active, and a
  # spinner still turning would write its next frame over the message.
  stop_spinner
  if [[ -n "$CURRENT_OPERATION" ]]; then
    status_failed "$CURRENT_OPERATION" 'failed'
  fi
  printf '\ninstallation failed\n' >&2
  printf '%s\n' "$1" >&2
  exit 1
}

usage_error() {
  printf 'rozi install: %s\n' "$1" >&2
  printf 'Use --help for usage.\n' >&2
  exit 2
}

usage() {
  cat <<EOF
Usage:
  install.sh [--version VERSION] [--desktop]

The default version is the current GitHub release. --version selects an exact release archive.
On Linux and macOS, --desktop installs the native window and its matching CLI for your user account.
ROZI_RELEASE_BASE_URL may point at an HTTPS release mirror, and ROZI_RELEASE_LATEST_URL
selects an HTTPS /releases/latest redirect endpoint whose final URL must contain a v-prefixed tag.

After bootstrap verification, this script executes the extracted payload with \`install\`. The
installed CLI owns the managed versions, active pointer, launcher, rollback metadata, and command
path; this script does not create any of those files or edit a shell startup file.

Use the installed command for lifecycle operations:
  rozi update --check
  rozi update
  rozi update --rollback

Trust-boundary caveat: "$CAVEAT"

Exit status: 0 means success; 1 means download, checksum, archive, or install failure; 2 means
invalid command-line usage.
EOF
}

require_command() {
  command -v "$1" >/dev/null 2>&1 || fail "required command not found: $1"
}

validate_version() {
  [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-.+][0-9A-Za-z.-]+)?$ ]] ||
    usage_error "invalid release version: $1"
}

normalize_hex() {
  printf '%s' "$1" | tr '[:upper:]' '[:lower:]'
}

file_size() {
  if stat -c '%s' "$1" >/dev/null 2>&1; then
    stat -c '%s' "$1"
  else
    stat -f '%z' "$1"
  fi
}

# `show_progress` is for the one download worth watching: the release archive is several megabytes
# and was previously silent long enough to look hung. The checksum beside it is under a kilobyte and
# would only flash a bar on and off.
download_file() {
  local url="$1" destination="$2" max_bytes="$3" label="$4" show_progress="${5:-0}" size
  local expected=0 curl_error="${destination}.curl-error" curl_pid rc=0
  if ((INTERACTIVE && show_progress)); then
    expected="$(curl --fail --silent --location --head --proto '=https' --proto-redir '=https' \
      --max-redirs 5 "$url" 2>/dev/null | awk 'tolower($1)=="content-length:" { value=$2 } END { gsub("\r", "", value); print value+0 }')"
  fi
  curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --max-redirs 5 --max-filesize "$max_bytes" --output "$destination" "$url" 2>"$curl_error" &
  curl_pid=$!
  if ((INTERACTIVE && show_progress)); then
    # The meter owns the row from here: it paints a bar the spinner subshell knows nothing about,
    # so two writers would interleave escapes across it. Its own redraws advance the frame instead.
    stop_spinner
    while kill -0 "$curl_pid" 2>/dev/null; do
      if ((expected > 0)) && [[ -f "$destination" ]]; then
        render_download_progress "$(file_size "$destination" 2>/dev/null || printf 0)" "$expected"
      fi
      sleep 0.1
    done
  fi
  wait "$curl_pid" || rc=$?
  if ((rc != 0)); then
    local detail
    detail="$(tr '\n' ' ' <"$curl_error")"
    fail "could not download $label${detail:+: $detail}"
  fi
  rm -f "$curl_error"
  size="$(file_size "$destination")" || fail "could not stat downloaded $label"
  [[ "$size" =~ ^[0-9]+$ && "$size" -le "$max_bytes" ]] ||
    fail "downloaded $label exceeds its size limit"
}

# The meter draws its filled run and its track in different weights *and* different colours: a
# heavy glyph for what has arrived, a light one for what has not. The weight difference is what
# survives NO_COLOR, and the colour difference is what makes the boundary obvious at a glance.
#
# The filled run carries the logo gradient, stepped from rose to violet across the track. Bash
# cannot interpolate per cell cheaply, so it is sampled in bands - close enough at this width to
# read as a gradient, and it costs one escape per band rather than one per cell.
render_download_progress() {
  local current="$1" total="$2" width=32 percent filled empty bar='' cell band
  ((total > 0)) || return 0
  percent=$((current * 100 / total))
  ((percent > 100)) && percent=100
  # Reserve the last cell until the download is actually complete: a meter that reads full while
  # bytes are still arriving is worse than one that reaches the end a moment late.
  filled=$((percent * width / 100))
  ((percent < 100 && filled >= width)) && filled=$((width - 1))
  empty=$((width - filled))
  if ((filled > 0)); then
    if [[ -n "$C_ACCENT" ]]; then
      for ((cell = 0; cell < filled; cell++)); do
        # Four bands across the track, stepping rose -> violet.
        band=$((cell * 4 / width))
        case "$band" in
          0) bar+=$'\033[38;2;253;74;128m━' ;;
          1) bar+=$'\033[38;2;228;66;156m━' ;;
          2) bar+=$'\033[38;2;203;58;185m━' ;;
          *) bar+=$'\033[38;2;178;51;213m━' ;;
        esac
      done
    else
      printf -v bar '%*s' "$filled" '' && bar="${bar// /━}"
    fi
  fi
  if ((empty > 0)); then
    local tail
    printf -v tail '%*s' "$empty" ''
    bar+="${C_TRACK}${tail// /─}"
  fi
  status_spin 'Download' "${bar}${C_RESET} ${percent}%"
}

resolve_latest_version() {
  local latest_url location tag latest_path
  latest_url="${ROZI_RELEASE_LATEST_URL:-$DEFAULT_LATEST_URL}"
  [[ "$latest_url" == https://* ]] || fail "latest-release URL must use HTTPS"
  latest_path="${latest_url%%\?*}"
  latest_path="${latest_path%%\#*}"
  latest_path="${latest_path%/}"
  [[ "$latest_path" == */releases/latest ]] ||
    fail 'latest-release URL must end in /releases/latest'
  location="$(curl --fail --silent --show-error --location \
    --proto '=https' --proto-redir '=https' --max-redirs 5 \
    --output /dev/null --write-out '%{url_effective}' "$latest_url")" ||
    fail "could not resolve the current released version"
  location="${location%/}"
  tag="${location##*/}"
  [[ "$tag" == v* ]] || fail "latest-release URL did not resolve to a v-prefixed tag"
  printf '%s\n' "${tag#v}"
}

require_supported_macos() {
  local version major
  version="$(sw_vers -productVersion)" || fail 'could not determine the macOS version'
  major="${version%%.*}"
  [[ "$major" =~ ^[0-9]+$ ]] || fail "could not determine the macOS version: $version"
  ((10#$major >= 13)) ||
    fail 'prebuilt rozi releases require macOS 13 or newer; build from source on older macOS'
}

target_triple() {
  local os machine
  os="$(uname -s)"
  machine="$(uname -m)"
  if [[ "$os" == Darwin ]]; then
    require_supported_macos
  fi
  case "$os:$machine" in
    Linux:x86_64) printf '%s\n' 'x86_64-unknown-linux-gnu' ;;
    Linux:aarch64|Linux:arm64) printf '%s\n' 'aarch64-unknown-linux-gnu' ;;
    Darwin:x86_64) printf '%s\n' 'x86_64-apple-darwin' ;;
    Darwin:arm64|Darwin:aarch64) printf '%s\n' 'aarch64-apple-darwin' ;;
    *) fail "unsupported host platform: $os/$machine" ;;
  esac
}

verify_checksum() {
  local archive checksum expected listed actual computed checksum_size
  archive="$1"
  checksum="$2"
  expected="$(normalize_hex "$3")"
  checksum_size="$(file_size "$checksum")" || fail "could not stat checksum $checksum"
  [[ "$checksum_size" =~ ^[0-9]+$ && "$checksum_size" -le "$MAX_CHECKSUM_BYTES" ]] ||
    fail "checksum exceeds its size limit: $checksum"
  listed="$(awk 'NF { print; exit }' "$checksum")" || fail "cannot read checksum $checksum"
  [[ -n "$listed" ]] || fail "checksum file is empty: $checksum"
  read -r actual listed_name extra <<<"$listed"
  listed_name="${listed_name#\*}"
  [[ -z "${extra:-}" && "$actual" =~ ^[0-9A-Fa-f]{64}$ ]] ||
    fail "malformed checksum line in $checksum"
  [[ "$listed_name" == "$(basename "$archive")" ]] ||
    fail "checksum names a different archive: $listed_name"
  if command -v sha256sum >/dev/null 2>&1; then
    computed="$(sha256sum "$archive" | awk '{ print $1 }')"
  elif command -v shasum >/dev/null 2>&1; then
    computed="$(shasum -a 256 "$archive" | awk '{ print $1 }')"
  else
    fail 'sha256sum or shasum is required to verify the archive'
  fi
  computed="$(normalize_hex "$computed")"
  actual="$(normalize_hex "$actual")"
  [[ "$computed" == "$actual" ]] || fail "archive checksum does not match $checksum"
  [[ "$computed" == "$expected" ]] || fail "checksum changed while it was being read"
}

validate_tar_members() {
  local archive="$1" stem="$2" scratch="$3"
  local names types normalized_names member normalized line payload_member member_count
  local listing listing_limit_kib duplicate listing_size
  local payload_count=0
  names="$scratch/tar-members"
  types="$scratch/tar-types"
  normalized_names="$scratch/tar-members-normalized"
  listing_limit_kib=$((MAX_LISTING_BYTES / 1024))
  if ! (ulimit -f "$listing_limit_kib"; tar -tzf "$archive" >"$names"); then
    fail "archive member listing exceeds its limit: $archive"
  fi
  if ! (ulimit -f "$listing_limit_kib"; tar -tvzf "$archive" >"$types"); then
    fail "archive type listing exceeds its limit: $archive"
  fi
  for listing in "$names" "$types"; do
    listing_size="$(file_size "$listing")" || fail "could not stat archive listing: $listing"
    [[ "$listing_size" =~ ^[0-9]+$ && "$listing_size" -le "$MAX_LISTING_BYTES" ]] ||
      fail "archive listing exceeds its size limit: $listing"
  done
  payload_member="$stem/rozi"
  member_count=0
  exec 3<"$types"
  while IFS= read -r member || [[ -n "$member" ]]; do
    if ! IFS= read -r line <&3; then
      exec 3<&-
      fail 'archive member listings disagree; refusing to extract'
    fi
    member_count=$((member_count + 1))
    [[ "$member_count" -le "$MAX_ARCHIVE_MEMBERS" ]] ||
      fail "archive contains more than $MAX_ARCHIVE_MEMBERS members"
    [[ -n "$member" ]] || fail 'archive contains an empty member name'
    normalized="${member%/}"
    [[ -n "$normalized" ]] || fail "unsafe path in release archive: $member"
    case "$member" in
      *\\*|*//*) fail "unsafe path in release archive: $member" ;;
    esac
    case "/$normalized/" in
      */../*|*/./*) fail "unsafe path in release archive: $member" ;;
    esac
    case "$normalized" in
      "$stem"|"$stem"/*) ;;
      *) fail "archive member escapes canonical root: $member" ;;
    esac
    case "${line:0:1}" in
      -|d) ;;
      *) fail "archive contains a link or special member: $line" ;;
    esac
    printf '%s\n' "$normalized" >>"$normalized_names" ||
      fail 'could not record normalized archive member names'
    if [[ "$member" == "$payload_member" ]]; then
      [[ "${line:0:1}" == '-' ]] ||
        fail "canonical payload is not a regular file: $payload_member"
      payload_count=$((payload_count + 1))
    fi
  done <"$names"
  if IFS= read -r line <&3; then
    exec 3<&-
    fail 'archive member listings disagree; refusing to extract'
  fi
  exec 3<&-
  [[ "$payload_count" -eq 1 ]] ||
    fail "archive must contain exactly one regular payload: $payload_member"

  duplicate="$(LC_ALL=C sort "$names" | uniq -d | awk 'NF && !found { print; found=1 }')"
  [[ -z "$duplicate" ]] || fail "archive contains duplicate member: $duplicate"
  duplicate="$(LC_ALL=C sort "$normalized_names" | uniq -d | awk 'NF && !found { print; found=1 }')"
  [[ -z "$duplicate" ]] || fail "archive contains duplicate normalized member: $duplicate"

}

managed_cli() {
  local payload="$1" desktop="$2" help output
  local -a install_args=(install)
  [[ -x "$payload" ]] || fail "archive payload is not executable: $payload"
  help="$("$payload" --help 2>&1)" ||
    fail "verified archive payload could not print --help: $payload"
  grep -Eq '(^|[[:space:]])install([[:space:]]|$)' <<<"$help" ||
    fail "verified archive payload has no 'install' command; no managed files were changed"
  if [[ "$desktop" == true ]]; then
    grep -Eq '(^|[[:space:]])install --desktop([[:space:]]|$)' <<<"$help" ||
      fail 'this release predates the desktop bootstrap option. See https://rozi.tui-lipan.dev/installation#install-the-native-window'
    install_args+=(--desktop)
  fi
  if ! output="$("$payload" "${install_args[@]}" 2>&1)"; then
    output="${output#rozi: installation failed: }"
    if [[ "$output" == *'release verification error'* || "$output" == *certificate* || "$output" == *signature* ]]; then
      status_failed 'Signature' 'verification failed'
    else
      status_failed 'Install' 'activation failed'
    fi
    printf '\ninstallation failed\n' >&2
    printf '%s\n' "$output" >&2
    exit 1
  fi
  status_done 'Signature' 'Ed25519 verified'
  if [[ "$desktop" == true ]]; then
    status_done 'Install' 'Rozi application launcher'
  else
    status_active 'Install' 'activating command'
    status_done 'Install' '~/.local/bin/rozi'
  fi
}

# `rozi` as a bare word only resolves if the managed directory is on PATH, and this script
# deliberately does not edit a shell startup file. Printing `$ rozi` unconditionally handed a user
# whose PATH does not carry it a command that cannot be found, with nothing to say why.
#
# Unlike the PowerShell installer there is no persisted-versus-current distinction to report here:
# a shell's PATH comes from startup files this script neither reads nor writes, so `$PATH` is both
# the only thing it can inspect and the only thing that matters for the command just printed.
command_hint() {
  local bin="$HOME/.local/bin"
  case ":$PATH:" in
    *":$bin:"*)
      printf '  Run  %srozi%s\n' "$C_ACCENT" "$C_RESET"
      return 0
      ;;
  esac
  printf '\n'
  printf '%s!%s Not on PATH\n' "$C_WARN" "$C_RESET"
  printf '  Run     %s%s/rozi%s\n' "$C_ACCENT" "$bin" "$C_RESET"
  printf '  Add     %s%s%s\n' "$C_VIOLET" 'export PATH="$HOME/.local/bin:$PATH"' "$C_RESET"
}

install_version() {
  local version="$1" target="$2" base="$3" desktop="$4"
  local archive_name stem archive checksum temp_extract payload payload_limit_kib
  archive_name="rozi-${version}-${target}.tar.gz"
  stem="${archive_name%.tar.gz}"
  base="${base%/}"
  [[ "$base" == https://* ]] || fail 'release base URL must use HTTPS'

  temp_extract="$(mktemp -d "${TMPDIR:-/tmp}/rozi-install.XXXXXX")"
  trap 'stop_spinner; rm -rf -- "${temp_extract:-}"' EXIT
  archive="$temp_extract/$archive_name"
  checksum="$archive.sha256"
  status_active 'Download' "$archive_name"
  download_file "$base/$archive_name" "$archive" "$MAX_ARCHIVE_BYTES" "$archive_name" 1
  download_file "$base/$archive_name.sha256" "$checksum" "$MAX_CHECKSUM_BYTES" \
    "adjacent checksum for $archive_name"
  status_done 'Download' "$(format_bytes "$(file_size "$archive")")"

  # The checksum detects corruption, not authenticity.  The extracted payload performs signed
  # metadata verification before activation, but the bootstrap payload is already executing.
  status_active 'Checksum' 'verifying SHA-256'
  verify_checksum "$archive" "$checksum" "$(awk 'NF { print $1; exit }' "$checksum")"
  status_done 'Checksum' 'SHA-256 verified'
  validate_tar_members "$archive" "$stem" "$temp_extract"
  local payload_size
  payload="$(mktemp "$temp_extract/payload.XXXXXX")" ||
    fail 'could not create a temporary payload file'
  payload_limit_kib=$((MAX_ARCHIVE_BYTES / 1024))
  if ! (ulimit -f "$payload_limit_kib"; tar --no-recursion -xOzf "$archive" "$stem/rozi" >"$payload")
  then
    fail "could not extract canonical payload within its size limit: $stem/rozi"
  fi
  chmod 700 "$payload" || fail "could not mark temporary payload executable: $payload"
  [[ -f "$payload" && ! -L "$payload" && -x "$payload" ]] ||
    fail "temporary payload is not an executable regular file: $payload"
  payload_size="$(file_size "$payload")" || fail "could not stat extracted payload: $payload"
  [[ "$payload_size" =~ ^[0-9]+$ && "$payload_size" -le "$MAX_ARCHIVE_BYTES" ]] ||
    fail "extracted payload exceeds its size limit: $payload"
  local version_output version_line
  status_active 'Signature' 'verifying signed release'
  if ! version_output="$("$payload" --version 2>&1)"; then
    fail "archive payload could not report its version${version_output:+: $version_output}"
  fi
  version_line="${version_output%%$'\n'*}"
  [[ "$version_line" == "rozi $version" ]] ||
    fail "archive payload version line is not exactly: rozi $version"
  managed_cli "$payload" "$desktop"

  printf '\n'
  # The one line worth catching an eye on: the only green in the run, with the version painted
  # in the wordmark's own gradient so the result reads as the same object the banner announced.
  printf '%s%s%s %s\n' "$C_OK" '✓' "$C_RESET" "$(format_gradient "Installed $version")"
  if [[ "$desktop" == true ]]; then
    if [[ "$target" == *-apple-darwin ]]; then
      printf '  Open Rozi from Applications or Spotlight.\n'
    else
      printf '  Open Rozi from your application launcher, or run rozi-desktop.\n'
    fi
    command_hint
  else
    command_hint
  fi
  trap - EXIT
  rm -rf "$temp_extract"
}

main() {
  local version='' target base resolved_detail desktop=false
  while (($#)); do
    case "$1" in
      --version)
        (($# >= 2)) || usage_error '--version requires a value'
        version="$2"
        shift
        ;;
      --desktop)
        desktop=true
        ;;
      --help|-h)
        usage
        return 0
        ;;
      --*) usage_error "unknown option: $1" ;;
      *) usage_error "unexpected argument: $1" ;;
    esac
    shift
  done

  target="$(target_triple)"
  if [[ "$desktop" == true && "$target" != *-linux-gnu && "$target" != *-apple-darwin ]]; then
    usage_error 'desktop installation through this script requires Linux or macOS. See https://github.com/tui-lipan/rozi/releases/latest'
  fi
  require_command curl
  require_command tar
  require_command mktemp
  require_command sort
  require_command uniq
  banner
  if [[ -z "$version" ]]; then
    status_active 'Resolve' 'latest release'
    version="$(resolve_latest_version)"
    resolved_detail="latest release $version"
  else
    resolved_detail="release $version"
  fi
  validate_version "$version"
  # The Resolve row is still active and its subshell is still turning: erasing the line and writing
  # the header underneath a live spinner puts the frame and the header on the same row.
  stop_spinner
  if ((INTERACTIVE)); then
    printf '\r\033[2K'
  fi
  printf '%s  %s%s  %s%s%s\n\n' "$(format_gradient "rozi $version")" "$C_DIM" '·' "$C_VIOLET" "$target" "$C_RESET"
  status_done 'Resolve' "$resolved_detail"
  base="${ROZI_RELEASE_BASE_URL:-https://github.com/${RELEASE_REPO}/releases/download/v${version}}"
  install_version "$version" "$target" "$base" "$desktop"
}

main "$@"
