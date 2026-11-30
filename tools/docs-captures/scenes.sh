# Scenes for capture.sh. Each scene produces docs/assets/captures/<name>.webp.
# shellcheck shell=bash disable=SC2154

wide=160x45
focus=120x34

# The hero shot: an editor, Git, a system monitor, and a shell in one workspace.
scene workspace "$wide" 5000 "wait:10"

# The README and landing page demo, at a brisk pace: panes tile as they open, the layouts change, a
# pane floats and is dragged around, goes fullscreen, each sidebar opens, a theme previews, and the
# workspaces slide. It closes back to the lone editor it starts on, so the loop has no seam.
others='rozi list-panes --format json | python3 -c "import json, sys; d = sorted(p[\"id\"] for p in json.load(sys.stdin)[\"data\"] if p[\"workspace\"] == 1); print(*d[1:])"'
PROFILE=demo POSTER=5 FRAME="rozi — ~/src/rozi" GIF=assets/demo.gif clip hero "$wide" 5000 "sleep:600
run:rozi split --focus --cwd \"\$HOME/src/rozi\" lazygit >/dev/null
sleep:300
run:rozi split --focus --cwd \"\$HOME/src/rozi\" yazi >/dev/null
sleep:300
run:rozi split --focus --cwd \"\$HOME/src/rozi\" --title log 'git --no-pager log --oneline --decorate --color=always -40; exec bash' >/dev/null
sleep:1000
key:M-m
sleep:850
key:M-m
sleep:1000
key:M-t
sleep:550
float:42,13,450
float:118,13,500
float:80,31,450
sleep:350
key:M-f
sleep:1100
key:M-f
sleep:450
key:M-t
sleep:800
run:rozi run-action toggle-left-sidebar >/dev/null
sleep:1000
run:rozi run-action toggle-right-sidebar >/dev/null
sleep:1500
key:M-b
sleep:700
run:rozi run-action choose-theme >/dev/null
sleep:650
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:230
key:Up
sleep:800
key:Escape
sleep:600
key:M-2
sleep:1100
key:M-1
sleep:700
run:rozi layout set --workspace 1 dwindle >/dev/null
sleep:600
run:for id in \$($others); do rozi pane close --target \$id >/dev/null; sleep 0.25; done
sleep:1100" '[sidebar]
layout = { left = { width = 34, panel_count = 2, panels = [{ weight = 1.0, tabs = ["files"] }, { weight = 1.0, tabs = ["git"] }] }, right = { width = 34, panel_count = 2, panels = [{ weight = 1.0, tabs = ["panes"] }, { weight = 1.0, tabs = ["sessions"] }] } }'

# One workspace, six themes. Programs in panes use ANSI colors, so each theme recolors them too.
for theme in catppuccin-mocha tokyo-night gruvbox-dark nord rose-pine-dawn; do
  scene "theme-$theme" "$wide" 5000 "wait:10" "[theme]
name = \"$theme\""
done

# Pane chrome styles.
scene style-merged "$wide" 5000 "wait:10" '[pane]
border_mode = "merged"
titlebar = "integrated"
title_style = "round"'
scene style-minimal "$wide" 5000 "wait:10" '[pane]
border_mode = "dividers"
titlebar = "inset"
padding = [0, 1]
workbar_background = false'
scene style-tmux "$wide" 5000 "wait:10" '[pane]
focus_on_hover = false
border_mode = "dividers"
show_titles = false
workbar_gap = false
show_workbar = true
workbar_at_bottom = true'

# The complete example from customize.md, minus its cwd and keys.
PROFILE=web LAYOUT=master scene personalized "$wide" 5000 "wait:10" '[theme]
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
layout = { right = { width = 34, panel_count = 2, panels = [{ weight = 0.4, tabs = ["activity", "panes", "sessions"] }, { weight = 0.6, tabs = ["files", "git", "worktrees"] }] } }
tab_style = "round"'

# Layouts, from the same five panes.
for layout in dwindle master grid columns scrollable monocle; do
  PROFILE=web LAYOUT=$layout scene "layout-$layout" "$wide" 4500 "wait:10"
done

