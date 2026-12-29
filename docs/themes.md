# Themes

A theme sets the colors of rozi's interface and the ANSI palette that programs in panes use. This
page covers choosing a built-in theme, following the host terminal's colors, and writing your own
theme file.

## Choose a built-in theme

Open **Settings**, choose **Theme**, and select a theme. rozi previews the highlighted theme as you
move through the list. Selecting one writes `[theme].name` to `config.toml`.

You can also set it directly:

```toml
[theme]
name = "tokyo-night"
```

<CaptureGallery title="~/src/rozi — dev">
<img src="./assets/captures/workspace.webp" alt="A rozi workspace in the default rozi theme with Neovim, lazygit, btop, and a shell" data-label="rozi" data-code='[theme]\nname = "rozi"'>
<img src="./assets/captures/theme-catppuccin-mocha.webp" alt="The same workspace in the Catppuccin Mocha theme" data-label="catppuccin-mocha" data-code='[theme]\nname = "catppuccin-mocha"'>
<img src="./assets/captures/theme-tokyo-night.webp" alt="The same workspace in the Tokyo Night theme" data-label="tokyo-night" data-code='[theme]\nname = "tokyo-night"'>
<img src="./assets/captures/theme-gruvbox-dark.webp" alt="The same workspace in the Gruvbox Dark theme" data-label="gruvbox-dark" data-code='[theme]\nname = "gruvbox-dark"'>
<img src="./assets/captures/theme-nord.webp" alt="The same workspace in the Nord theme" data-label="nord" data-code='[theme]\nname = "nord"'>
<img src="./assets/captures/theme-rose-pine-dawn.webp" alt="The same workspace in the light Rose Pine Dawn theme" data-label="rose-pine-dawn" data-code='[theme]\nname = "rose-pine-dawn"'>
</CaptureGallery>

Programs in panes that use the 16 ANSI colors, as most do, follow the theme too.

| Id | Label |
| --- | --- |
| `rozi` | Rozi, the default |
| `rozi-light` | Rozi Light |
| `lipan` | Lipan |
| `one-dark` | One Dark |
| `dracula` | Dracula |
| `nord` | Nord |
| `gruvbox-dark` | Gruvbox Dark |
| `gruvbox-light` | Gruvbox Light |
| `catppuccin-mocha` | Catppuccin Mocha |
| `catppuccin-frappe` | Catppuccin Frappe |
| `catppuccin-macchiato` | Catppuccin Macchiato |
| `catppuccin-latte` | Catppuccin Latte |
| `tokyo-night` | Tokyo Night |
| `tokyo-night-day` | Tokyo Night Day |
| `solarized-dark` | Solarized Dark |
| `solarized-light` | Solarized Light |
| `monokai` | Monokai |
| `rose-pine` | Rose Pine |
| `rose-pine-moon` | Rose Pine Moon |
| `rose-pine-dawn` | Rose Pine Dawn |
| `kanagawa` | Kanagawa |
| `everforest` | Everforest |
| `everforest-light-hard` | Everforest Light Hard |
| `flexoki-dark` | Flexoki Dark |
| `flexoki-light` | Flexoki Light |
| `ayu-dark` | Ayu Dark |
| `ayu-mirage` | Ayu Mirage |
| `ayu-light` | Ayu Light |
| `nightfox` | Nightfox |
| `nordfox` | Nordfox |
| `night-owl` | Night Owl |
| `material-palenight` | Material Palenight |
| `oxocarbon` | Oxocarbon |
| `zenburn` | Zenburn |

Built-in theme ids are case-insensitive, and underscores and spaces count as hyphens. Common short
forms such as `onedark`, `tokyonight`, `gruvbox`, `catppuccin`, and `solarized` also work.

`ansi` is a valid config value that uses the host terminal's ANSI colors. It is not shown in the
picker.

An unknown theme name falls back to `rozi` with a warning.

## System

`name = "system"` follows the environment.

In a terminal, rozi builds the theme from the host terminal's foreground, background, and all 16
ANSI colors, and updates them when that theme changes. If the terminal does not answer rozi's
color query, rozi warns and uses `ansi` for that run. `system` stays configured, and rozi tries
again at the next launch.

In rozi-desktop, `system` uses the theme named by `dark` or `light`, following the operating
system's appearance. An appearance the desktop has not reported uses `dark`.

```toml
[theme]
name = "system"
dark = "rozi"
light = "rozi-light"
```

A file named `system.toml` in the themes directory replaces `system`.

An app that follows a host over SSH without a terminal of its own, such as a phone app, can show the
host's theme and change with it. For `system` it gets both `dark` and `light`, as rozi-desktop does.

