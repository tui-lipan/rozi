# Getting started

This guide takes about five minutes. You will create a named session, open a second pane, leave
the session running in the background, and return to it.

## 1. Install rozi

On Linux or macOS:

```bash
curl -fsSL https://rozi.tui-lipan.dev/install | bash
```

On Windows PowerShell:

```powershell
irm https://rozi.tui-lipan.dev/install.ps1 | iex
```

You can also use `cargo install rozi --locked` with Rust 1.96 or newer. See
[Installation](installation.md) for PATH setup, source builds, updates, and rollback.

## 2. Open the session picker

Run:

```bash
rozi
```

The session picker opens. Nothing is running yet: rozi waits for you to choose what to open.

The picker offers two kinds of session:

- A **named session** keeps running after you leave it, until you kill it. Use one for work you
  want to return to.
- A **temporary session** is for quick, throwaway work. Press `Enter` while the list is empty, or
  `Ctrl+T` once it shows sessions, to start one. It closes shortly after you leave it.

## 3. Create a named session

Type `dev` in the picker and press `Ctrl+N`. A new session named `dev` opens with a shell.

The first time a session opens after you install rozi, a **Welcome to rozi** card offers a tour. You
try everything in your own panes and can leave at any time. It has two parts:

1. **The basics.** Pick a theme, borders and other looks with a live preview, then follow five short
   steps in a small card that floats in a corner.
2. **Power features.** Six more steps: workspaces, resizing and layouts, floating panes, the
   scratchpad and sidebar, copy mode and hints, and sessions and extensions.

Press `Enter` to start, or `Esc` to skip it. If you skip, a small reminder stays for a moment, and
clicking it starts the tour. After part 1, `Enter` continues to part 2.

A few keys on the welcome card take you elsewhere: `p` goes straight to the practice steps, `n` to
part 2, `w` to a page with the words rozi uses and your first keys, and `Ctrl+L` to this guide.

The card appears by itself only once, and not if a config file was already in place. To see it
again, choose **Interactive tutorial…** in the command palette.

## 4. Work with panes

Most rozi commands start with the **prefix**, `Ctrl+B` by default. Press `Ctrl+B`, release it,
then press the command key.

Split the screen to open a second pane:

```text
Ctrl+B, then Enter
```

Move focus with:

```text
Ctrl+B, then h, j, k, or l
```

The directions follow Vim: left, down, up, and right. Holding `Alt` and pressing the command key
works too, so `Alt+L` moves focus right. See [Layouts and panes](layouts-and-panes.md) for layouts,
resizing, floating panes, and fullscreen.

## 5. Detach

Leave the named session running:

```text
Ctrl+B, then d
```

rozi exits, but the shells in `dev` keep running in the background.

## 6. Attach again

```bash
rozi sessions attach dev
```

You return to the same live panes and scrollback.

## 7. Find commands and keys

Open the command palette with `Ctrl+B`, then `p`, or by clicking the `rozi` badge. Open the
keybinding help with `Ctrl+B`, then `?`.
Both show your active configuration, including any rebinding.

If you pause after pressing `Ctrl+B`, rozi shows the keys you can press next.

<CaptureGallery title="~/src/rozi — api">
<img src="./assets/captures/which-key.webp" alt="The which-key hint listing the command keys available after Ctrl+B" data-label="After Ctrl+B" data-caption="Pausing after the prefix lists every command key and what it does.">
<img src="./assets/captures/palette.webp" alt="The command palette listing rozi commands with their keys" data-label="Command palette" data-caption="Type in the command palette to find a command. It shows the key if there is one.">
</CaptureGallery>

## Next

- [Core concepts](core-concepts.md) explains panes, workspaces, sessions, and profiles.
- [Overview](overview.md) points to the guides for each part of rozi.
- [Keybindings](keybindings.md) lists the default controls.
- [Customize rozi](customize.md) walks through themes, layouts, pane styles, and keys.
- [Configuration](configuration.md) covers `config.toml` and live reload.
- [Platform support](platform-support.md) lists operating system requirements and differences.