# The keybinding editor, as a four-step story.
open_keys="key:ctrl+a; type:?; wait:500; type:new pane; wait:400"
PROFILE=api scene keys-find "$focus" 4000 "$open_keys"
PROFILE=api scene keys-record "$focus" 4000 "$open_keys; key:enter; wait:400; key:ctrl+alt+n; wait:400"
PROFILE=api scene keys-conflict "$focus" 4000 "$open_keys; key:enter; wait:400; key:alt+w; wait:400"
PROFILE=api scene keys-saved "$focus" 4000 "$open_keys; key:enter; wait:400; key:ctrl+alt+n; wait:400; key:enter; wait:600"

# Overlays.
open_settings="key:ctrl+a; type:p; wait:500; type:settings; wait:300; key:enter; wait:600"
PROFILE=api scene settings "$focus" 4000 "$open_settings"
PROFILE=api scene settings-theme-preview "$focus" 4000 "$open_settings; key:enter; wait:500; type:tokyo; wait:800"
PROFILE=api scene which-key "$focus" 4000 "key:ctrl+a; wait:800"
PROFILE=api scene palette "$focus" 4000 "key:ctrl+a; type:p; wait:600"
# Panes is the third tab of the default upper panel, after Activity and Agents.
PROFILE=web scene sidebar "$wide" 4500 "key:ctrl+a; type:b; wait:600; key:ctrl+a; key:pagedown; wait:300; key:ctrl+a; key:pagedown; wait:600"
# Projects is the last tab of the default lower panel: focus it, move down, and step back to it,
# which skips Worktrees and the PR status lookup it would start.
PROFILE=web scene sidebar-projects "$wide" 4500 "key:ctrl+a; type:b; wait:600; key:ctrl+a; key:shift+b; wait:300; key:ctrl+j; wait:200; key:shift+tab; wait:600"

# Independent docks and visibility controls, using the same saved placement.
sidebar_docks='[sidebar]
startup = true
layout = { left = { width = 32, panel_count = 3, panels = [{ weight = 1.0, tabs = ["panes"] }, { weight = 1.0, tabs = ["sessions"] }, { weight = 1.0, tabs = ["activity"] }] }, right = { width = 36, panel_count = 3, panels = [{ weight = 1.0, tabs = ["files"] }, { weight = 1.0, tabs = ["git"] }, { weight = 1.0, tabs = ["worktrees"] }] } }'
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
PROFILE=web scene sidebar-commands "$focus" 4500 "key:ctrl+a; type:p; wait:300; type:sidebar; wait:400" "$sidebar_visibility"
PROFILE=web scene sidebar-keys "$focus" 4500 "key:ctrl+a; key:shift+b; type:?; wait:400" "$sidebar_visibility"
# Focus Right, return to the pane, hide Right, then focus the still-shown Left dock.
PROFILE=web scene sidebar-focus-visible "$wide" 4500 "key:ctrl+a; key:shift+b; wait:300; key:ctrl+right; wait:300; click:60,15; wait:300; key:ctrl+a; type:p; wait:300; type:right sidebar; key:enter; wait:300; key:ctrl+a; key:shift+b; wait:600" "$sidebar_visibility"
# Hide each dock separately, then restore only the one that was visible last.
PROFILE=web scene sidebar-restore "$wide" 4500 "key:ctrl+a; type:p; type:right sidebar; key:enter; wait:300; key:ctrl+a; type:p; type:left sidebar; key:enter; wait:300; key:ctrl+a; type:b; wait:600" "$sidebar_visibility"



# Recording indicators. Animations are off so the blinking dots hold steady; the long wait lets
# each start's toast expire.
run_palette() { echo "key:ctrl+a; type:p; wait:500; type:$1; wait:300; key:enter; sleep:1500"; }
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
key:C-a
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
key:C-a
key:w
sleep:1800" "[animations]
pane_open_style = \"$style\"
pane_close_style = \"$style\""
done

# Workspaces sliding past one another: 1, 2, 3, and back to 1.
PROFILE=workspaces clip workspace-switch "$wide" 6000 "sleep:700
key:C-a
key:2
sleep:1100
key:C-a
key:3
sleep:1100
key:C-a
key:1
sleep:1300"

