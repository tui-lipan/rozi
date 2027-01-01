# Scenes for capture.sh. Each scene produces docs/assets/captures/<name>.webp.
# shellcheck shell=bash disable=SC2154

wide=160x45
focus=120x34

# Captures the landing page shows for both front ends; each also becomes desktop-<name>.
desktop_twins=" workspace theme-tokyo-night theme-rose-pine-dawn style-merged style-tmux personalized \
  hero agents sessions together graphics record-demo image-effects workspace-switch \
  pane-scale pane-slide pane-portal pane-scan pane-particles "

# The hero shot: an editor, Git, a system monitor, and a shell in one workspace.
# A program learns its pane's real size only once the clock moves, and btop needs a moment to redraw.
fit="wait:600; sleep:1500; wait:200"
scene workspace "$wide" 5000 "$fit"

# The README and landing page demo. Programs are typed into a shell one by one and tile as they open,
# the layout changes four times, a pane floats and is dragged around, and the workspaces slide.
PROFILE=solo POSTER=10.3 FRAME="rozi — ~/src/rozi" GIF=assets/demo.gif clip hero "$wide" 3500 "sleep:900
type:nvim src/layout/mod.rs
sleep:250
key:Enter
sleep:1000
key:M-Enter
sleep:450
type:yazi
sleep:200
key:Enter
sleep:1000
key:M-Enter
sleep:450
type:lazygit
sleep:200
key:Enter
sleep:1000
key:M-Enter
sleep:450
type:git log --oneline -18
sleep:200
key:Enter
sleep:1400
run:rozi layout set --workspace 1 master >/dev/null
sleep:1400
run:rozi layout set --workspace 1 grid >/dev/null
sleep:1400
run:rozi layout set --workspace 1 scrollable >/dev/null
sleep:900
key:M-h
sleep:900
key:M-h
sleep:900
key:M-h
sleep:1300
run:rozi layout set --workspace 1 dwindle >/dev/null
sleep:1300
key:M-t
sleep:550
float:40,14,600
sleep:450
float:118,14,600
sleep:450
float:80,24,600
sleep:900
key:M-t
sleep:900
key:M-2
sleep:1000
key:M-3
sleep:1000
key:M-1
sleep:1800"

# One workspace, six themes. Programs in panes use ANSI colors, so each theme recolors them too.
for theme in catppuccin-mocha tokyo-night gruvbox-dark nord rose-pine-dawn; do
  scene "theme-$theme" "$wide" 5000 "$fit" "[theme]
name = \"$theme\""
done

# Pane chrome styles.
scene style-merged "$wide" 5000 "$fit" '[pane]
border_mode = "merged"
titlebar = "integrated"
title_style = "round"'
scene style-minimal "$wide" 5000 "$fit" '[pane]
border_mode = "dividers"
titlebar = "inset"
padding = [0, 1]
workbar_background = false'
scene style-tmux "$wide" 5000 "$fit" '[pane]
focus_on_hover = false
border_mode = "dividers"
show_titles = false
workbar_gap = false
show_workbar = true
workbar_at_bottom = true'

# The desktop window's own looks: every effect, effects on floating panes only, and the plain
# terminal look. Two panes float: the focused one is solid, and the one behind it shows the code
# underneath, which only the effects do.
float_two='run:rozi pane set --target 5 --floating true --rect-fraction 0.10,0.50,0.44,0.36 >/dev/null
run:rozi pane set --target 3 --floating true --rect-fraction 0.46,0.20,0.46,0.46 >/dev/null
run:rozi focus 3 >/dev/null
sleep:1500'
PROFILE=web desktop_scene desktop-look-full "$focus" 4500 "$float_two"
PROFILE=web desktop_scene desktop-look-floating "$focus" 4500 "$float_two" '[desktop]
pane_effects = "floating"'
PROFILE=web desktop_scene desktop-look-plain "$focus" 4500 "$float_two" '[desktop]
effects = "plain"'

# The switch itself, open in each look.
find_effects='key:C-b
type:p
sleep:600
type:settings
sleep:400
key:Enter
sleep:700
type:effects
sleep:1200'
PROFILE=api desktop_scene desktop-effects-full "$focus" 4000 "$find_effects"
PROFILE=api desktop_scene desktop-effects-plain "$focus" 4000 "$find_effects" '[desktop]
effects = "plain"'

