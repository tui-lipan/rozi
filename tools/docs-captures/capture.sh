#!/usr/bin/env bash
# Regenerates the documentation screenshots in docs/assets/captures/.
#
# Usage: tools/docs-captures/capture.sh [scene-name ...]
#
# A scene listed in `desktop_twins` (scenes.sh) is captured twice: as NAME in a terminal and as
# desktop-NAME in a rozi-desktop window. Name either one to capture it alone.
#
# Every scene runs the real rozi binary headlessly in a throwaway sandbox with its own HOME and XDG
# directories, so nothing touches your config, sessions, or shell history. See README.md.
set -euo pipefail

repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
here=$repo/tools/docs-captures
out=${OUT:-$repo/docs/assets/captures}
# Full-quality PNGs, kept outside the repository for reviewing a run.
preview=${PREVIEW:-/tmp/rzc-preview}
# A release build: a debug build paints too slowly for clips, and images drag it down further.
bin=$repo/target/release/rozi
desktop_bin=$repo/target/release/rozi-desktop
# Unix socket paths are short-limited, so the sandbox lives directly under /tmp.
sandbox=${SANDBOX:-/tmp/rzc}
base=/tmp/rzc-base
only=" $* "

for tool in nvim lazygit btop yazi eza bat bash git magick ffmpeg python3; do
  command -v "$tool" >/dev/null || { echo "missing required tool: $tool" >&2; exit 1; }
done

# The desktop window is filmed in a private sway desktop, so those captures need Linux.
desktop=yes
for tool in sway swaymsg grim wf-recorder wtype; do
  command -v "$tool" >/dev/null || { desktop=; echo "no $tool: skipping desktop captures" >&2; break; }
done

if [[ -z ${SKIP_BUILD:-} ]]; then
  cargo build --quiet --release --features ui-snapshot --manifest-path "$repo/Cargo.toml"
  [[ -z $desktop ]] || cargo build --quiet --release --manifest-path "$repo/desktop/Cargo.toml" \
    --target-dir "$repo/target"
fi
mkdir -p "$out"

if [[ ! -d $base/.git ]]; then
  # Made aside and moved into place, so runs started together do not build it over each other.
  clone=$(mktemp -d "$base.XXXXXX")
  git clone --quiet --depth 40 "file://$repo" "$clone"
  # Captures show the checkout's branch; keep it the same whichever branch they run from, and drop
  # the clone's remote and source branch so `git log` decorations do not name them either.
  source_branch=$(git -C "$clone" branch --show-current)
  git -C "$clone" checkout --quiet -B master
  [[ $source_branch == master ]] || git -C "$clone" branch --quiet -D "$source_branch"
  git -C "$clone" remote remove origin
  git -C "$clone" config user.name "rozi docs"
  git -C "$clone" config user.email docs@example.invalid
  # A rename onto a finished checkout fails, which leaves the run that got there first its copy.
  python3 -c 'import os, sys; os.rename(*sys.argv[1:])' "$clone" "$base" 2>/dev/null || rm -rf "$clone"
fi

sandbox_env() {
  env -i \
    PATH="$sandbox/bin:$PATH" LANG=C.UTF-8 TERM=xterm-256color COLORTERM=truecolor \
    HOME="$sandbox/home" XDG_CONFIG_HOME="$sandbox/config" XDG_STATE_HOME="$sandbox/state" \
    XDG_CACHE_HOME="$sandbox/cache" XDG_DATA_HOME="$sandbox/data" XDG_RUNTIME_DIR="$sandbox/run" \
    "$@"
}