# Real images through effects: the logo beside the live site in terminal-browser, both dimmed
# behind the palette, then the browser pane closed with particles. The settle lets the site load.
PROFILE=media POSTER=0.5 clip image-effects "$wide" 17000 "sleep:800
key:C-a
type:p
sleep:1400
key:Escape
sleep:900
key:C-a
key:w
sleep:2400
run:terminal-browser shutdown >/dev/null 2>&1 || true" '[animations]
pane_close_style = "particles"'

# Coding agents across three checkouts, grouped in Activity by repository and branch. The agents
# are sandbox/bin/fake-agent, which draws the screens the real Claude Code and Codex draw, so
# detection reads them as it reads the real programs. One stops for approval: the Agents view lists
# it first, Enter jumps to it, and Enter approves.
agents_setup='
r=$sandbox/home/src
sandbox_env git -C $r/rozi worktree add -q -b feat/sidebar-docks $r/rozi-sidebar
mkdir -p $r/shop/src/handlers
printf "[package]\nname = \"shop\"\nversion = \"0.1.0\"\n" > $r/shop/Cargo.toml
printf "pub fn orders() {}\n" > $r/shop/src/handlers/orders.rs
sandbox_env git -C $r/shop init -q -b main
sandbox_env git -C $r/shop add -A
sandbox_env git -C $r/shop -c user.name=shop -c user.email=shop@example.invalid commit -q -m "Start the shop"
'
PROFILE=agents POSTER=5.6 SETUP=$agents_setup clip agents "$wide" 5000 "sleep:900
run:touch \$HOME/.agents-go
sleep:3800
key:M-a
sleep:1300
key:Enter
sleep:1100
key:Enter
sleep:8000" '[sidebar]
startup = true
layout = { left = { width = 40, panel_count = 1, panels = [{ weight = 1.0, tabs = ["activity", "agents"] }] } }'

# Sessions on another machine. sandbox/bin/ssh stands in for ssh: the host `workbox` is this
# machine under its own home in the sandbox's remote/, so rozi probes, lists, and attaches to it
# exactly as it would over a network. Its prompt names the host. A session server starts empty, so
# the shell is split in first: the first pane has focus when a client attaches.
remote_setup='
r=$sandbox/remote
mkdir -p $r/home/src $r/config/rozi $r/state $r/cache $r/data $r/run
chmod 700 $r/run
cp -a $sandbox/home/src/rozi $r/home/src/rozi
cp $sandbox/home/.bashrc $r/home/.bashrc
cat >> $r/home/.bashrc <<'"'"'RC'"'"'
PS1=$'"'"'\\[\e[32m\\]workbox\\[\e[0m\\] \\[\e[34m\\]\\w\\[\e[0m\\] \\[\e[35m\\]❯\\[\e[0m\\] '"'"'
RC
printf "cwd = \"~/src/rozi\"\nshell = \"bash\"\n\n[updates]\ncheck = false\n" > $r/config/rozi/config.toml
ssh=$sandbox/bin/ssh
for s in api deploy; do $ssh workbox "rozi --session $s --server >/dev/null 2>&1 &"; done
sleep 1.5
$ssh workbox "rozi --session api split" >/dev/null
$ssh workbox "rozi --session api split --argv nvim src/session/remote/connect.rs" >/dev/null
$ssh workbox "rozi --session api split \"git --no-pager log --oneline --decorate --color=always -14; exec bash\"" >/dev/null
$ssh workbox "rozi --session deploy split --argv nvim Cargo.toml" >/dev/null
sleep 0.5
'
SETUP=$remote_setup POSTER=8 clip remote "$wide" 5000 "sleep:800
key:M-s
sleep:1100
key:C-r
sleep:1000
key:Enter
sleep:1800
key:Enter
sleep:2600
type:git status --short
key:Enter
sleep:1600
key:M-s
sleep:2200
key:Escape
sleep:700" '[remote]
install = "never"

[remote.hosts.workbox]
host = "workbox"'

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
b:key:C-a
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
key:C-a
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