# The complete example from customize.md, minus its cwd and keys.
PROFILE=web LAYOUT=master scene personalized "$wide" 5000 "$fit" '[theme]
name = "gruvbox-dark"

[pane]
border_mode = "merged"
border_style = "thick"
float_border_style = "double"
titlebar = "border"
title_style = "round"
padding = [0, 1]
workbar_at_bottom = true
workbar_style = "round"

[workbar]
left = ["workspaces"]
right = ["layout", "clock", "session"]
clock_format = "%H:%M"

[sidebar]
startup = true
layout = { right = { width = 34, panels = [{ weight = 0.4, tabs = ["activity", "panes", "sessions"] }, { weight = 0.6, tabs = ["files", "git", "worktrees"] }] }, hidden = ["launchers", "agents", "projects"] }
tab_style = "round"'

# Layouts, from the same five panes.
for layout in dwindle master grid columns scrollable monocle; do
  PROFILE=web LAYOUT=$layout scene "layout-$layout" "$wide" 4500 "wait:10"
done

# The keybinding editor, as a four-step story.
open_keys="key:ctrl+b; type:?; wait:500; type:new pane; wait:400"
PROFILE=api scene keys-find "$focus" 4000 "$open_keys"
PROFILE=api scene keys-record "$focus" 4000 "$open_keys; key:enter; wait:400; key:ctrl+alt+n; wait:400"
PROFILE=api scene keys-conflict "$focus" 4000 "$open_keys; key:enter; wait:400; key:alt+w; wait:400"
PROFILE=api scene keys-saved "$focus" 4000 "$open_keys; key:enter; wait:400; key:ctrl+alt+n; wait:400; key:enter; wait:600"

# Overlays.
open_settings="key:ctrl+b; type:p; wait:500; type:settings; wait:300; key:enter; wait:600"
PROFILE=api scene settings "$focus" 4000 "$open_settings"
PROFILE=api scene settings-theme-preview "$focus" 4000 "$open_settings; key:enter; wait:500; type:tokyo; wait:800"
PROFILE=api scene which-key "$focus" 4000 "key:ctrl+b; wait:800"
PROFILE=api scene palette "$focus" 4000 "key:ctrl+b; type:p; wait:600"
# Panes is the third tab of the default upper panel, after Agents and Activity.
PROFILE=web scene sidebar "$wide" 4500 "key:ctrl+b; type:b; wait:600; key:ctrl+b; key:shift+b; wait:300; key:tab; wait:300; key:tab; wait:300; key:esc; wait:600"
# Projects is the last tab of the default lower panel: focus it, move down, and step back to it,
# which skips Worktrees and the PR status lookup it would start.
PROFILE=web scene sidebar-projects "$wide" 4500 "key:ctrl+b; type:b; wait:600; key:ctrl+b; key:shift+b; wait:300; key:ctrl+j; wait:200; key:shift+tab; wait:600"

