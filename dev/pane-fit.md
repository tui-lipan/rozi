# Pane fit

A phone shows one pane at a time. A desktop tile is often 180 columns wide, which on a phone is
unreadable, so a client may borrow a shared pane's grid: its program runs at the size that client
can show until it gives the pane back. The pane keeps its place in everyone's layout.

The server owns this in [`pane_fit.rs`](../src/session/server/pane_fit.rs). User docs are in
[Shared sessions](../docs/shared-sessions.md#borrowed-pane-sizes).

## Two sizes

| | Set by | Used for |
| --- | --- | --- |
| **Base** | `Resize`, from whoever arranges the pane's workspace | The size to return to, snapshots, the size of new headless panes |
| **Fit** | `FitPane`, from the client that borrows the pane | The PTY and every client's screen while it lasts |

`ServerPane::cols`, `rows` and `cell` are always the grid in force: the fit if there is one, else the
base. `Resized`, attach metadata and replays carry that, so a client that knows nothing about fits
follows one correctly. During a fit a `Resize` updates the base and sends nothing.

A fit never changes the layout document, its revision, focus or layout control.

## Who may borrow

- A client that may type into the pane now (`client_may_input`) and may arrange the session
  (`Permission::Layout`), which for a guest means the controller role.
- Layout control itself is not needed. A parked client may borrow, because a phone attaches parked
  so that it can never be given the layout.
- Shared panes only, from 20×5 to 500×200. A pane has one borrower. A request from a different
  client changes the holder and keeps the base.
- Clients that negotiate `linked-workspaces` may hold a fit for each visible linked pane on a
  session. For other clients a new request releases the previous pane.

## How it ends

| Event | Reason |
| --- | --- |
| The holder sends `ReleasePaneFit`, or a single-pane borrower fits another pane | `released` |
| The holder detaches, drops or times out | `holder-left` |
| Another client types, pastes or clicks in the pane | `input` |
| A client that may arrange the session sends `ReleasePaneFit` (**Restore pane size**) | `restored` |
| The holder loses the right to type, or input is locked | `permission` |
| The pane's program exits | `exited` |

There is no grace period after a disconnect. A client that comes back asks again.

Focus reports and pointer movement with no button held do not count as typing, since a client sends
them without anyone meaning to use the pane. Neither do `agents prompt`, `send-keys` and other
requests that programs make.

Handlers only record a request or an ending. `settle_pane_fits` applies them once per pump, and
checks there that the holder is still entitled, so no path that removes a client or changes its
rights has to remember fits. It waits while the pane's history is being read, as every resize does.

## Wire

Additive under generation 52, behind the `pane-fit` capability:

```text
client → server  FitPane { pane_id, generation, cols, rows, cell_width, cell_height }
client → server  ReleasePaneFit { pane_id, generation }
server → client  PaneFitChanged { pane_id, generation, fit: { client, cols, rows } | null, reason }
```

`PaneMeta::fit` tells a client that attaches during a fit. A refused `FitPane` is answered with an
`Error` whose code is `pane-fit-refused`.

A client that takes layout control publishes the grid each of its panes has
(`publish_controller_geometry`), which for a borrowed pane is the borrowed one. The server therefore
ignores a `Resize` equal to the fit, apart from its cell size. This is wrong only if that client's
tile really has the phone's grid, and then lasts until the tile next changes.

## Linked tiles

[Linked panes](../docs/sessions.md#linked-workspace) use ordinary workspace tiles. Each widget
reports its viewport to the local tile. [Fit synchronization](../src/ops/linked_fit.rs) requests
that size on the source connection, including when it is parked. Only the server’s ordered
`Resized` changes the source screen. The tile’s local id stays out of `Resize` and presentation
reports.

Hiding or removing the tile releases its fit. When another viewer takes the size back, the
client remembers the last requested size until the tile changes size or becomes visible again.
That prevents two clients from repeatedly taking the pane back from each other.

## Desktop

The title's badge names the holder and the size, such as `Phone · 52×38`. The program is drawn from
the top left of the pane. **Restore pane size** is in the command palette and the pane's context
menu while a fit lasts.

Known limit: when the borrowed screen is taller than the tile, the tile shows its top, so a prompt
at the bottom can be out of view until the pane is restored.

## With the Spatial layout

[Spatial](spatial-layout.md#three-values) takes a tile's grid from its place on the canvas, not from
the area it covers on screen, so panning and zooming send no `Resize`. `FitPane` names a pane and a
grid, not a tile, so a fit works there like in any other layout. A client that only wants to read a
pane changes its own zoom. It borrows the grid when the program must wrap at another width, as on a
phone.

## Verification

- `pane_fit.rs` tests every ending, the base set during a fit, and the borrowed grid published by a
  new controller.
- The wire corpus holds the three messages. The schema classifier checks that they are additive.
- History survives the trip: 3,000 random screens of wrapped, wide and styled text reflowed from
  100–219 columns to 35–64 and back lost nothing but trailing blanks (lipan-vt 0.4.1).

Not checked yet: whether the [agent screen rules](../.agents/skills/agent-screens/SKILL.md) still
recognize every agent at 45 to 60 columns, and whether agents that draw on the normal screen leave
duplicate frames in scrollback after the two resizes of a visit.
