# Spatial layout

Tiles sit on a canvas larger than the screen, and each client looks at it through its own view.
Moving or zooming the view never resizes a program. [The user guide](../docs/layouts-and-panes.md#spatial)
describes what a person can do. This page explains why it works that way.

## Three values

| Value | Unit | Owner |
| --- | --- | --- |
| Place: `x`, `y`, `cols`, `rows` | Cells with the frame included, `x` and `y` signed | The layout document |
| Grid | The program's cells, which is the place without its frame and padding | The server, or whoever borrowed it with a [pane fit](pane-fit.md) |
| View: origin, scale and overview | Canvas cells and a factor | Each client, never sent |

Places are whole cells and not fractions. Every other layout divides the controller's window, so a
fraction is right there. Here the window doesn't decide a tile's size, so a resized terminal or a new
controller keeps the same grids. The grid always comes from the place, never from the area a tile
covers on screen, because a tile can be clipped or drawn smaller.

## Placement

[`layout/spatial.rs`](../src/layout/spatial.rs) holds the geometry. The UI and the server use the same
code, so a pane opened by a script lands where the UI would put it.

- Tiles never overlap. Overlap hides output and needs a stacking order, and floating panes already
  offer both. A resize stops at the first neighbor for the same reason, and a tile dropped on
  others takes the nearest free place.
- There is no drop preview. A tile lands where it is held, so the tile itself is the preview.
- The menu on the background opens panes at the cell under the pointer when the menu opened, or at
  the nearest free place to it.
- The first switch to Spatial pushes the current tiles apart and keeps their sizes, so the arrangement
  stays recognizable. Tiles that lie on top of each other, as in Monocle, go into a grid.
- Panes remember their places under other layouts. Coming back restores them and finds room only for
  new panes.
- A closed tile leaves its gap, so the others stay where they were put. Tidying is a separate command.

## Motion finer than a cell

A place and an origin are whole cells, but a desktop window reports the pointer in pixels. Rounding
each event would drop slow movement entirely, so the view keeps the fraction in `pan_rest` and a
resize keeps it in `place_rest`. With full desktop effects tiles are drawn that far off the grid,
and glide back onto it on release. A terminal has nothing to draw between cells.

Under those effects a tile has a floating pane's corners, shadow and opacity, and keeps the border
of a tiled pane. It stays a tile in the layout document, so its grid still comes from its place.

A tile that takes focus by a click or a key is scrolled into view. A resize scrolls when it begins and
again when it ends. It glides the canvas as a whole through `spatial_pan`, because the rect of the
resized tile follows the pointer and can't be animated by itself.

A tile dragged past the edge scrolls the canvas with `edge_scroll`. The tile's edge starts it instead of
the pointer's, because a pointer that leaves a desktop window tears the pane off into a new one.

## Older clients and servers

`SharedLayoutKind` is a closed vocabulary. A new `spatial` value would fail to decode in released
clients, so a Spatial workspace says `grid` and adds two optional fields, `spatial` on the workspace
and `place` on the pane. Both need the `spatial-layout` capability.

- An older client draws the grid.
- With an older server, the layout is unavailable and says which version it needs. That server would
  drop the fields when it encodes the document again.
- An older client that takes control publishes a layout without places. `preserve_spatial` puts them
  back on the server, so the next capable controller gets the canvas again. The programs are still
  resized to the grid in between. If the older client picks another layout, the workspace leaves
  Spatial but its panes keep their places.

## Zoom

`Terminal::scale` in tui-lipan draws a terminal smaller without resizing its program. rozi sets one
scale and each host draws the best it can. A window draws smaller cells. A terminal can't shrink
text, so it shows the rows around the cursor at normal size. That leaves a terminal with two useful
views, full size and the overview, and free zoom is only in `rozi-desktop`.

A tile in a zoomed-out view takes no input for its program, because its cells don't match what is on
screen. Arrows and clicks pick a tile instead.