To keep your chosen theme but use the host terminal's background behind panes, turn on
**Appearance › Background › Follows terminal** in Settings, or set:

```toml
[pane]
background_follows_terminal = true
```

With either one, a translucent host terminal shows through the background.

The sidebar normally uses the theme's raised element color. To give it the same backdrop as the
panes instead, turn on **Bars › Sidebar › Follows canvas** in Settings, or set:

```toml
[sidebar]
background_follows_canvas = true
```

## Create a custom theme

1. Create a TOML file in the `themes` directory inside your config directory:
   `~/.config/rozi/themes/` (or `$XDG_CONFIG_HOME/rozi/themes/`) on Linux and macOS, and
   `%APPDATA%\rozi\themes\` on Windows. The filename without `.toml` is the theme id.
2. Pick a starting theme with `extends`, and override only what you want to change:

   ```toml
   # ~/.config/rozi/themes/my-nord.toml
   extends = "nord"

   [accent]
   fg = "#ff79c6"

   [status]
   success = "#50fa7b"
   error = "#ff5555"
   ```

3. Select `my-nord` in **Settings › Theme**, or set `name = "my-nord"` under `[theme]`.

A custom file with the same id as a built-in theme, or named `system`, replaces it.

`extends` is optional; without it, the theme starts from `lipan`. It accepts every built-in theme
and `ansi`. It does not accept `system`. Matching ignores case, hyphens,
underscores, and spaces. A theme file can use `[palette]` instead of `extends` when another
program only has a background, a foreground, and ANSI colors to give rozi. Rozi reloads the file
when it changes, so that program can publish the theme by writing this file.

While a custom theme is active, rozi reloads it when the file changes. Unknown keys and undefined
color names are theme errors. An invalid edit leaves the current theme visible and shows a warning.
Selecting an invalid theme uses `lipan` until the file is fixed.

## Theme file reference

A custom theme lists only the fields it changes. Every omitted field keeps its value from
`extends`.

### Top-level fields

The style tables are `primary`, `accent`, `selection`, `text_selection`, `focus`, `hover`, `border`,
and `muted`. Each accepts the [style fields](#style-fields) below.

`primary` is ordinary text. `accent` covers focus, active state, and highlights. Headers, directory
names, and section titles inherit the preset's header color. For example, Dracula pairs cyan
headings with purple highlights. Setting `[accent]` also changes the header outside the two rozi
presets. Set `rozi.header` to choose a separate color.

The other top-level fields are:

| Field | Shape |
| --- | --- |
| `extends` | preset id. Not together with `[palette]` |
| `[palette]` | `background` and `foreground`, plus optional `accent`, `cursor`, `selection`, `selection_foreground`, `border`, `muted`, and `ansi` (exactly 16 colors). Rozi derives the rest of the theme, including light or dark surfaces. Any other table on this page overrides that derivation |
| `focus_decoration` | boolean |
| `border_active` | color |
| `caret` | `shape`, `color`, `blinking` |
| `surface` | `panel`, `element`, `menu`, `backdrop` |
| `status` | `success`, `warning`, `error`, `info` |
| `file_icons` | `azure`, `blue`, `cyan`, `green`, `grey`, `orange`, `purple`, `red`, `yellow` |
| `git_status` | `modified`, `added`, `deleted`, `renamed`, `untracked`, `conflicted` |
| `diff` | `context`, `added`, `removed`, `empty`, `added_word`, `removed_word`, `added_marker`, `removed_marker`, `context_line_number`, `added_line_number`, `removed_line_number`, `context_separator_style`, `patch_header` |
| `document` | `heading_styles`, `code_inline`, `code_block`, `emphasis`, `strong`, `strikethrough`, `link`, `blockquote_bar`, `table_border`, `table_header`, `hr`, `list_item`, `list_enumeration`, `diagram_node_fill_style`, `diagram_node_border_style`, `diagram_node_label_style`, `diagram_edge_style`, `diagram_muted_style`, `code_block_header` |
| `syntax` | `comment`, `keyword`, `string`, `number`, `constant`, `function`, `builtin`, `type_name`, `variable`, `parameter`, `operator`, `tag`, `attribute` |
| `input` | `focus` style |
| `text_area` | `focus` style |
| `document_view` | `focus` style |
| `hex_area` | `focus`, `cursor` styles |
| `terminal` | `focus` style, `ansi` slot overrides |
| `colors` | Named color literals, referenced with `$name` |
| `rozi` | [Interface colors](#customize-rozi-chrome) and `pane_focus_gradient` |
| `scrollbar` | `track`, `thumb`, `thumb_focus` colors |
| `splitter` | `hover`, `active` colors |

`heading_styles` is an array of six style tables. Caret `shape` is `block`, `bar`, `underline`, or `terminal_default`.

The global [`cursor.blink`](configuration.md#cursor-blinking) preference takes precedence over
the theme blink value. With `inherit`, the theme blink value is the fallback when the host terminal
does not report its cursor preference.

### Style fields

Every style table accepts:

- `fg`, `bg`, and `underline_color`
- `bold`, `dim`, `italic`, `underline`, `reverse`, and `strikethrough`
- `dim_amount` from `0.0` to `1.0`
- `tint = { color = "…", alpha = 0.0 }`

`fg`, `bg`, and `underline_color` accept solid colors and colors with alpha. Palette fields such as
`status.error` accept solid colors only.

### Color values

Solid colors can be written as:

- hex, such as `"#82aaff"`
- ANSI names, such as `"cyan"` or `"darkgray"`
- `indexed(0)` through `indexed(255)`
- `rgb(r,g,b)` with channels from 0 to 255

Style color fields also accept `"#RRGGBBAA"` and `rgba(r,g,b,a)`. Alpha is an integer from 0 to 255
or a decimal from `0.0` to `1.0`.

### Customize rozi chrome

Use solid colors in `[rozi]` to distinguish the focused pane, active tab and selected command.
These settings leave the terminal palette and text selection unchanged.

| Color | Controls | Default |
| --- | --- | --- |
| `header` | Headings, directories and section titles | Preset header or custom accent |
| `pane_focus` | Focused pane border and highlighted title bar | `border_active` |
| `tab_active` | Active sidebar, picker and workspace tabs | `border_active` |
| `workspace_active` | Active workspace tab only | `tab_active` |
| `picker_selection` | Selected picker and context menu rows, focused dialog buttons and the sidebar keyboard cursor tint | `border_active` |
| `label` | Preferred text color for tabs and badges, adjusted for contrast | `surface.backdrop` on active tabs and badges, `surface.menu` on inactive tabs |

Active tabs, badges and selected picker rows fall back to black or white if the preferred text
color has too little contrast. The `label` setting leaves picker rows unchanged.

Actions awaiting confirmation keep their warning or error color. Use `[input.focus]` to style
the focused search field separately from the selected row.

```toml
extends = "rozi"

