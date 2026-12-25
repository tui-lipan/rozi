//! The configured theme as plain colors, for a client that draws its own interface.
use serde::{Deserialize, Serialize};
use tui_lipan::prelude::*;
use tui_lipan::{ColorScheme, TerminalColorPalette};

use crate::state::{RoziChrome, rozi_style};

use super::schema::{ThemeChoice, ThemeConfig};
use super::theme::{DesktopSystemTheme, resolve_choice, resolve_theme_with};

/// What `[theme]` in the config comes down to on this host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ThemeReport {
    /// The configured name.
    pub name: String,
    /// The theme, or the one for a dark appearance if `light` is there.
    pub theme: ThemeColors,
    /// The theme for a light appearance, when `name` is `system`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<ThemeColors>,
}

/// A finished theme. Every color is `#rrggbb`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ThemeColors {
    /// Its background is light.
    pub is_light: bool,
    /// Behind panes, which are the lowest surface.
    pub background: String,
    pub panel: String,
    pub element: String,
    pub menu: String,
    pub foreground: String,
    pub muted: String,
    pub border: String,
    pub accent: String,
    /// Headings, directories and section titles.
    pub header: String,
    /// The border of the focused pane.
    pub focus: String,
    pub tab_active: String,
    pub selection: Marked,
    pub text_selection: Marked,
    pub cursor: String,
    pub success: String,
    pub warning: String,
    pub error: String,
    pub info: String,
    pub ansi: Vec<String>,
    pub syntax: SyntaxColors,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Marked {
    pub foreground: String,
    pub background: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SyntaxColors {
    pub comment: String,
    pub keyword: String,
    pub string: String,
    pub number: String,
    pub constant: String,
    pub function: String,
    pub builtin: String,
    pub type_name: String,
    pub variable: String,
    pub parameter: String,
    pub operator: String,
    pub tag: String,
    pub attribute: String,
}

impl ThemeReport {
    /// Reads the configured theme. `None` while the config or a custom theme file cannot be read,
    /// such as halfway through an edit.
    pub(crate) fn read() -> Option<Self> {
        Self::of(&super::file::read_theme_config()?)
    }

    fn of(config: &ThemeConfig) -> Option<Self> {
        // Without a terminal to ask for its colors, `system` is what it is in rozi-desktop.
        let resolve = |scheme| {
            let desktop = DesktopSystemTheme {
                scheme: Some(scheme),
                dark: &config.dark,
                light: &config.light,
            };
            let resolved = resolve_theme_with(&config.name, None, Some(desktop));
            (!resolved.load_failed).then(|| ThemeColors::of(&resolved.theme))
        };
        let theme = resolve(ColorScheme::Dark)?;
        let light = match resolve_choice(&config.name) {
            Some(ThemeChoice::System) => Some(resolve(ColorScheme::Light)?),
            _ => None,
        };
        Some(Self {
            name: config.name.clone(),
            theme,
            light,
        })
    }
}

impl ThemeColors {
    fn of(theme: &Theme) -> Self {
        let terminal = TerminalColorPalette::from_theme(theme, theme.concretize_backdrop(None));
        let background = rgb(terminal.background).unwrap_or((0, 0, 0));
        let foreground = rgb(terminal.foreground).unwrap_or((255, 255, 255));
        let color = |color: Color, or| hex(rgb(Some(color)).unwrap_or(or));
        // A client gets finished colors, so one with alpha is blended with what is behind it.
        let over = |paint: Option<Paint>, (red, green, blue): Rgb| {
            rgb(paint.map(|paint| paint.flatten_over(Color::Rgb(red, green, blue))))
        };
        let text = |style: Style, or| hex(over(style.fg, background).unwrap_or(or));
        let marked = |style: Style| {
            let behind = over(style.bg, background).unwrap_or(background);
            Marked {
                foreground: hex(over(style.fg, behind).unwrap_or(foreground)),
                background: hex(behind),
            }
        };
        let accent = over(theme.accent.fg, background).unwrap_or(foreground);
        let muted = over(theme.muted.fg, background).unwrap_or(foreground);
        let focus = rgb(Some(theme.border_active)).unwrap_or(accent);
        let chrome = theme.extension::<RoziChrome>().copied().unwrap_or_default();
        let syntax = &theme.syntax;
        Self {
            is_light: !Color::Rgb(background.0, background.1, background.2).is_dark(),
            background: hex(background),
            panel: color(theme.surface.panel, background),
            element: color(theme.surface.element, background),
            menu: color(theme.surface.menu, background),
            foreground: hex(foreground),
            muted: hex(muted),
            border: text(theme.border, muted),
            accent: hex(accent),
            header: text(rozi_style(theme), accent),
            focus: hex(rgb(chrome.pane_focus).unwrap_or(focus)),
            tab_active: hex(rgb(chrome.tab_active).unwrap_or(focus)),
            selection: marked(theme.selection),
            text_selection: marked(theme.text_selection),
            cursor: hex(rgb(theme.caret.color).unwrap_or(accent)),
            success: color(theme.status.success, foreground),
            warning: color(theme.status.warning, foreground),
            error: color(theme.status.error, foreground),
            info: color(theme.status.info, foreground),
            ansi: terminal
                .ansi
                .iter()
                .map(|slot| color(*slot, foreground))
                .collect(),
            syntax: SyntaxColors {
                comment: text(syntax.comment, muted),
                keyword: text(syntax.keyword, foreground),
                string: text(syntax.string, foreground),
                number: text(syntax.number, foreground),
                constant: text(syntax.constant, foreground),
                function: text(syntax.function, foreground),
                builtin: text(syntax.builtin, foreground),
                type_name: text(syntax.type_name, foreground),
                variable: text(syntax.variable, foreground),
                parameter: text(syntax.parameter, foreground),
                operator: text(syntax.operator, foreground),
                tag: text(syntax.tag, foreground),
                attribute: text(syntax.attribute, foreground),
            },
        }
    }
}

type Rgb = (u8, u8, u8);

fn rgb(color: Option<Color>) -> Option<Rgb> {
    color.and_then(Color::to_rgb)
}

fn hex((red, green, blue): Rgb) -> String {
    format!("#{red:02x}{green:02x}{blue:02x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_reports_both_appearances_and_another_theme_only_itself() {
        let report = |name: &str| {
            ThemeReport::of(&ThemeConfig {
                name: name.into(),
                dark: "nord".into(),
                light: "rozi-light".into(),
            })
            .unwrap()
        };
        let system = report("system");
        assert_eq!(system.theme, report("nord").theme);
        let light = system.light.unwrap();
        assert!(light.is_light && !system.theme.is_light);
        assert_eq!(light.background, "#f6f5fb");
        assert_eq!(light.accent, "#e2186a");
        assert_eq!(light.selection.background, "#7c3aed");
        assert_eq!(report("rozi-light").theme, light);
        assert_eq!(report("rozi-light").light, None);
    }

    #[test]
    fn a_custom_theme_is_blended_and_a_broken_one_is_not_reported() {
        let _config = crate::test_support::lock_config_file();
        let path = crate::config::custom_theme_path("watched");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let report = |source: &str| {
            std::fs::write(&path, source).unwrap();
            ThemeReport::of(&ThemeConfig {
                name: "watched".into(),
                ..ThemeConfig::default()
            })
        };
        let custom = report(
            r##"
            extends = "rozi-light"
            [surface]
            backdrop = "backdrop"
            panel = "#ffffff"
            [selection]
            fg = "#000000"
            bg = "#00000033"
            "##,
        );
        let broken = report("extends = ");
        std::fs::remove_file(&path).unwrap();
        let colors = custom.unwrap().theme;
        assert!(colors.is_light);
        assert_eq!(colors.background, "#ffffff");
        assert_eq!(colors.selection.background, "#cccccc");
        assert_eq!(broken, None);
    }

    #[test]
    fn every_theme_has_all_of_its_colors() {
        for preset in crate::state::ThemePreset::all() {
            let colors = ThemeColors::of(&preset.theme());
            assert_eq!(colors.ansi.len(), 16, "{}", preset.id());
            assert_ne!(colors.foreground, colors.background, "{}", preset.id());
        }
    }
}