stop_sessions() {
  local names session
  names=$(sandbox_env "$bin" sessions list --format json 2>/dev/null |
    python3 -c 'import json, sys; print(" ".join(s["name"] for s in json.load(sys.stdin)))' || true)
  for session in $names; do
    sandbox_env "$bin" sessions kill "$session" >/dev/null 2>&1 || true
  done
  # Sessions on the stand-in remote host (sandbox/bin/ssh), which live under the sandbox's remote/.
  [[ -d $sandbox/remote ]] || return 0
  names=$("$sandbox/bin/ssh" workbox "rozi sessions list --format json" 2>/dev/null |
    python3 -c 'import json, sys; print(" ".join(s["name"] for s in json.load(sys.stdin)))' || true)
  for session in $names; do
    "$sandbox/bin/ssh" workbox "rozi sessions kill $session" >/dev/null 2>&1 || true
  done
}

prepare_sandbox() {
  stop_sessions
  rm -rf "$sandbox"
  mkdir -p "$sandbox"/{bin,config/rozi,state,cache,data,run,home/src}
  chmod 700 "$sandbox/run"
  # The agents clip is no first visit: keep the extension suggestion out of the pictures.
  mkdir -m 700 "$sandbox/state/rozi"
  touch "$sandbox/state/rozi/agent-extension-hint-"{claude,codex,antigravity}
  # A `rozi` typed in a pane runs this build, not an installed one.
  ln -s "$bin" "$sandbox/bin/rozi"
  ln -s "$desktop_bin" "$sandbox/bin/rozi-desktop"
  cp "$here/sandbox/bin/"* "$sandbox/bin/"
  cp -a "$base" "$sandbox/home/src/rozi"
  cp -r "$here/sandbox/nvim" "$here/sandbox/btop" "$here/sandbox/lazygit" "$sandbox/config/"
  cp -r "$here/sandbox/profiles" "$sandbox/config/rozi/"
  cp "$here/sandbox/home/.bashrc" "$sandbox/home/"
  bash "$here/sandbox/demo-change.sh" "$sandbox/home/src/rozi"
}

# Whether this run covers the capture NAME.
wanted() { [[ $only == "  " || $only == *" $1 "* ]]; }
# Whether NAME has a desktop twin and this run covers it.
wanted_desktop() { [[ -n $desktop && $desktop_twins == *" $1 "* ]] && wanted "desktop-$1"; }

# [VAR=value ...] scene NAME VIEWPORT SETTLE_MS SCRIPT [EXTRA_CONFIG]
#
# SCRIPT is a TUI_LIPAN_SNAPSHOT_SCRIPT run after the workspace has settled; use `sleep:` for steps
# that wait on a program and `wait:` for rozi's own animations. EXTRA_CONFIG is appended to the
# generated config.toml, so it must not repeat `[session]` or `[profile]`.
#
# Optional variables:
#   PROFILE  profile launched at startup (default `dev`); STARTUP overrides `[session] startup`
#   LAYOUT   replaces the layout of the profile's first workspace
#   SETUP    shell code run before launch; its `rozi` function runs the sandboxed binary
scene() {
  local name=$1 viewport=$2 settle=$3 script=$4 extra=${5:-}
  # A twin shows the settled workspace: the snapshot script's steps have no counterpart there.
  if wanted_desktop "$name"; then
    prepare_scene "$(desktop_config "$extra")"
    desk "$viewport" "$settle" "" "$sandbox/shot.png" - -- "$desktop_bin"
    save_still "desktop-$name"
  fi
  wanted "$name" || return 0
  prepare_scene "$(without_session_portal "$extra")"

  sandbox_env \
    TUI_LIPAN_SNAPSHOT="$sandbox/shot.png" \
    TUI_LIPAN_SNAPSHOT_VIEWPORT="$viewport" \
    TUI_LIPAN_SNAPSHOT_SETTLE_MS="$settle" \
    TUI_LIPAN_SNAPSHOT_SCRIPT="$script" \
    TUI_LIPAN_SNAPSHOT_ADVANCE_MS=1000 \
    timeout 120 "$bin" >"$sandbox/run.log" 2>&1 || { cat "$sandbox/run.log" >&2; exit 1; }
  stop_sessions
  save_still "$name"
}