[colors]
patina = "#87CABE"
copper = "#E8A77A"

[rozi]
header = "$copper"
pane_focus = "$patina"
tab_active = "#B8A4CB"
workspace_active = "$patina"
picker_selection = "$copper"
label = "#172326"

[rozi.pane_focus_gradient]
start = "$patina"
middle = "#B8A4CB"
end = "$copper"
```

The gradient accepts two or three RGB stops and applies to the focused pane in separate-border
mode on truecolor terminals. Pane alerts, mode indicators and merged borders use solid colors.
See [Copper Patina](https://github.com/tui-lipan/rozi/blob/master/examples/themes/copper-patina.toml)
for a complete theme.

### Use the host background in one theme

Set `surface.backdrop = "backdrop"` to use the host terminal's background in this theme only:

```toml
extends = "nord"

[surface]
backdrop = "backdrop"
```

If the host background is not available, rozi uses the theme's panel color.

## Terminal colors

When you change themes, rozi applies the new theme's terminal palette to existing panes as well as
new ones. `ansi`, and `system` in a terminal, pass the host terminal's palette through more
directly. In a custom
theme, status, accent, and related palette colors supply ANSI slots that the preset or theme file
leaves unspecified. Use `[terminal.ansi]` with keys `"0"` through `"15"` to set the exact slots.

```toml
[terminal.ansi]
"4" = "#205EA6"
"12" = "#174D8A"
```

## Command output colors

When you run rozi's own commands inside a rozi pane, their output follows the theme of the client
that shows the pane. This covers `rozi --help`, the tables printed by commands such as
`rozi list-panes`, and the progress rows of `rozi update` and extension installs.

- Headings, spinners, and the filled part of a download meter use the accent. The terminal
  palette's accent is slightly lighter than the interface accent.
- The first column of a table uses a dimmer accent.
- Muted text and the success, warning, and error colors use the theme's own colors.

Clients with different themes each see the same output in their own colors, and output already on
screen changes color when you switch themes.

Outside rozi, these commands use the default `rozi` palette, since the host terminal has its own
theme. The message printed when you detach from a session uses your active theme's accent and muted
colors. `NO_COLOR` and the other color switches turn styling off everywhere.

See [Terminal features](terminal.md) for clipboard, title, image, and scrollback behavior, which does
not depend on the theme.
