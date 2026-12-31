# Layouts and panes

This page covers how to open, arrange, and resize panes, how each layout places them, and how
workspaces, floating panes, popups, and the scratchpad fit around the layout. For what panes,
workspaces, and layouts are, see [Core concepts](core-concepts.md#panes-workspaces-and-layouts).

Each workspace has its own layout. The default is Dwindle. Press `Ctrl+B`, then `m` to cycle
layouts, or use the `M` command key to open **Layouts**, which previews each one. Press `Ctrl+F` in
**Layouts** to make the highlighted layout the default for new workspaces. Profiles can set a layout
per workspace; see [Profiles](profiles.md).

## Work with panes

Press these command keys after the `Ctrl+B` prefix, or hold `Alt` while pressing them. See
[Keybindings](keybindings.md) for the full reference.

| Task | Command key |
| --- | --- |
| Open a pane | `Enter` |
| Open a floating pane | `Shift+Enter` |
| Close the focused pane | `w` |
| Focus left, down, up, right | `h`, `j`, `k`, `l`, or arrow keys |
| Swap with a neighbor | `H/J/K/L`, or `Shift` plus arrows |
| Move and reinsert beside a neighbor | `Ctrl+H/J/K/L`, or `Ctrl` plus arrows |
| Cycle focus | `Tab` or `Shift+Tab` |
| Grow or shrink | `=` or `-` |
| Enter resize mode | `r` |
| Toggle floating | `t` |
| Pin or unpin | `T` |
| Minimize a floating pane | `z` |
| Minimize or restore all floating panes | `Z` |
| Toggle fullscreen | `f` |
| Promote to master | `.` |
| Rename the pane | `N` |

**Swap** exchanges two panes without changing the layout's shape. **Move** takes the focused pane
out and reinserts it beside the neighbor, which can change the split tree.

In resize mode, use `h/j/k/l` or the arrow keys, then press `Esc` or `Enter`. Layouts without
adjustable sizes ignore resizing. A floating pane resizes its own rectangle.

A new pane starts in the focused pane's current working directory when rozi can detect it, and
otherwise in the configured `cwd`. See
[Terminal features](terminal.md#working-directories-and-shell-metadata).

## Native applications in Rozi Desktop

On Unix, open an ordinary pane and run a fullscreen tui-lipan app built with
`native-pane`. With [Full effects](configuration.md#desktop), Desktop can draw
the app's controls and show original image pixels. For example, run a compatible
`opencode-tui` and press Ctrl+P.
The command palette casts a shadow and dims only that pane. Pointer movement,
trackpad scrolling and input method composition go directly to the visible app.
Keyboard shortcuts and paste still work through the terminal.
Exit the app to return to the shell.

If you upgraded an existing installation, start a new session server and open
a fresh pane. Older shells lack the [connection details](scripting.md#before-you-start).
This works in a local session that you control. Followers, remote connections,
popup panes and the scratchpad use terminal rendering.

The terminal stays live for copy mode, search and selection. If you close
Desktop and attach to the same named session later, a running app can reconnect
without losing its place.

If you trust the local apps you run, you can grant either permission in
[`[desktop]`](configuration.md#desktop) in `config.toml`. Both permissions are off by default and apply
to all eligible native panes.

- Set `native_pane_accessibility = true` to let a screen reader explore controls
  the app shares while its native view is visible. An app built with tui-lipan 0.63
  or older keeps its native view, and the screen reader gets the terminal text.
- Set `native_pane_drag_and_drop = true` and keep [drag and drop](terminal.md#drag-and-drop)
  enabled. If the app under the pointer accepts direct drops, it receives the
  text or local file paths and the position within its pane.

The usual terminal behavior applies when the native view is unavailable, the
app doesn't advertise direct drops, or it registers for terminal drops. If a
native transfer has already started and the app disconnects or refuses it,
rozi cancels the drop without pasting its contents into the shell.

## Compare layouts

| Layout | Arrangement | Resizable |
| --- | --- | --- |
| Dwindle | Each new tiled pane splits the focused pane. | Split ratios |
| Master | One master pane on the left, with the rest stacked on the right in as many columns as they need. | Master width |
| Grid | Near-square, row-major grid. | No |
| Columns | Equal full-height columns. | No |
| Rows | Equal full-width rows. | No |
| Scrollable | Ordered full-height columns on a horizontal strip. | Each pane width |
| Monocle | Every tiled pane fills the workspace, with the focused pane on top. | No |
| [Spatial](#spatial) | Tiles keep their size and position on a canvas that can extend beyond the screen. | Each tile |

Compare the same five panes in different layouts.

<CaptureGallery title="~/src/rozi — web">
<img src="./assets/captures/layout-dwindle.webp" alt="Five panes in the dwindle layout, each split taking half of the previous pane" data-label="dwindle" data-caption="Each new pane splits the focused one along its longer side." data-code='[layout]\ndefault = "dwindle"'>
<img src="./assets/captures/layout-master.webp" alt="Five panes in the master layout: one large pane on the left and four stacked on the right" data-label="master" data-caption="One master pane on the left, the rest stacked beside it." data-code='[layout]\ndefault = "master"'>
<img src="./assets/captures/layout-grid.webp" alt="Five panes in a near-square grid" data-label="grid" data-caption="A near-square grid, filled row by row." data-code='[layout]\ndefault = "grid"'>
<img src="./assets/captures/layout-columns.webp" alt="Five panes as equal full-height columns" data-label="columns" data-caption="Equal full-height columns." data-code='[layout]\ndefault = "columns"'>
<img src="./assets/captures/layout-scrollable.webp" alt="Full-height columns on a strip wider than the screen, scrolled to the focused pane" data-label="scrollable" data-caption="Full-height columns on a strip that scrolls to keep the focused pane in view." data-code='[layout]\ndefault = "scrollable"'>
<img src="./assets/captures/layout-monocle.webp" alt="One pane filling the workspace in the monocle layout" data-label="monocle" data-caption="One pane at a time, filling the workspace." data-code='[layout]\ndefault = "monocle"'>
</CaptureGallery>

### Dwindle

Dwindle picks the split direction from the focused tile's shape: wide tiles split side by side, and
tall tiles split top and bottom. Terminal cells are taller than they are wide, so
`[layout].split_width_multiplier` (default `2.3`) corrects for that when comparing width and height.
Closing the focused pane moves focus to the pane that takes over its space.

Press `Space` to flip the focused split's direction. To change ratios, use `=` and `-`, resize mode,
or drag a split boundary. Drag the center of an aligned four-pane layout to resize all four panes.
At a T-junction, the drag moves the two dividers that meet where you grabbed.

### Master

The first tiled pane is the master. Press `.` to promote the focused pane. To change the master
width, use `=` and `-`, resize mode, or drag the master boundary.

The other panes share one column beside the master while each stays at least 16 rows tall. When
another pane would make them shorter, the stack adds a column, filling each one top to bottom
starting next to the master. A column is never narrower than 40 cells, so a narrow stack stays in
one column and its panes get shorter instead. Widening the master can therefore fold the stack back
into fewer columns.

Promoting works in every layout: it swaps the focused pane into the first tiled position. The
command palette lists **Promote to master** only when that would move the focused pane, so not
for the master itself, a floating or fullscreen pane, or the monocle layout.

### Grid, columns, and rows

These layouts size panes from their count and order. Grid fills rows, Columns gives every pane the
full workspace height, and Rows gives every pane the full workspace width. Grow, shrink, and resize
mode have no effect.

### Scrollable

Scrollable arranges panes as full-height columns on a strip wider than the screen. One pane fills
the view. With more panes, each column keeps its own width, and the strip scrolls to show the
focused pane.

- Directional focus stops at the ends of the strip instead of wrapping around. `Tab` and
  `Shift+Tab` still cycle through every pane and wrap.
- Focus on hover does not scroll. Pointing at a partly hidden column focuses it in place; the strip
  scrolls when a key or click reaches that pane.
- Moving, swapping, or dragging a column does not scroll the strip if the column ends up fully
  visible. If it lands partly hidden, the strip scrolls just far enough to show it.
- Holding a dragged column at the left or right edge of the view scrolls the strip one column at
  a time.
- A script can scroll the strip to a pane without focusing it with
  [`rozi pane reveal`](control.md#changing-the-layout).
- In `rozi-desktop`, horizontal trackpad scrolling pans the strip pixel-smoothly; keyboard focus
  commands snap back to the focused column.

A column's default width is `0.45` of the view, and widths are limited to `0.20` through `0.80`.
To change the focused column's width, use `=` and `-`, the horizontal resize-mode keys, or drag
with the mouse.

### Monocle

Monocle stacks every tiled pane in the same area. Use directional focus, `Tab`, or `Shift+Tab` to
choose which pane is visible. Hidden panes keep running.

To maximize one pane briefly without changing the workspace layout, use fullscreen instead.

### Spatial

Press `Ctrl+B`, then `M` and choose **Spatial**. The first time, panes spread out from their
current positions, keeping their sizes. Monocle panes spread into a grid. You can switch to another
layout and come back to the same places.

Titles stay inside each tile, even beside a divider. Scrollbars use the frame when present.
Borderless tiles still scroll with the mouse wheel and keep the last column for the program.

- Drag the background to pan. Directional focus moves to a nearby pane and pans just enough to
  bring it into view. Each client pans independently, so a smaller window sees less of the canvas.
- Drag a tile with `Alt` held to move it. Its edges snap to nearby tiles. Hold it partly past the
  edge of the screen and the canvas scrolls that way, faster the farther out it is. Resize it with an
  `Alt` right drag, the `=` and `-` command keys, or resize mode. Either way the canvas scrolls
  to show the whole tile. Tiles cannot overlap: one you drop on another moves to the nearest free
  spot.
- Right-click the background to open a shell or [launch a program](agents.md#open-an-agent) at that spot,
  tidy the canvas, see the overview, or choose another layout.
- A new tile opens beside the focused one at the same size. Closing one leaves a gap. Choose
  **Tidy spatial canvas** in the command palette to pack tiles together while keeping their sizes.

In `rozi-desktop`, Spatial tiles follow the [pane effects and opacity settings](configuration.md#desktop)
for floating panes.

Press `Ctrl+B`, then `i` for an overview of the workspace. Pick a pane with the arrows or a click
and press `Enter` to work in it. The overview shows pane titles and status. In a terminal it shows
rows around each cursor at normal text size. In `rozi-desktop` use `+` and `-` to zoom.
Panning and zooming keep programs at their original sizes. A zoomed-out tile receives no typing
or mouse input.

Choose **Spatial bookmarks…** from Commands or **Bookmarks…** from the background menu.
Type a name and press `Ctrl+N` to save the view. Reuse a name to update it.
Press `Enter` on a bookmark to return to its position and zoom, and focus the original pane
if it is still there. Press `Ctrl+K` twice to delete a bookmark.

Choose **Toggle spatial minimap** from Commands or **Minimap** from the background menu.
The map fits the tiles and your view into the bottom-right corner at the same scale on both axes.
It outlines your view and fills in the focused tile. Click a tile to focus it or a gap to
center the view there. The map hides in the overview, in fullscreen and
when the window is too small. Bookmarks and the minimap belong to this window's workspace and
last while the window holds the session.

The session must support Spatial. An older client sees a grid and can resize programs if it takes
layout control. The session keeps the places for clients that support them.

## Floating, pinned, minimized, and fullscreen panes

Press `t` to move the focused pane between the tiled layout and a floating rectangle.
`Shift+Enter` opens a new floating shell near the pointer, or centered if rozi has not seen the
pointer yet.

Press `T` to pin the focused pane. A pinned pane floats above every workspace: it comes with you
when you switch workspaces, keeps its position, and is labeled `pinned` in its title. Pinning a tiled
pane floats it first, and pinning a fullscreen pane ends fullscreen. Press `T` again to unpin it on
the workspace you are on. Returning it to the tiled layout with `t`, making it fullscreen with `f`,
or moving it to a workspace with `Shift+1` through `Shift+9` or `rozi pane move` also unpins it.
Killing a workspace leaves a pinned pane open. If the pinned pane has focus when you switch
workspaces, it keeps focus; otherwise focus goes to the pane you last used on that workspace.

Press `z` to minimize the focused floating pane, or choose **Minimize** from its context menu. The
pane keeps running out of sight, and a pill with its title appears in the bottom-right corner of
the workspace. Click the pill to bring the pane back where it was. Focusing a minimized pane another
way, from the sidebar's **Panes** tab, by jumping to its agent, or with `rozi focus`, also restores
it. A pill takes its pane's alert color when an agent there needs you. With
animations on, the pane shrinks into its pill and grows back out of it over `geometry_ms`; turn
this off with [`animations.minimize`](configuration.md#animations) or **Motion › Animations ›
Minimize** in Settings.

Press `Z` to minimize every floating pane on screen, pinned ones included. When none is on screen,
`Z` restores them all and focuses the one you minimized last. To restore only the pane you
minimized last, bind `restore-minimized` in [`[keys]`](keybindings.md).

Each workspace shows the pills of its own minimized panes. Minimized pinned panes get a row of
their own above them, and that row follows you to every workspace. Only floating panes minimize:
`t` and `f` restore a minimized pane as they tile it or make it fullscreen. Scripts can minimize and
restore panes too; see [`pane set`](control.md#changing-the-layout).

To move or resize a pane with the mouse, start a left drag (move) or right drag (resize) with
the modifier (`Alt` by default) held. Once the drag starts, you can release the modifier and
keep dragging.
Instead of holding the modifier, you can press the prefix before dragging.
To see where a dragged tiled pane will land before you release it, turn on `[pane].drop_preview`
or **Input › Drop preview** in Settings. An empty frame then shows the slot it would take. Spatial
has no slots, so it shows no frame.

Press `f` to make the focused pane fill the workspace. Focus and layout commands stay on that pane
until you leave fullscreen. If a new pane opens and takes focus, it becomes the fullscreen pane, and
the old one returns to its place.

## Pane open and close animation styles

Set `[animations].pane_open_style` and `pane_close_style`, or use **Motion › Animations ›
Pane open** and **Pane close** in Settings, to choose how panes appear and disappear independently.

| Style | Effect |
| --- | --- |
| `off` | The pane appears and disappears at once. Neighboring panes still animate into place. |
| `scale` | The pane grows from its center with a soft fade. This is the default. |
| `slide` | A tiled pane slides in from its split edge, clipped to its tile, while neighbors spring into their new size. Floating panes use `scale`. |
| `portal` | The pane's contents appear radially from the center, ringed by sparse punctuation. |
| `scan` | The pane's contents appear along a diagonal sweep from the top-left corner. |
| `particles` | Motes gather into place on open. Closing fragments burst outward, fall under gravity, and fade at different times. |

Every style works for tiled and floating panes, including popups, and the program inside never
sees a resize while the pane animates. A closing pane stops taking mouse input at once, so clicks
reach the panes around it. Set `fade = true` to add a fade to `portal` and `scan`.

The panes a new session starts with arrive with the session's switching animation instead; see
[Sessions](sessions.md).

You can set durations, the motion curve, and one parameter per style: where `scale` grows from,
where `portal` opens, and which corner `scan` sweeps from. See
[Pane animation curves and effect settings](configuration.md#pane-animation-curves-and-effect-settings).

## Titles and exited panes

A pane's title comes from the first of these that is set:

1. A custom title set with the `N` command key.
2. A title supplied by the application.
3. The current working directory.
4. The pane's fallback label.

Submitting an empty name clears the custom title.

`[pane] titlebar` selects `bar`, `border`, `integrated`, or `inset`, and `[pane] show_titles` can hide
titlebars. See [Configuration](configuration.md#pane) for every option.

With `[pane] hold_on_exit = true`, a pane whose program exits stays in its place in the layout. Run
**Respawn exited pane** from the command palette to restart its original command in its original
working directory.

## Borders

`[pane] border_mode` chooses separate frames, merged frames, no frames, or split dividers. Merged
frames join within a layer. The scratchpad sits above the workspace, so its frames do not join the
tiles underneath. In `rozi-desktop`, separate tiled borders run through the middle of their cells,
leaving space between panes without taking rows or columns from the terminal.

Separate settings choose the frame style for each kind of pane and for pickers:

| Setting | Applies to |
| --- | --- |
| `border_style` | Tiled panes |
| `float_border_style` | Floating panes and popups |
| `scratch_border_style` | Scratchpad panes |
| `fullscreen_border_style` | Fullscreen panes |
| `picker_border_style` | Pickers |
| `picker_tab_background`, `picker_tab_style` | Picker category tabs |
| `picker_selection_style` | The highlighted picker row |

See [Configuration](configuration.md#pane).

## Dim unfocused panes

To make the focused pane stand out, fade the content of the others toward the canvas. Set
**Appearance › Background › Unfocused dim** in Settings as a percentage, or set the same amount as a
fraction:

```toml
[pane]
unfocused_dim = 0.25
```

The value runs from `0.0`, which is off, to `1.0`. Pictures in a pane dim too; frames and
titlebars keep their own focus colors. A pane with an alert stays at full strength, and panes
behind a dialog or the scratchpad take that backdrop's dim instead of adding this one.

When focus moves, text eases to its new strength and pictures switch at once. With
`focus_on_hover` on, the dim moves as the pointer crosses panes.

## Workspaces

rozi has nine workspaces.

| Task | Command key |
| --- | --- |
| Switch to workspace 1 through 9 | `1` through `9` |
| Move the focused pane and switch | `Shift+1` through `Shift+9` |
| Move or swap the whole workspace | `Ctrl+Shift+1` through `Ctrl+Shift+9` |
| Rename the workspace | `n` |

Bare `n` renames the workspace; `N` renames the focused pane.

To move a workspace with the mouse, drag its tab along the workbar. The tabs it passes make room
while you drag. On release the workspace takes that slot, the workspaces in between move one slot
over and take new numbers, and you stay on the workspace you dragged.

Each workspace keeps its own layout, name, focused pane, and pane order. An empty workspace stays
available and offers to start a shell. Profiles save workspace names and layouts. In a named
session, panes keep running until you kill the session. See [Sessions](sessions.md).

### Workspace switching animation

When you switch, the workspace content slides sideways: higher-numbered workspaces enter from the
right and lower-numbered ones from the left. Jumping several workspaces shows only the source and
the destination. The workbar, sidebar, and overlays stay still, and pane sizes do not change during
the slide.

To turn the slide off, use **Motion › Animations › Workspace switching** in Settings, or set
`[animations] workspace = false`. `workspace_ms` sets the duration (default 220 ms). The master
`[animations] enabled` switch also turns it off.

## Detached windows

In `rozi-desktop`, a session can spread over several windows: the main window and any number of
detached windows. Each detached window shows workspaces of its own, and its panes keep running
when they move between windows.

- **Drag a pane** out of the window to give it a workspace in a new detached window, or onto
  another window of the session to put it where you drop it. **Move pane to new window**
  (`tear-off-pane`) does the same from the keyboard.
- **Drag a workspace tab** out of the window to move the whole workspace to the window you drop it
  on, or to a new window. **Move workspace to new window** (`tear-off-workspace`) and **Move
  workspace to main window** (`return-workspace`) are on the tab's menu and in the palette.
- **New window** (`new-window`) opens a detached window with a shell in a workspace of its own.

On macOS, Windows and Hyprland, a dragged pane or tab opens its new window at the pointer.
On Hyprland this uses the compositor’s Lua IPC to float the window on the monitor where you
drop it. If placement is unavailable, the window manager chooses the position.
Press Esc during the drag to leave the pane or tab where it was.

A detached window's workbar lists only its own workspaces, and hides while the window holds a
single pane. The main window keeps a dimmed tab for each workspace a detached window shows.
Choosing that tab, selecting a pane in the agent picker or sidebar, or using a workspace key
asks the desktop to focus the window that shows it. On Wayland the compositor can keep focus
where it is. Hyprland marks the other window urgent.

Closing a detached window, or its last pane, gives its workspaces back to the main window. One
that goes away without closing, as in a crash, opens again the next time `rozi-desktop` shows the
session. Opening another session in a detached window also gives its workspaces back first; in
the Sessions picker, `Ctrl+Enter` opens the session in a new window instead.

## Popups and scratch panes

A popup is a one-off pane opened by a configured `popup` command or by the
[control interface](control.md). It is not part of the workspace layout. By default, a popup stays
open after its command finishes so you can read the output; then `Enter`, `Esc`, or `Space` closes
it.

The scratchpad is a dropdown layer over the workspace, opened with the `` ` `` (backtick) command
key. It slides in and out from the bottom at its full height, keeping terminal content at a fixed
size throughout the animation.

- Its panes belong to your client alone. They survive workspace changes and switching to another
  session, but they are not shared, saved in profiles, or included in resurrection snapshots. They
  close when the client exits.
- Scratch panes support the usual tiling, floating, and fullscreen commands, but the scratchpad is
  not another workspace.
- Tiled scratch panes use the dropdown's remembered height. Floating scratch panes can move and
  resize anywhere in the client window. A fullscreen scratch pane covers the whole window, and
  leaving fullscreen restores its previous position and size.

See [Sessions](sessions.md#scratch-panes).

## Pane synchronization

**Pane synchronization** copies what you type in one pane to the other eligible panes in the same
workspace. It has no default key: turn it on for a workspace from the command palette, or bind
`toggle-pane-synchronization`. Profiles can restore it through the workspace's `synchronized`
setting.

Use it with care: a command meant for one shell runs in every synchronized pane.