# [VAR=value ...] desktop_scene NAME VIEWPORT SETTLE_MS STEPS [EXTRA_CONFIG]
#
# A still of the rozi-desktop window alone, for what only it can show. STEPS use desk.py's syntax.
desktop_scene() {
  local name=$1 viewport=$2 settle=$3 steps=$4 extra=${5:-}
  [[ -n $desktop ]] && wanted "$name" || return 0
  prepare_scene "$(desktop_config "$extra")"
  desk "$viewport" "$settle" "$steps" "$sandbox/shot.png" - -- "$desktop_bin"
  save_still "$name"
}

# Writes the sandbox's shot.png as NAME.webp, and keeps it for review.
save_still() {
  magick "$sandbox/shot.png" -resize 1920x -quality 90 -define webp:method=6 "$out/$1.webp"
  mkdir -p "$preview"
  cp "$sandbox/shot.png" "$preview/$1.png"
  echo "captured $1"
}

# desk VIEWPORT SETTLE_MS STEPS SHOT RECORDING -- COMMAND [-- COMMAND_B]
#
# desk.py on a desktop the size of a terminal of VIEWPORT: clip.py's cells are 16x32 pixels at
# scale 2, and the twin of a picture must have its shape.
desk() {
  local viewport=$1
  shift
  sandbox_env timeout 300 python3 "$here/desk.py" \
    "$((${viewport%x*} * 16))x$((${viewport#*x} * 32))" 2 "$@" \
    >"$sandbox/run.log" 2>&1 || { cat "$sandbox/run.log" >&2; exit 1; }
  stop_sessions
}

# EXTRA_CONFIG plus what a desktop twin needs: cells of 8x16 logical pixels, so both front ends show
# the same text in the same place and only their chrome differs.
desktop_config() {
  printf '%s\n\n[desktop.font]\nfamily = "JetBrainsMono Nerd Font"\nsize = 10\nadjust_cell_height = -1.5\n' "$1"
}

# [VAR=value ...] clip NAME VIEWPORT SETTLE_MS STEPS [EXTRA_CONFIG]
#
# Runs rozi in a real terminal of VIEWPORT, records the whole UI with `rozi record start ui` while
# clip.py plays STEPS in real time, and encodes the recording as NAME.mp4 with a NAME-poster.webp.
# STEPS use clip.py's syntax. The variables are those of `scene`, plus POSTER, the second of the
# clip shown before it plays (default: its last frame); FRAME, a window title that records the MP4
# as a terminal window with frame.sh; and GIF, a repository path that also receives the clip as a
# GIF of that window with its shadow and glow. READY holds steps played before the recording starts.
# PACE fits the recording to a fixed timeline with pace.py, for programs that take their own time;
# its STEPS then place the marks with `run:stage mark NAME`, the last of them as the last step.
clip() {
  local name=$1 viewport=$2 settle=$3 steps=$4 extra=${5:-}
  if wanted_desktop "$name"; then
    prepare_scene "$(desktop_config "$extra")"
    desk "$viewport" "$settle" "${READY:-}
record:
$steps" - "$sandbox/clip.mkv" -- "$desktop_bin"
    paced "desktop-$name" "$sandbox/clip.mkv"
    FRAME=${FRAME:+rozi-desktop — ~/src/rozi} encode_clip "desktop-$name" "$take"
  fi
  wanted "$name" || return 0
  prepare_scene "$extra"

  local rec=$sandbox/clip.rozirec frames=$sandbox/frames
  sandbox_env timeout 300 python3 "$here/clip.py" "$sandbox/terminal" \
    "${viewport%x*}" "${viewport#*x}" "$settle" \
    "${READY:-}
run:rozi record start ui --max-fps 60 --hide-indicator --output $rec >/dev/null
$steps
run:rozi record stop --ui >/dev/null" -- "$bin" \
    >"$sandbox/run.log" 2>&1 || { cat "$sandbox/run.log" >&2; exit 1; }
  stop_sessions

  sandbox_env "$bin" record export "$rec" --to png-frames "$frames" --scale 2 >"$sandbox/run.log" 2>&1 ||
    { cat "$sandbox/run.log" >&2; exit 1; }
  paced "$name" "$frames/frames.ffconcat"
  encode_clip "$name" "$take"
  if [[ -n ${GIF:-} ]]; then
    "$here/frame.sh" "$frames/frames.ffconcat" "$repo/$GIF" "${FRAME:-rozi}"
  fi
}

