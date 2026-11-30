#!/usr/bin/env bash
# Usage: duo-frame.sh CLIP_A CLIP_B OUT TITLE_A TITLE_B SESSION
#
# Shows two recordings as two terminal windows side by side, each with its own title bar, both
# wired to one pill naming the session they are attached to: the picture of a shared session.
# CLIP_A and CLIP_B are frames.ffconcat listings or video files of square terminals. OUT is a
# 2560x1440 MP4 at 60 fps on the site's background, which the page shows without a frame.
set -euo pipefail
clip_a=$1 clip_b=$2 out=$3 title_a=$4 title_b=$5 session=$6
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

input() { if [[ $1 == *.ffconcat ]]; then echo "-f concat -safe 0 -i $1"; else echo "-i $1"; fi; }
font=$(fc-match -f '%{file}' 'JetBrains Mono' 2>/dev/null || fc-match -f '%{file}' monospace)
bold=$(fc-match -f '%{file}' 'JetBrains Mono:bold' 2>/dev/null || echo "$font")

# Two square terminals under their title bars, the session pill above, and the wires between.
w=2560 h=1440
win=1130 bar=56 gap=88 radius=16
side=$(((w - 2 * win - gap) / 2))
top=150
xa=$side xb=$((side + win + gap))
body=$win
bottom=$((top + bar + body))
pill_w=272 pill_h=68 pill_y=22
pill_x=$(((w - pill_w) / 2))
mid_y=$((pill_y + pill_h + (top - pill_y - pill_h) / 2))
ca=$((xa + win / 2)) cb=$((xb + win / 2)) cx=$((w / 2))

# The windows' outline, grown by $1 pixels and moved down by $2, white on black: the mask that the
# ring and the glow cut out of the brand gradient.
outline() {
  local e=$1 dy=$2
  echo "-size ${w}x${h} xc:black -fill white" \
    "-draw roundrectangle_$((xa - e)),$((top - e + dy)),$((xa + win - 1 + e)),$((bottom - 1 + e + dy)),$((radius + e)),$((radius + e))" \
    "-draw roundrectangle_$((xb - e)),$((top - e + dy)),$((xb + win - 1 + e)),$((bottom - 1 + e + dy)),$((radius + e)),$((radius + e))"
}
# The brand gradient across the canvas, rose at the top left to violet at the bottom right, shown
# through MASK at OPACITY: magick arguments for a layer.
brand() { # MASK_ARGS... -- BLUR OPACITY
  local args=() blur opacity
  while [[ $1 != -- ]]; do args+=("${1//_/ }"); shift; done
  blur=$2 opacity=$3
  printf '%s\n' "(" -size "${w}x${h}" -define gradient:angle=135 "gradient:#fd4a80-#982bf2" \
    "(" "${args[@]}" -blur "0x$blur" -evaluate multiply "$opacity" ")" \
    -alpha off -compose CopyOpacity -composite ")" -compose over -composite
}
layer() { # E DY BLUR OPACITY
  local mask
  read -r -a mask <<<"$(outline "$1" "$2")"
  brand "${mask[@]}" -- "$3" "$4"
}
mapfile -t glow_wide < <(layer 6 0 48 0.13)
mapfile -t glow_near < <(layer 0 0 16 0.21)
mapfile -t ring < <(layer 0 0 0 0.70)

