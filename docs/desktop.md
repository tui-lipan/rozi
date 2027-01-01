# Desktop app

`rozi-desktop` is rozi in a window of its own, for Linux, macOS, and Windows. It uses the same
config, keys, and sessions as `rozi` in a terminal, so you can start something in one and carry on
in the other.

[Installing the app](installation.md#install-the-native-window) gives you the normal `rozi` command
too. On Linux, the script leaves an existing `rozi` from another source alone.

## Choose how it looks

By default the app rounds title bars and the workbar, puts shadows under dialogs and floating
panes, lets unfocused floating panes show a little of what is behind them, and moves things smoothly
between cells.

**To get the normal terminal look back, set Effects to Plain** in **Settings → Desktop**. It turns
every desktop effect off at once and applies right away. You can also write it in `config.toml`:

```toml
[desktop]
effects = "plain"
```

To keep the shadows and smooth movement but use terminal frames on tiled panes, leave **Effects** on
**Full** and set **Pane effects** to **Floating only**.

<CaptureGallery title="rozi" badge="rozi-desktop">
<img src="./assets/captures/desktop-look-full.webp" alt="rozi-desktop with every effect: rounded title bars, and code showing faintly through a floating pane without focus" data-label="Full" data-caption="Every effect, the default." data-code='[desktop]\neffects = "full"\npane_effects = "all"'>
<img src="./assets/captures/desktop-look-floating.webp" alt="The same window with effects on the floating panes only; the tiled panes have square title bars" data-label="Floating only" data-caption="Desktop frames on floating panes, terminal frames on the tiles." data-code='[desktop]\neffects = "full"\npane_effects = "floating"'>
<img src="./assets/captures/desktop-look-plain.webp" alt="The same window in the plain look, drawn like rozi in a terminal: square title bars and solid floating panes" data-label="Plain" data-caption="The plain look: what rozi draws in a terminal, in the app's window." data-code='[desktop]\neffects = "plain"'>
</CaptureGallery>

The switch in **Settings**, in both looks:

<CaptureGallery title="Settings" badge="rozi-desktop">
<img src="./assets/captures/desktop-effects-full.webp" alt="Settings searched for effects, with Effects set to Full, in a dialog with rounded corners and a shadow" data-label="Full" data-caption="Search Settings for effects. Effects switches everything; Pane effects picks which panes get desktop frames.">
<img src="./assets/captures/desktop-effects-plain.webp" alt="The same dialog with Effects set to Plain, drawn with terminal borders" data-label="Plain" data-caption="The same dialog with Effects set to Plain.">
</CaptureGallery>

Rounded workbar corners and the opacity of floating panes have settings of their own. See
[`[desktop]`](configuration.md#desktop) for every key, including the font, window padding, and
background opacity. Pane open and close animations belong to rozi itself and have
[their own switch](configuration.md#animations).

## Sessions and windows

Use `rozi-desktop sessions attach NAME` to attach, or `rozi-desktop sessions new NAME` to
start a named session. Closing the window detaches. Reattach to a named session from either
binary. Disposable sessions still expire after their usual no-client grace period.

An unqualified launch focuses the primary window by default. On Wayland, a launcher token
allows the compositor to grant focus. Otherwise rozi asks for attention. Pass
`--new-window` or set `[desktop] second_instance = "new-window"` to open a separate window.
A launch with a session target also opens a separate window. For a file manager, use
`rozi-desktop --open %f`. It starts a new session in a selected directory or in the parent
directory of a selected file.

A shell-less launch reads your Unix login environment and uses your home directory if the
launcher started in the filesystem root. Explicit session directories take precedence.

## What differs from a terminal

- `theme.name = "system"` follows `theme.dark` and `theme.light` as the OS switches appearance.
  Symbolic ANSI colors use the active theme. Terminal palette probes and UTF-8 capability checks
  are unnecessary in the native window.
- `rozi-desktop doctor` identifies the native window host. Use `rozi doctor` to inspect a
  terminal.
- `$EDITOR` for config and scrollback still opens inside a pane. Use the window manager to
  move, resize, or close the client. To restart the native client in place, run **Restart rozi**
  (close extra windows first when more than one window is open).
- Pane graphics and mouse input use the desktop frontend. Clipboard writes, URLs, and
  notifications from remote panes follow the same rozi permissions as local panes.
