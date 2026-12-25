# Shared sessions

Several rozi clients can attach to the same named session. They see the same panes and one shared
workspace layout, while each client keeps its own focus, active workspace, scrollback position,
overlays, theme, and sidebar. This page covers joining a session, handing over layout control,
limiting input, and removing collaborators.

## Join a session

Start another client with the same target:

```bash
rozi sessions attach dev
rozi --remote workbox sessions attach dev
rozi sessions attach dev --read-only
```

When another client controls the session, `[session] on_attach = "ask"`, the default, offers
Follow, control, or Cancel. Set it to `"follow"` to follow without prompting, or `"take"` to
request control without prompting. **Settings**, **Sessions**, **On shared attach** offers the
same choices as Ask, Follow, and Take control.

Use `rozi sessions attach dev --follow` or `--take-control` to override the setting for that
attach. These flags conflict with each other and with `--read-only`. Read-only attaches and
reconnects never open this prompt. Attaching when no client controls the session gets control
without prompting.

The session picker shows when other clients are attached. The workbar shows `CTRL` while this client
controls the layout and `FOLLOW` while it follows.

A joining client receives the pane list and layout first, then each pane's terminal contents. Output
produced while a pane is being sent arrives after it, so the pane never shows live output in the
middle of its history. Each pane keeps the [history limit](terminal.md#scrollback) set by the
session host when that pane was created; attaching with another configuration does not change it.

Joining a session with a lot of history takes a moment, but never slows down the clients already
attached. If a client falls far behind a busy pane, rozi skips the output it missed and redraws the
pane from its current screen.

## Layout control

One writable client controls the layout at a time. The controller can split, close, move, resize,
float, minimize, or fullscreen panes, and edit workspaces. Followers receive those changes without losing
their terminal screens or scrollback.

Opening a pane publishes its placement together with the running pane. If the controller
disconnects after opening it, collaborators can still find it in the same workspace.

Followers can still:

- focus panes and switch workspaces locally. Pinned panes follow the controller's workspace
  switches, not a follower's
- type into panes unless input is locked
- use copy, search, hints, overlays, and the sidebar
- request layout control

Press `Ctrl+A`, then `g` to take or request control. With `[session] allow_takeover = true`, the
default, control moves immediately. When it is `false`, the controller receives a request and can
grant it with `Ctrl+A`, then `e`, or through [Collaborators](#collaborators).
The same policy applies to `on_attach = "take"` and `sessions attach --take-control`. With
immediate takeover disabled, the joining client follows while its request waits for approval.

The controller can change the running session's policy with **Toggle immediate control takeover**.
`allow_takeover` only sets the policy for newly started session servers; it does not change one
that is already running.

When the controller switches to another session, it gives up control. A client waiting on a
control request gets it; otherwise nobody receives it automatically. Coming back gives it control
again if nobody took it meanwhile, so the panes do not resize twice when you only look at another
session. While control is free, any writable client can take it with `Ctrl+A`, then `g`, without
approval, and a client that attaches gets it. If you come back after another client took control, a
notice tells you who holds it.

If the controller disconnects, or disconnects while control is free for its return, the writable
client that has been attached longest becomes controller. Background and read-only clients are
skipped.

## Borrowed pane sizes

A client with a small screen, such as a phone, can borrow the size of the one pane it shows, so the
program in it wraps at a width that fits. The pane keeps its place in everyone's layout. Its title
says who borrows it and at what size, such as `phone · 52×38`, and its program fills that much of
the pane, from the top left.

The pane gets its own size back when that client leaves the pane or disconnects, or as soon as
someone else types or clicks in it. To take it back without typing, run **Restore pane size** from
the command palette or the pane's context menu. Resizing or rearranging panes meanwhile works as
usual, and the pane returns to its latest size.

Borrowing a size does not need layout control. It needs permission to type in the pane and, for a
guest, the controller role. It is not possible while input is locked.

## Watching a drag

While the controller drags a pane, other clients lift the same pane out of the tiling and follow
the drag live. A client that attaches during the drag starts following at the next update. The
tiles the pane leaves reflow on every screen, and the dragged pane is drawn in the `FOLLOW` badge
color to show that someone else is moving it.

A drag in progress is not part of the shared layout. It is never saved into a profile or restored
with a session. If the controller disconnects mid-drag, the pane returns to the last committed
layout.

Each follower animates layout changes with its own animation settings. Changes the controller
makes with the mouse are the exception: a dragged pane, a floating-pane move, a mouse pane resize
(floating or tiled), and a dragged split all track the controller's pointer directly.

## Terminal size

The controller's content area sets the terminal size for every pane in the session. Followers show
that area inside their own window: a larger window leaves unused space, and a smaller one cuts off
the edges. Floating panes keep their positions within that area.

Followers use the controller's pane padding, titlebar layout, border mode, and workbar gap so
terminal content has the same dimensions. Colors, border glyphs, and animations use each client's
own settings. The follower's saved pane settings apply again when it takes control.

Showing or hiding the controller's sidebar changes the shared width and resizes every pane. A
follower's sidebar is local and does not resize anything.

Images in a pane cover the same cells on every client. Programs size images for the controller's
cell size, in pixels, so a follower whose font has different cell dimensions scales each image to
fit those cells.

When control moves, the new controller's size and cell dimensions apply, even when its terminal has
the same number of rows and columns. Full-screen programs may redraw for the new size.

While a pane is dragged, the panes around it reflow into its space, and the programs in them are
resized to match. They are resized again when the pane lands.

## Input control

By default, writable followers can type even though they cannot change the layout. The controller
can turn on **Input lock** so that only the controller can type into panes. The lock moves with
layout control. While control is free, nobody can type until a client takes control.

For a viewer who should never type or change the layout, attach read-only:

```bash
rozi sessions attach dev --read-only
```

A read-only client cannot send terminal input, request or receive layout control, change the layout,
or stop the session.

Pane synchronization is a separate feature: it copies one client's typing to several panes in the
active workspace. See [Layouts and panes](layouts-and-panes.md#pane-synchronization).

## Share with another user

On Linux and macOS, you can share a named session with other accounts on the same machine. Every
pane keeps running as your account; the other person attaches from theirs.

```bash
rozi sessions share dev --user bob --role editor
rozi sessions shares dev
rozi sessions unshare dev --user bob
rozi sessions unshare dev --all
```

`--user` takes an account name or numeric id. `--role` defaults to `viewer`. Running `share` again
for the same account changes its role.

In rozi, run **Share session…** (`open-sharing`) from the command palette (`Ctrl+A`, then `p`) to
manage shares without leaving the session:

| Key | Action |
| --- | --- |
| `Ctrl+N` | Share with the typed account name or numeric id as `viewer` |
| `Enter` | Cycle the selected account's role (`viewer`, `editor`, `controller`) |
| `Ctrl+K` twice | Unshare the selected account |
| `Esc` | Close the list |

The other person attaches with your account name in front of the session name:

```bash
rozi sessions attach alice/dev
rozi --remote workbox sessions attach alice/dev
rozi --session alice/dev list-panes
```

With `--remote`, they log in to the host with their own SSH account.

| Role | Can do |
| --- | --- |
| `viewer` | See panes and layout. Cannot type, change the layout, or take layout control. |
| `editor` | Also type into panes. Cannot change the layout or take layout control. |
| `controller` | Also take [layout control](#layout-control), which lets them open, close, and arrange panes. |

A role change applies to attached clients at once. `unshare` disconnects that account's clients.
Sharing ends when the session server stops: a restarted, upgraded, or restored session is shared
with no one.

Whatever their role, a guest cannot stop, restart, rename, or share the session, record or log
panes, browse your files in the sidebar, or remove one of your clients. Your own client can always
take layout control back from a guest, even with immediate takeover off.

rozi places the endpoint guests connect to in `/tmp/rozi-shared-<your uid>/`. The session server
identifies each guest by the account the operating system reports for the connection.

## Collaborators

Open **Collaborators** from the command palette (`Ctrl+A`, then `p`) when another client is
attached. The list shows each client's role and, for guests, their operating-system account. Type
to filter the list.

| Key | Action |
| --- | --- |
| `Enter` | Give layout control to the selected writable client |
| `Ctrl+D` | Decline the selected control request |
| `Ctrl+K` twice | Remove the selected client |
| `Esc` | Close the list |

Only the controller can remove another client. Removal disconnects that client and tells it who
removed it; the session and its panes keep running. The removed client does not reconnect to that
session on its own.

Actions the session server does not support are unavailable. When sharing between installations
with different rozi versions, update the clients and the server together.

## What is and is not shared

The server shares:

- pane processes, output, runtime status, and names
- workspace membership, order, names, and layout kinds
- split ratios, floating geometry, minimized, fullscreen, and synchronization state
- the controller role, input lock, and takeover policy

Each client keeps its own active workspace, focus, copy and search state, scrollback position, theme,
sidebar, overlays, and notifications. Scratch panes and popups are not part of the shared layout.

## Security and caveats

Local sessions are private to the operating-system user who owns them until the owner grants
access with `rozi sessions share`. Remote sharing goes through SSH to the remote user's account;
rozi opens no network port for sessions.

Anyone who can attach as a writable client can type into panes, including followers unless input
lock is on. Typing runs commands as the session owner's account, so an `editor` or `controller`
guest has that account's access to the machine. A pane a guest opens also runs as the owner, with
the owner's shell, command runner, and environment; the guest chooses only the command, its working
directory, and what rozi passes the command, such as the file or link it was opened for. A writable client on the owner's own account can also
stop the session, even when another client controls the layout and even with input lock on.

A `viewer` cannot type, but sees everything the panes show, including scrollback, and what rozi
knows about each pane: its working directory and project, the command it runs, and the state of
any agent in it. A viewer can list agent requests but cannot read their prompts or answers. Do not
share a session whose panes show secrets the viewer should not read.

Immediate takeover suits sessions where every client is yours. Turn it off when sharing with other
people: taking control changes the terminal size and can make another person's full-screen program
redraw.

A client that stops responding is disconnected so it cannot hold layout control or block the
session. If a responsive client falls behind, rozi skips missed output and redraws the pane from
its current screen. Image output that exceeds what the client can retain may instead disconnect
that client; reconnecting restores the current pane contents. Other clients are not affected.

A named session keeps running as long as its server does, whether or not clients are attached. See
[Sessions](sessions.md) for detaching and resurrection, and [Remote sessions](remote.md) for SSH
setup.
