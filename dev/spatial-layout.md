# A spatial layout

Status: agreed, not built. [Pane fit](pane-fit.md#a-spatial-layout) already keeps a
pane's grid, place and scale apart, which this builds on.

Panes sit anywhere on a canvas larger than the screen, and each client looks at it through its own
view: close to work in one pane, far to see them all. Moving the view never resizes a program.

## What a person gets

- **Place.** Drag a pane anywhere. It snaps to its neighbors' edges and never lands on another tiled
  pane. A new pane opens in the nearest free space beside the focused one, at the same size.
- **Move the view.** Directional focus goes to the nearest pane in that direction, and the view
  follows only as far as that pane needs, as in Scrollable. Dragging the background pans.
- **Overview.** One key shows every pane of the workspace at once. Arrows and clicks pick one, and
  `Enter` flies to it. In the overview each pane shows its title and state, so an agent that waits
  stands out.
- **The same place everywhere.** A small window or a phone sees a smaller part of the canvas, not
  smaller panes. Attaching one changes nothing for the others.

It is an eighth layout, chosen per workspace like the rest. Floating, pinned and fullscreen panes
work as they do in every layout. Two rules keep things where they were put:

- Tiled panes never overlap. Overlap hides output and needs a stacking order, and floating panes
  already offer it.
- A closed pane leaves its gap. A command tidies the canvas.

## Switching to it

It looks like an exploded view of the layout before it. Each pane keeps its size and moves outward
from the middle until there is room between them all, so the arrangement stays recognizable and no
program is resized. Panes that lie on top of each other, as in Monocle, spread into a grid. The motion uses the geometry animation other layout changes have, and its
settings.

Switching back flies the panes into their tiles. The workspace remembers its places, so the next
switch returns to them, and finds room for panes opened since.

Resizing uses the existing keys, resize mode and mouse drags. It changes the pane's own size and stops
at a neighbor, where a tiled layout would move the boundary between them.

## Three values

| Value | Unit | Owner |
| --- | --- | --- |
| Place: `x`, `y`, `cols`, `rows` | Cells, with `x` and `y` signed | The layout document |
| Grid | Cells, the place without its border, title and padding | The server, or whoever borrowed it with a fit |
| View: center and scale | Canvas cells, factor | Each client, never sent |

Places are whole cells and not fractions. Every other layout divides the controller's window, so a
fraction is right there. Here the window does not decide a pane's size, so a resized terminal or a new
controller publishes the same grids as before.

## Document and older peers

`SharedLayoutKind` is a closed vocabulary without a fallback, so a new `spatial` value would fail to
decode in every released client. Instead:

- `SharedPane` gets an optional `place`, kept while the workspace has another layout, and `SharedWorkspace` an optional marker that it is spatial.
  Its `layout` stays one an older client knows, `grid`, which is what that client draws.
- The fields need a capability, `spatial-layout`, because an older server drops them when it encodes
  the document again. Without it the layout is shown as unavailable, with the version it needs.
- `strip_unsupported` removes them, `validate` checks that places are positive in size, in range and
  do not overlap, and headless `new-pane` finds free space with the same function as the UI.
- Snapshots and profiles keep places.

An older client that takes control is the hard case. It would publish the grid layout, dropping the
places and resizing every program. The server should keep the places of live panes when a controller
without the capability commits, and restore them on the next commit from one that has it. The resize
in between is not avoided.

## Drawing at another scale

At scale 1 this needs only what Scrollable has: panes placed partly outside the view.

Below scale 1, tui-lipan needs a scaled terminal. Following its rule that apps never ask what the host
can do, rozi sets one scale and each host draws its best:

- **Windows** draw the cells smaller, at any scale. This is also what makes flying to a pane smooth.
- **Terminals** cannot shrink text. The pane takes the smaller area and shows its title, its state and
  the rows around the cursor, unscaled. Animation moves in whole cells.

A pane drawn below scale 1 takes no typing or mouse input for its program. A click focuses it.

So a terminal has two useful scales, 1 and the one that fits everything. Free zoom is for windows
and the phone.

## The phone

The app shows panes one at a time, and attaches parked. A canvas for it needs places from the
document, which it already receives, and its own renderer, which already draws at any scale. Pinching
out of a pane would lead to the overview. The phone stays without layout control, so it looks and
types but does not arrange. Opening a pane to read borrows its size, as now.

Open: how much it costs over a phone's link to receive the output of every pane of a workspace. The
overview could ask for less, such as only the screens in view a few times a second.

## Order

Each step is complete and useful alone.

1. The document, capability, placement and free-space search, with the layout at scale 1: the
   exploded switch, dragging, resizing, focus and panning. A script can place a pane.
2. The scaled terminal in tui-lipan, with its cell fallback.
3. The overview in rozi, in a terminal and in `rozi-desktop`, with free zoom in the latter.
4. The canvas on the phone.