# The base: the site's background; around each window a soft glow and a thin ring in the brand
# gradient, as the page draws around its other clips; the wires, the pill, and the window plates.
# The page shows the clip without a frame of its own and fades its edges, so the background matches.
magick -size "${w}x${h}" xc:'#06070f' \
  "${glow_wide[@]}" "${glow_near[@]}" "${ring[@]}" \
  -fill none -stroke 'rgba(255,79,139,0.75)' -strokewidth 4 \
  -draw "path 'M $cx,$((pill_y + pill_h)) L $cx,$((mid_y - 18)) Q $cx,$mid_y $((cx - 18)),$mid_y L $((ca + 18)),$mid_y Q $ca,$mid_y $ca,$((mid_y + 18)) L $ca,$top'" \
  -draw "path 'M $cx,$((pill_y + pill_h)) L $cx,$((mid_y - 18)) Q $cx,$mid_y $((cx + 18)),$mid_y L $((cb - 18)),$mid_y Q $cb,$mid_y $cb,$((mid_y + 18)) L $cb,$top'" \
  -stroke none -fill '#ff4f8b' \
  -draw "circle $ca,$top $((ca + 8)),$top" -draw "circle $cb,$top $((cb + 8)),$top" \
  -fill '#15121f' -stroke '#ff4f8b' -strokewidth 3 \
  -draw "roundrectangle $pill_x,$pill_y,$((pill_x + pill_w)),$((pill_y + pill_h)),$((pill_h / 2)),$((pill_h / 2))" \
  -stroke none -font "$font" -pointsize 24 -fill '#8e8aa3' -gravity northwest \
  -annotate "+$((pill_x + 52))+$((pill_y + 20))" "session" \
  -font "$bold" -pointsize 30 -fill '#f6f2fb' \
  -annotate "+$((pill_x + 52 + 7 * 15 + 18))+$((pill_y + 15))" "$session" \
  -fill '#4ade80' -draw "circle $((pill_x + 30)),$((pill_y + pill_h / 2)) $((pill_x + 37)),$((pill_y + pill_h / 2))" \
  -fill '#0f0d16' \
  -draw "roundrectangle $((xa + 2)),$((top + 2)),$((xa + win - 3)),$((bottom - 3)),$((radius - 2)),$((radius - 2))" \
  -draw "roundrectangle $((xb + 2)),$((top + 2)),$((xb + win - 3)),$((bottom - 3)),$((radius - 2)),$((radius - 2))" \
  "$work/base.png"

# The base with both window bodies cut out, laid over the clips: it rounds their corners and keeps
# the borders on top. The title bars go on a copy that sits under the clips.
magick "$work/base.png" \
  \( -size "${w}x${h}" xc:white -fill black \
     -draw "roundrectangle $((xa + 2)),$((top + 2)),$((xa + win - 3)),$((bottom - 3)),$((radius - 2)),$((radius - 2))" \
     -draw "roundrectangle $((xb + 2)),$((top + 2)),$((xb + win - 3)),$((bottom - 3)),$((radius - 2)),$((radius - 2))" \) \
  -alpha off -compose CopyOpacity -composite "$work/over.png"

title_bar() { # X TITLE
  local x=$1 title=$2 mid=$((top + bar / 2))
  magick "$work/back.png" -fill '#1a1724' -draw "rectangle $((x + 2)),$((top + 2)),$((x + win - 3)),$((top + bar - 1))" \
    -fill '#2c2639' -draw "rectangle $((x + 2)),$((top + bar - 2)),$((x + win - 3)),$((top + bar - 1))" \
    -fill '#ff5f57' -draw "circle $((x + 30)),$mid $((x + 37)),$mid" \
    -fill '#febc2e' -draw "circle $((x + 54)),$mid $((x + 61)),$mid" \
    -fill '#28c840' -draw "circle $((x + 78)),$mid $((x + 85)),$mid" \
    -font "$font" -pointsize 24 -fill '#b9b3c9' -gravity north \
    -annotate "+$((x + win / 2 - w / 2))+$((mid - 15))" "$title" "$work/back.png"
}
cp "$work/base.png" "$work/back.png"
title_bar "$xa" "$title_a"
title_bar "$xb" "$title_b"

# A square viewport is square to within a few percent, which nobody sees; filling the body exactly
# leaves no empty strip under the terminal.
fit="scale=$body:$body:flags=area"
# shellcheck disable=SC2046
ffmpeg -loglevel error -y $(input "$clip_a") $(input "$clip_b") \
  -loop 1 -i "$work/back.png" -loop 1 -i "$work/over.png" \
  -filter_complex "[0]fps=60,$fit[a];[1]fps=60,$fit[b];[2][a]overlay=$xa:$((top + bar)):shortest=1[t];[t][b]overlay=$xb:$((top + bar)):shortest=1[u];[u][3]overlay=shortest=1,format=yuv420p" \
  -c:v libx264 -preset veryslow -tune animation -crf 24 -level:v 5.1 -movflags +faststart "$out"