# Independent docks and visibility controls, using the same saved placement.
sidebar_docks='[sidebar]
startup = true
layout = { left = { width = 32, panels = [{ weight = 1.0, tabs = ["panes"] }, { weight = 1.0, tabs = ["sessions"] }, { weight = 1.0, tabs = ["activity"] }] }, right = { width = 36, panels = [{ weight = 1.0, tabs = ["files"] }, { weight = 1.0, tabs = ["git"] }, { weight = 1.0, tabs = ["worktrees"] }] } }'
PROFILE=web scene sidebar-docks "$wide" 4500 "wait:600" "$sidebar_docks"
sidebar_visibility=${sidebar_docks/left =/hidden = [\"sessions\", \"git\", \"worktrees\"], left =}
# A panel body accepts a tab even when its bar is empty.
PROFILE=web clip sidebar-body-transfer "$wide" 4500 "mouse:down,5,0
mouse:drag,5,20
sleep:700
mouse:drag,130,20
sleep:700
mouse:drag,5,5
sleep:700
mouse:drag,130,35
sleep:700
mouse:drag,130,20
sleep:700
mouse:up,130,20
sleep:700
run:rozi capture-ui --render png --output '$preview/sidebar-body-transfer-release.png' >/dev/null" "$sidebar_visibility"
PROFILE=web scene sidebar-manager "$focus" 4500 "$open_settings; type:sidebar tabs; key:enter; wait:500" "$sidebar_visibility"
PROFILE=web scene sidebar-manager-compact 80x24 4500 "$open_settings; type:sidebar tabs; key:enter; wait:500" "$sidebar_visibility"
PROFILE=web scene sidebar-settings "$focus" 4500 "$open_settings; type:sidebar; wait:400" "$sidebar_visibility"
PROFILE=web scene sidebar-panels "$focus" 4500 "$open_settings; type:left panels; key:enter; wait:400" "$sidebar_visibility"
PROFILE=web scene sidebar-startup "$focus" 4500 "$open_settings; type:open at startup; key:enter; wait:400" "$sidebar_visibility"
PROFILE=web scene sidebar-commands "$focus" 4500 "key:ctrl+b; type:p; wait:300; type:sidebar; wait:400" "$sidebar_visibility"
PROFILE=web scene sidebar-keys "$focus" 4500 "key:ctrl+b; key:shift+b; type:?; wait:400" "$sidebar_visibility"
# Focus Right, return to the pane, hide Right, then focus the still-shown Left dock.
PROFILE=web scene sidebar-focus-visible "$wide" 4500 "key:ctrl+b; key:shift+b; wait:300; key:ctrl+right; wait:300; click:60,15; wait:300; key:ctrl+b; type:p; wait:300; type:right sidebar; key:enter; wait:300; key:ctrl+b; key:shift+b; wait:600" "$sidebar_visibility"
# Hide each dock separately, then restore only the one that was visible last.
PROFILE=web scene sidebar-restore "$wide" 4500 "key:ctrl+b; type:p; type:right sidebar; key:enter; wait:300; key:ctrl+b; type:p; type:left sidebar; key:enter; wait:300; key:ctrl+b; type:b; wait:600" "$sidebar_visibility"



# Recording indicators. Animations are off so the blinking dots hold steady; the long wait lets
# each start's toast expire.
run_palette() { echo "key:ctrl+b; type:p; wait:500; type:$1; wait:300; key:enter; sleep:1500"; }
steady='[animations]
enabled = false'
start_pane="key:alt+l; wait:300; $(run_palette 'start pane recording')"
start_ui=$(run_palette 'start ui recording')
PROFILE=api scene recording-pane "$focus" 4000 "$start_pane; wait:8000" "$steady"
PROFILE=api scene recording-ui "$focus" 4000 "$start_ui; wait:8000" "$steady"
PROFILE=api scene recording-fullscreen "$focus" 4000 "$start_pane; $start_ui; key:alt+f; wait:8000" "$steady"

# Inside a recording of the whole UI: a palette screenshot of the editor, an image in the shell,
# then a pane recording started, marked, and stopped from that shell.
PROFILE=api POSTER=13.8 clip record-demo "$focus" 5000 "
sleep:800
key:C-b
sleep:150
type:p
sleep:600
type:screenshot pane
sleep:500
key:Enter
sleep:2000
key:M-l
sleep:600
type:icat assets/logo.png 20 9
sleep:300
key:Enter
sleep:1200
type:rozi record start --output ~/demo.rozirec
sleep:300
key:Enter
sleep:1400
type:rozi record mark 'logo shown'
sleep:300
key:Enter
sleep:1400
type:rozi record stop
sleep:300
key:Enter
sleep:2000" '[capture]
dir = "~/shots"'

sessions_setup='
for s in api docs infra; do rozi --session "$s" --server >/dev/null 2>&1 & done
sleep 1.5
rozi --session api split >/dev/null 2>&1 || true
rozi --session api split >/dev/null 2>&1 || true
rozi --session docs split >/dev/null 2>&1 || true
rozi --session infra split >/dev/null 2>&1 || true
rozi --session infra split >/dev/null 2>&1 || true
sleep 0.5
'
STARTUP=picker SETUP=$sessions_setup scene session-picker "$focus" 3000 "wait:400"

# Pane open and close styles, one clip each. The pane that opens shows a full source file, so the
# closing effect has something to carry.
for style in scale slide portal scan particles; do
  PROFILE=api clip "pane-$style" "$focus" 5000 "sleep:500
run:rozi split --focus --argv nvim \"\$HOME/src/rozi/src/layout/geometry.rs\" >/dev/null
sleep:1600
key:C-b
key:w
sleep:1800" "[animations]
pane_open_style = \"$style\"
pane_close_style = \"$style\""
done

# Workspaces sliding past one another: 1, 2, 3, and back to 1.
PROFILE=workspaces clip workspace-switch "$wide" 6000 "sleep:700
key:C-b
key:2
sleep:1100
key:C-b
key:3
sleep:1100
key:C-b
key:1
sleep:1300"

# Real images through effects: the logo beside the live site in terminal-browser, both dimmed
# behind the palette, then the browser pane closed with particles. The settle lets the site load.
PROFILE=media POSTER=0.5 clip image-effects "$wide" 17000 "sleep:800
key:C-b
type:p
sleep:1400
key:Escape
sleep:900
key:C-b
key:w
sleep:2400
run:terminal-browser shutdown >/dev/null 2>&1 || true" '[animations]
pane_close_style = "particles"'

# Coding agents across three checkouts: two real Claude Code and a real opencode, with your logins,
# so this clip runs only when named. One Claude stops for approval: the Agents view lists it first,
# Enter jumps to it, and Enter approves. It then asks the other Claude to check its work through
# `rozi agents ask`, and Agent conversations shows the exchange. PACE speeds up the waits
# and starts the clip once all three have their prompt, past any notice an agent opens with.
agents_setup='
r=$sandbox/home/src
sandbox_env git -C $r/rozi worktree add -q -b feat/agent-handoffs $r/rozi-handoffs
git clone -q --depth 1 https://github.com/tui-lipan/tui-lipan $r/tui-lipan
'
# Accept the folder trust dialogs and close an update notice, then wait for three empty prompts.
agents_ready='run:for i in 0 1; do for key in Down Enter; do rozi send-keys --target $(stage pane $i) $key >/dev/null; sleep 0.3; done; done
run:rozi send-keys --target $(stage pane 2) Escape >/dev/null
sleep:6000'
if [[ $only == *agents\ * ]]; then
  PROFILE=agents POSTER=4.9 SETUP=$agents_setup READY=$agents_ready \
    PACE="start=0 prompts=0 working=1.7 blocked=4.7 approved=3 asked=2.8 delivered=2.3 answered=1.3 told=6.5" \
    clip agents "$wide" 9000 'run:stage mark start
sleep:800
run:stage mark prompts
run:rozi agents prompt --target $(stage pane 0) "Read src/layout/tiling.rs and explain in three short bullets how dwindle places a new pane. Do not edit files." >/dev/null
sleep:300
run:rozi agents prompt --target $(stage pane 2) "Read README.md and summarize this framework in three short bullets. Do not edit files." >/dev/null
sleep:300
run:rozi agents prompt --target $(stage pane 1) "Create NOTES.md with your Write tool: one line on what rozi is. Once it is saved, ask the Claude agent working in ~/src/rozi to check it, with \`rozi agents ask --wait\`, and tell me its verdict in one line." >/dev/null
sleep:300
run:stage mark working
run:rozi agents wait --target $(stage pane 1) --until blocked --timeout 90s >/dev/null
run:stage mark blocked
sleep:1800
key:M-a
sleep:1100
key:Home
sleep:600
key:Enter
sleep:1100
key:Enter
run:stage mark approved
run:stage request queued active answered
run:stage mark asked
run:stage request active answered
sleep:1500
run:stage mark delivered
run:stage request answered
run:stage mark answered
run:rozi agents wait --target $(stage pane 1) --until quiescent --timeout 60s >/dev/null
run:stage mark told
sleep:1500
run:rozi run-action agent-conversations >/dev/null
sleep:1300
key:Enter
sleep:3600
run:stage mark end' '[sidebar]
startup = true
layout = { left = { width = 40, panels = [{ weight = 1.0, tabs = ["agents", "activity"] }] }, hidden = ["launchers", "panes", "sessions", "files", "git", "worktrees", "projects"] }'
fi

# Sessions on another machine. sandbox/bin/ssh stands in for ssh: the host `workbox` is this
# machine under its own home in the sandbox's remote/, so rozi probes, lists, and attaches to it
# exactly as it would over a network. rozi knows the host only from ~/.ssh/config. The three
# sessions look nothing alike: `live` is on screen, `backend` is on the host, and `notes` was saved
# by a server that was then killed, so it lists as one to restore. The wait lets it autosave.
sessions_clip_setup='
r=$sandbox/home/src/rozi
mkdir -p -m 700 $sandbox/home/.ssh
printf "Host workbox\n  HostName workbox\n" > $sandbox/home/.ssh/config
sed -i "s/^resurrect = false/resurrect = true/" $sandbox/config/rozi/config.toml
(rozi --session notes --server >/dev/null 2>&1 &)
sleep 2
rozi --session notes split --cwd $r --argv yazi >/dev/null
rozi --session notes split --cwd $r --argv nvim README.md >/dev/null
rozi --session notes split --cwd $r "bat --style=plain --color=always --paging=never --theme=ansi docs/getting-started.md | head -60; exec bash" >/dev/null
rozi --session notes layout set --workspace 1 columns >/dev/null

m=$sandbox/remote
mkdir -p $m/home/src $m/config/rozi $m/state $m/cache $m/data $m/run
chmod 700 $m/run
cp -a $r $m/home/src/api
cp -r $sandbox/config/nvim $sandbox/config/btop $sandbox/config/lazygit $m/config/
cp $sandbox/home/.bashrc $m/home/.bashrc
cat >> $m/home/.bashrc <<'"'"'RC'"'"'
PS1=$'"'"'\\[\e[32m\\]workbox\\[\e[0m\\] \\[\e[34m\\]\\w\\[\e[0m\\] \\[\e[35m\\]❯\\[\e[0m\\] '"'"'
RC
printf "cwd = \"~/src/api\"\nshell = \"bash\"\n\n[updates]\ncheck = false\n" > $m/config/rozi/config.toml
ssh=$sandbox/bin/ssh
for s in backend deploy; do $ssh workbox "rozi --session $s --server >/dev/null 2>&1 &"; done
sleep 1.5
$ssh workbox "rozi --session backend split --argv lazygit" >/dev/null
$ssh workbox "rozi --session backend split \"git --no-pager log --graph --oneline --decorate --color=always -16; exec bash\"" >/dev/null
$ssh workbox "rozi --session backend layout set --workspace 1 columns" >/dev/null
$ssh workbox "rozi --session deploy split --argv nvim Cargo.toml" >/dev/null
sleep 32
for pid in $(pgrep -f -- "--session notes"); do
  grep -qz "XDG_RUNTIME_DIR=$sandbox/run" /proc/$pid/environ && kill -9 $pid
done
sleep 1
'
PROFILE=live SETUP=$sessions_clip_setup POSTER=4.3 clip sessions "$wide" 6000 "sleep:1300
key:M-s
sleep:900
type:workbox
sleep:900
key:Enter
sleep:1500
key:Enter
sleep:3300
key:M-s
sleep:700
key:BTab
sleep:500
type:notes
sleep:800
key:Enter
sleep:3500" '[remote]
install = "never"'

# Two people on one session. alice attaches first and controls the layout; bob follows in his own
# window and theme. alice opens a pane and runs a command, and both windows show it; bob moves his
# own focus to that pane and types into it, then takes control and changes the layout, which
# alice's window follows.
together_setup='
rozi --session dev --server >/dev/null 2>&1 &
sleep 1.5
rozi --session dev split --argv nvim src/layout/mod.rs >/dev/null
rozi --session dev split >/dev/null
sleep 0.5
'
SETUP=$together_setup POSTER=12.5 duo together 80x40 2500 "sleep:1000
a:key:M-Enter
sleep:1200
a:type:git --no-pager log --oneline -6
a:key:Enter
sleep:1600
b:key:M-j
sleep:900
b:type:git status --short
b:key:Enter
sleep:2000
b:key:C-b
b:type:g
sleep:2200
b:key:M-m
sleep:3000" "alice — rozi sessions attach dev" "bob — rozi sessions attach dev --follow" "" '[theme]
name = "ayu-dark"'

# Real pixels in a pane: the rozi logo as an image beside the live website in terminal-browser. The
# page scrolls, both pictures dim behind the command palette, and the browser fills the screen and
# renders again at the new size. The logo pane is never hidden and shown again, which re-shows its
# image at a lower resolution. The settle lets the site load.
PROFILE=media POSTER=3.2 clip graphics "$wide" 17000 "sleep:900
key:PageDown
sleep:1100
key:PageDown
sleep:1300
key:C-b
type:p
sleep:1500
key:Escape
sleep:800
key:PageUp
sleep:1200
key:M-f
sleep:2200
key:PageDown
sleep:1500
key:PageDown
sleep:1600
run:terminal-browser shutdown >/dev/null 2>&1 || true"