# paced NAME SOURCE: sets `take` to the source to encode, which is SOURCE or SOURCE fitted to PACE.
# The unfitted take stays in the preview directory: filming real agents again costs usage.
paced() {
  take=$2
  [[ -n ${PACE:-} ]] || return 0
  local raw=$preview/$1-take.mkv input=(-i "$2")
  [[ $2 == *.ffconcat ]] && input=(-f concat -safe 0 -i "$2")
  mkdir -p "$preview"
  ffmpeg -loglevel error -y "${input[@]}" -vf fps=60 -c:v libx264rgb -preset ultrafast -crf 4 "$raw"
  cp "$sandbox/home/.marks" "$preview/$1-take.marks"
  take=$sandbox/paced.mkv
  "$here/pace.py" "$raw" "$preview/$1-take.marks" "$PACE" "$take"
}

# encode_clip NAME SOURCE: a clip's MP4 from a frames.ffconcat or a video file, and its poster.
encode_clip() {
  local name=$1 source=$2 input=(-i "$2")
  [[ $source == *.ffconcat ]] && input=(-f concat -safe 0 -i "$source")
  if [[ -n ${FRAME:-} ]]; then
    "$here/frame.sh" "$source" "$out/$name.mp4" "$FRAME"
  else
    # Constant 60 fps at level 5.1, which browsers hardware-decode. Variable rate lets
    # one short gap advertise thousands of frames a second, and the motion then stutters.
    ffmpeg -loglevel error -y "${input[@]}" \
      -vf "pad=ceil(iw/2)*2:ceil(ih/2)*2,fps=60" -c:v libx264 -preset veryslow -tune animation -crf 24 \
      -pix_fmt yuv420p -level:v 5.1 -movflags +faststart "$out/$name.mp4"
  fi
  save_clip "$name"
}

# Writes NAME.mp4's poster, and keeps both for review.
save_clip() {
  local name=$1
  if [[ -n ${POSTER:-} ]]; then
    ffmpeg -loglevel error -y -ss "$POSTER" -i "$out/$name.mp4" -frames:v 1 "$sandbox/poster.png"
  else
    ffmpeg -loglevel error -y -sseof -0.1 -i "$out/$name.mp4" -frames:v 1 -update 1 "$sandbox/poster.png"
  fi
  magick "$sandbox/poster.png" -quality 90 -define webp:method=6 "$out/$name-poster.webp"
  mkdir -p "$preview"
  cp "$out/$name.mp4" "$preview/"
  cp "$sandbox/poster.png" "$preview/$name-poster.png"
  echo "recorded $name"
}

# A still frame is taken on a frozen clock, so the session portal never gets past its first, empty
# frame and the capture comes out blank. Scenes therefore switch it off, adding the key to the
# scene's own `[animations]` table when it has one. Clips play in real time and keep the portal.
without_session_portal() {
  local extra=$1
  if [[ $extra == *"[animations]"* ]]; then
    printf '%s\n' "${extra/\[animations\]/[animations]
session = \"off\"}"
  else
    printf '%s\n\n[animations]\nsession = "off"\n' "$extra"
  fi
}

# Fresh sandbox, the profile, config.toml with EXTRA_CONFIG, and SETUP, for `scene` and `clip`.
prepare_scene() {
  local extra=$1
  local profile=${PROFILE:-dev} startup=${STARTUP:-profile}
  prepare_sandbox
  if [[ -n ${LAYOUT:-} ]]; then
    sed -i "0,/^layout = .*/s//layout = \"$LAYOUT\"/" "$sandbox/config/rozi/profiles/$profile.toml"
  fi
  cat >"$sandbox/config/rozi/config.toml" <<EOF
cwd = "~/src/rozi"
shell = "bash"

[session]
startup = "$startup"
resurrect = false

[profile]
default = "$profile"

[updates]
check = false

$extra
EOF
  if [[ -n ${SETUP:-} ]]; then
    bash -c "$(declare -f sandbox_env); bin=$bin; sandbox=$sandbox; rozi() { sandbox_env \"\$bin\" \"\$@\"; }; $SETUP"
  fi
}

# [VAR=value ...] duo NAME VIEWPORT SETTLE_MS STEPS TITLE_A TITLE_B [EXTRA_CONFIG] [CONFIG_B]
#
# Two rozi clients side by side on one session, for a clip of a shared session. duo.py runs window
# A as `rozi sessions attach $SESSION` and window B as the same with `--follow`, each in a pane of
# VIEWPORT, and records both panes. B reads its own config directory: the scene's config.toml with
# CONFIG_B appended, so the two can differ in theme. STEPS use duo.py's syntax, with `a:` or `b:`
# in front of a step for one window. duo-frame.sh draws the two as windows titled TITLE_A and
# TITLE_B, wired to one pill naming the session, in a 2560x1440 MP4 with a poster. Use a square
# VIEWPORT such as 80x40. SETUP must start the session named by SESSION (default `dev`); POSTER
# is as in `clip`.
duo() {
  local name=$1 viewport=$2 settle=$3 steps=$4 title_a=$5 title_b=$6 extra=${7:-} config_b=${8:-}
  local session=${SESSION:-dev} config_b_dir=$sandbox/config-b work=$sandbox/duo side
  prepare_duo() {
    prepare_scene "$1"
    mkdir -p "$config_b_dir" "$work"
    cp -r "$sandbox/config/." "$config_b_dir/"
    printf '\n%s\n' "$config_b" >>"$config_b_dir/rozi/config.toml"
  }
  if wanted_desktop "$name"; then
    prepare_duo "$(desktop_config "$extra")"
    # Both windows share one desktop, each filling its half.
    desk "$((${viewport%x*} * 2))x${viewport#*x}" "$settle" "$steps" - "$work/both.mkv" \
      -- "$desktop_bin" sessions attach "$session" \
      -- env XDG_CONFIG_HOME="$config_b_dir" "$desktop_bin" sessions attach "$session" --follow
    for side in a b; do
      ffmpeg -loglevel error -y -i "$work/both.mkv" -c:v libx264 -preset ultrafast -crf 6 \
        -vf "crop=iw/2:ih:$([[ $side == a ]] && echo 0 || echo iw/2):0" "$work/$side.mkv"
    done
    "$here/duo-frame.sh" "$work/a.mkv" "$work/b.mkv" "$out/desktop-$name.mp4" \
      "${title_a%% *} — rozi-desktop" "${title_b%% *} — rozi-desktop" "$session"
    save_clip "desktop-$name"
  fi
  wanted "$name" || return 0
  prepare_duo "$extra"
  sandbox_env timeout 300 python3 "$here/duo.py" "$sandbox/terminal" \
    "${viewport%x*}" "${viewport#*x}" "$settle" "$steps" "$work/a.rozirec" "$work/b.rozirec" \
    -- "$bin" sessions attach "$session" \
    -- env XDG_CONFIG_HOME="$config_b_dir" "$bin" sessions attach "$session" --follow \
    >"$sandbox/run.log" 2>&1 || { cat "$sandbox/run.log" >&2; exit 1; }
  stop_sessions

  for side in a b; do
    sandbox_env "$bin" record export "$work/$side.rozirec" --to png-frames "$work/$side" --scale 2 \
      >/dev/null 2>&1
  done

  "$here/duo-frame.sh" "$work/a/frames.ffconcat" "$work/b/frames.ffconcat" "$out/$name.mp4" \
    "$title_a" "$title_b" "$session"
  save_clip "$name"
}

source "$here/scenes.sh"
stop_sessions
rm -rf "$sandbox"
