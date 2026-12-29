use std::fs;
use std::path::PathBuf;

use tui_lipan::prelude::*;
use tui_lipan::style::{expand_theme_colors, parse_theme_color, resolve_theme_table};
use tui_lipan::{ColorGradient, ColorScheme, HostTerminalColors};

use crate::state::{RoziChrome, RoziColor, ThemePreset, ensure_rozi_color};

use super::file::config_home;
use super::schema::ThemeChoice;

/// Directory holding custom theme files. Each `*.toml` file is a theme named by its stem.
pub fn themes_dir() -> PathBuf {
    config_home().join("themes")
}

/// Path a custom theme named `name` would live at (whether or not it exists).
pub fn custom_theme_path(name: &str) -> PathBuf {
    themes_dir().join(format!("{name}.toml"))
}

/// Every custom theme file in [`themes_dir`], as `(name, path)`, sorted by name.
pub fn list_custom_themes() -> Vec<(String, PathBuf)> {
    let Ok(read_dir) = fs::read_dir(themes_dir()) else {
        return Vec::new();
    };
    let mut entries = read_dir
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "toml"))
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_stem()?.to_string_lossy().into_owned();
            Some((name, path))
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries
}

/// The ordered set of selectable themes: `System`, every picker-visible built-in preset not
/// shadowed by a same-named custom file, then every custom theme in [`themes_dir`].
pub fn theme_choices() -> Vec<ThemeChoice> {
    build_theme_choices(list_custom_themes())
}

fn build_theme_choices(custom: Vec<(String, PathBuf)>) -> Vec<ThemeChoice> {
    let shadows_system = custom
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("system"));
    let mut choices = if shadows_system {
        Vec::new()
    } else {
        vec![ThemeChoice::System]
    };
    for light in [false, true] {
        let mut presets = ThemePreset::all()
            .into_iter()
            .filter(|preset| {
                *preset != ThemePreset::ANSI
                    && preset.is_light() == light
                    && !custom.iter().any(|(name, _)| name == preset.id())
            })
            .collect::<Vec<_>>();
        presets.sort_by_key(|preset| preset.label());
        for preset in presets {
            choices.push(ThemeChoice::Builtin(preset));
        }
    }
    for (name, path) in custom {
        choices.push(ThemeChoice::Custom { name, path });
    }
    choices
}

/// Resolve a `[theme].name` to its choice. A custom file shadows the reserved `system` name
/// and any built-in preset. Returns `None` when the name matches nothing.
pub fn resolve_choice(name: &str) -> Option<ThemeChoice> {
    let path = custom_theme_path(name);
    if path.is_file() {
        return Some(ThemeChoice::Custom {
            name: name.to_string(),
            path,
        });
    }
    if name.eq_ignore_ascii_case("system") {
        return Some(ThemeChoice::System);
    }
    ThemePreset::parse(name).map(ThemeChoice::Builtin)
}

#[derive(Debug)]
pub struct ResolvedTheme {
    pub theme: Theme,
    /// The file to hot-reload while this theme is active (custom themes only).
    pub watch_path: Option<PathBuf>,
    pub warnings: Vec<String>,
    /// The named custom file exists but did not parse. `theme` is then the Lipan fallback.
    pub load_failed: bool,
}

/// Lipan with no chrome extension.
///
/// Custom theme files and the hot-reload watcher overlay TOML onto this. [`ThemePreset::LIPAN`]'s
/// theme already carries a chrome color copied from Lipan's accent, and a later `[accent]` overlay
/// leaves that extension in place.
pub(crate) fn custom_theme_base() -> Theme {
    Theme::lipan()
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlRoziChrome {
    header: Option<String>,
    pane_focus: Option<String>,
    workspace_active: Option<String>,
    tab_active: Option<String>,
    picker_selection: Option<String>,
    label: Option<String>,
    pane_focus_gradient: Option<TomlBorderGradient>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlBorderGradient {
    start: String,
    middle: Option<String>,
    end: String,
}

impl TomlBorderGradient {
    fn resolve(self) -> tui_lipan::Result<ColorGradient> {
        let rgb = |value: &str| match parse_theme_color(value)? {
            color @ Color::Rgb(..) => Ok(color),
            _ => Err(theme_error("pane focus gradient stops must be RGB colors")),
        };
        let gradient = ColorGradient::new(rgb(&self.start)?, rgb(&self.end)?);
        match self.middle {
            Some(middle) => Ok(gradient.with_center(rgb(&middle)?)),
            None => Ok(gradient),
        }
    }
}

fn theme_error(message: impl Into<String>) -> tui_lipan::Error {
    tui_lipan::Error::ThemeReload {
        message: message.into(),
    }
}

pub(crate) fn load_custom_theme(path: &std::path::Path) -> tui_lipan::Result<Theme> {
    let source = fs::read_to_string(path)?;
    parse_custom_theme(&source)
}

fn parse_custom_theme(source: &str) -> tui_lipan::Result<Theme> {
    let mut table =
        toml::from_str::<toml::Table>(source).map_err(|error| theme_error(error.to_string()))?;
    expand_theme_colors(&mut table)?;
    let chrome = table
        .remove("rozi")
        .map(toml::Value::try_into::<TomlRoziChrome>)
        .transpose()
        .map_err(|error| theme_error(format!("[rozi]: {error}")))?
        .unwrap_or_default();

    // Let an explicit accent continue to supply custom headers outside the Rozi pair.
    let inherit_header = !table.contains_key("accent");
    let mut theme = resolve_theme_table(
        table,
        custom_theme_base(),
        |name| match ThemePreset::parse(name) {
            Some(preset @ (ThemePreset::ROZI | ThemePreset::ROZI_LIGHT)) => Some(preset.theme()),
            Some(preset) if inherit_header => Some(preset.theme()),
            _ => None,
        },
    )?;
    let color = |value: Option<String>| value.as_deref().map(parse_theme_color).transpose();
    if let Some(header) = color(chrome.header)? {
        theme = theme.with_extension(RoziColor {
            style: Style::new().fg(header),
        });
    }
    Ok(ensure_rozi_color(theme).with_extension(RoziChrome {
        pane_focus: color(chrome.pane_focus)?,
        workspace_active: color(chrome.workspace_active)?,
        tab_active: color(chrome.tab_active)?,
        picker_selection: color(chrome.picker_selection)?,
        label: color(chrome.label)?,
        pane_focus_gradient: chrome
            .pane_focus_gradient
            .map(TomlBorderGradient::resolve)
            .transpose()?,
    }))
}

/// How rozi-desktop resolves `name = "system"` from the OS appearance.
pub struct DesktopSystemTheme<'a> {
    pub scheme: Option<ColorScheme>,
    pub dark: &'a str,
    pub light: &'a str,
}

/// Resolve a `[theme].name` to a concrete theme. `host_colors` supplies the probed terminal
/// palette for the reserved `system` name; an unknown name falls back to the default theme and a
/// custom file that fails to load falls back to Lipan, the base its `extends` defaults to, both
/// with a warning.
pub fn resolve_theme(name: &str, host_colors: Option<HostTerminalColors>) -> ResolvedTheme {
    resolve_theme_with(name, host_colors, None)
}

/// Resolve a theme, using `desktop` when `system` should follow the OS appearance instead of the
/// host terminal palette.
pub fn resolve_theme_with(
    name: &str,
    host_colors: Option<HostTerminalColors>,
    desktop: Option<DesktopSystemTheme<'_>>,
) -> ResolvedTheme {
    let fallback = custom_theme_base();
    let mut warnings = Vec::new();
    let choice = match resolve_choice(name) {
        Some(choice) => choice,
        None => {
            warnings.push(format!("Unknown theme `{name}`; using rozi"));
            ThemeChoice::Builtin(ThemePreset::ROZI)
        }
    };
    match choice {
        ThemeChoice::System => {
            if let Some(desktop) = desktop {
                return resolve_desktop_system(desktop, host_colors, warnings);
            }
            let theme = ensure_rozi_color(
                host_colors.map(Theme::from_host_colors).unwrap_or_else(|| {
                    warnings.push(
                        "System theme unavailable because terminal colors could not be queried; using ANSI"
                            .to_string(),
                    );
                    ThemePreset::ANSI.theme()
                }),
            );
            ResolvedTheme {
                theme,
                watch_path: None,
                warnings,
                load_failed: false,
            }
        }
        ThemeChoice::Builtin(preset) => ResolvedTheme {
            theme: preset.theme(),
            watch_path: None,
            warnings,
            load_failed: false,
        },
        ThemeChoice::Custom { path, .. } => {
            let (theme, load_failed) = match load_custom_theme(&path) {
                Ok(theme) => (theme, false),
                Err(err) => {
                    warnings.push(format!("Theme load failed for {}: {err}", path.display()));
                    (ensure_rozi_color(fallback), true)
                }
            };
            ResolvedTheme {
                theme,
                watch_path: Some(path),
                warnings,
                load_failed,
            }
        }
    }
}

fn resolve_desktop_system(
    desktop: DesktopSystemTheme<'_>,
    host_colors: Option<HostTerminalColors>,
    mut warnings: Vec<String>,
) -> ResolvedTheme {
    let paired_name = match desktop.scheme {
        Some(ColorScheme::Light) => desktop.light,
        _ => desktop.dark,
    };
    let paired_name = paired_name.trim();
    let fallback = match desktop.scheme {
        Some(ColorScheme::Light) => ThemePreset::ROZI_LIGHT,
        _ => ThemePreset::ROZI,
    };
    // `system.toml` still shadows the name. Only the reserved system choice is circular.
    if matches!(resolve_choice(paired_name), Some(ThemeChoice::System)) {
        warnings.push(format!(
            "System theme cannot pair with itself; using {}",
            fallback.id()
        ));
        return ResolvedTheme {
            theme: fallback.theme(),
            watch_path: None,
            warnings,
            load_failed: false,
        };
    }
    let mut resolved = resolve_theme(paired_name, host_colors);
    if let Some(warning) = resolved
        .warnings
        .iter_mut()
        .find(|warning| warning.starts_with("Unknown theme"))
    {
        *warning = format!("Unknown theme `{paired_name}`; using {}", fallback.id());
        resolved.theme = fallback.theme();
    }
    warnings.append(&mut resolved.warnings);
    resolved.warnings = warnings;
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ThemePreset;

    #[test]
    fn custom_rozi_theme_parses_chrome_without_replacing_the_inherited_theme() {
        let theme = parse_custom_theme(
            r##"
            extends = "rozi"
            [colors]
            patina = "#87CABE"
            [rozi]
            header = "#E8A77A"
            pane_focus = "$patina"
            tab_active = "#B8A4CB"
            picker_selection = "$patina"
            [rozi.pane_focus_gradient]
            start = "$patina"
            end = "#E8A77A"
        "##,
        )
        .unwrap();

        assert_eq!(theme.surface.backdrop, Color::Rgb(6, 7, 15));
        assert_eq!(
            crate::state::rozi_style(&theme).resolved_fg(),
            Some(Color::Rgb(232, 167, 122))
        );
        let chrome = theme.extension::<RoziChrome>().unwrap();
        assert_eq!(chrome.pane_focus, Some(Color::Rgb(135, 202, 190)));
        assert_eq!(chrome.tab_active, Some(Color::Rgb(184, 164, 203)));
        assert_eq!(chrome.picker_selection, Some(Color::Rgb(135, 202, 190)));
        assert_eq!(
            chrome.pane_focus_gradient.unwrap().color_at(1.0),
            Color::Rgb(232, 167, 122)
        );
    }

    #[test]
    fn custom_themes_can_inherit_or_override_a_secondary_header() {
        let header = |source: &str| {
            let theme = parse_custom_theme(source).unwrap();
            crate::state::rozi_style(&theme).resolved_fg().unwrap()
        };
        assert_eq!(header("extends = 'dracula'"), Color::hex_u24(0x8BE9FD));
        assert_eq!(
            header("extends = 'dracula'\n[accent]\nfg = '#AABBCC'"),
            Color::hex_u24(0xAABBCC)
        );
        assert_eq!(
            header("extends = 'dracula'\n[rozi]\nheader = '#AABBCC'"),
            Color::hex_u24(0xAABBCC)
        );
    }

    #[test]
    fn theme_choices_lead_with_system_then_builtins() {
        let dracula = ThemePreset::parse("dracula").unwrap();
        let choices = build_theme_choices(Vec::new());
        assert_eq!(choices.first(), Some(&ThemeChoice::System));
        assert_eq!(choices.len(), ThemePreset::all().len());
        assert!(choices.contains(&ThemeChoice::Builtin(dracula)));
        assert!(!choices.contains(&ThemeChoice::Builtin(ThemePreset::ANSI)));
        let first_light = choices
            .iter()
            .position(|choice| matches!(choice, ThemeChoice::Builtin(preset) if preset.is_light()))
            .expect("light themes should be selectable");
        assert!(choices[1..first_light].iter().all(|choice| {
            matches!(choice, ThemeChoice::Builtin(preset) if !preset.is_light())
        }));
        for section in [&choices[1..first_light], &choices[first_light..]] {
            let labels = section.iter().map(ThemeChoice::label).collect::<Vec<_>>();
            assert!(labels.windows(2).all(|pair| pair[0] <= pair[1]));
        }
        let catppuccin = choices
            .iter()
            .filter_map(|choice| match choice {
                ThemeChoice::Builtin(preset) if preset.label().starts_with("Catppuccin") => {
                    Some(preset.label())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            catppuccin,
            [
                "Catppuccin Frappe",
                "Catppuccin Macchiato",
                "Catppuccin Mocha",
                "Catppuccin Latte",
            ]
        );
    }

    #[test]
    fn custom_theme_shadows_same_named_builtin() {
        let custom = vec![("dracula".to_string(), PathBuf::from("/themes/dracula.toml"))];
        let choices = build_theme_choices(custom);
        // The built-in dracula is dropped in favour of the custom file of the same name.
        assert!(!choices.contains(&ThemeChoice::Builtin(
            ThemePreset::parse("dracula").unwrap()
        )));
        assert_eq!(
            choices.last(),
            Some(&ThemeChoice::Custom {
                name: "dracula".to_string(),
                path: PathBuf::from("/themes/dracula.toml"),
            })
        );
        assert_eq!(choices.iter().filter(|c| c.label() == "dracula").count(), 1);
    }

    #[test]
    fn custom_system_file_replaces_the_system_row() {
        let custom = vec![("system".to_string(), PathBuf::from("/themes/system.toml"))];
        let choices = build_theme_choices(custom);
        assert!(!choices.contains(&ThemeChoice::System));
        assert_eq!(
            choices
                .iter()
                .filter(|choice| choice.id() == "system")
                .count(),
            1
        );
        assert!(matches!(
            choices.iter().find(|choice| choice.id() == "system"),
            Some(ThemeChoice::Custom { .. })
        ));
    }

    #[test]
    fn desktop_system_theme_follows_the_paired_presets() {
        let dark = resolve_theme_with(
            "system",
            None,
            Some(DesktopSystemTheme {
                scheme: Some(ColorScheme::Dark),
                dark: "nord",
                light: "rozi-light",
            }),
        );
        assert_eq!(
            dark.theme.surface.backdrop,
            ThemePreset::parse("nord").unwrap().theme().surface.backdrop
        );
        assert!(dark.warnings.is_empty());

        let light = resolve_theme_with(
            "system",
            None,
            Some(DesktopSystemTheme {
                scheme: Some(ColorScheme::Light),
                dark: "nord",
                light: "rozi-light",
            }),
        );
        assert_eq!(light.theme, ThemePreset::ROZI_LIGHT.theme());

        let unknown = resolve_theme_with(
            "system",
            None,
            Some(DesktopSystemTheme {
                scheme: None,
                dark: "not-a-theme",
                light: "rozi-light",
            }),
        );
        assert_eq!(unknown.theme, ThemePreset::ROZI.theme());
        assert!(
            unknown
                .warnings
                .iter()
                .any(|warning| warning.contains("not-a-theme"))
        );
        assert!(
            unknown
                .warnings
                .iter()
                .any(|warning| warning.ends_with("using rozi"))
        );

        let unknown_light = resolve_theme_with(
            "system",
            None,
            Some(DesktopSystemTheme {
                scheme: Some(ColorScheme::Light),
                dark: "rozi",
                light: "not-a-theme",
            }),
        );
        assert_eq!(unknown_light.theme, ThemePreset::ROZI_LIGHT.theme());
        assert!(
            unknown_light
                .warnings
                .iter()
                .any(|warning| warning.contains("using rozi-light"))
        );

        let recursive = resolve_theme_with(
            "system",
            None,
            Some(DesktopSystemTheme {
                scheme: Some(ColorScheme::Light),
                dark: "rozi",
                light: "system",
            }),
        );
        assert_eq!(recursive.theme, ThemePreset::ROZI_LIGHT.theme());
        assert!(
            recursive
                .warnings
                .iter()
                .any(|warning| warning.contains("pair with itself"))
        );
    }

    #[test]
    fn an_explicit_theme_ignores_desktop_appearance() {
        let resolved = resolve_theme_with(
            "tokyo-night",
            None,
            Some(DesktopSystemTheme {
                scheme: Some(ColorScheme::Light),
                dark: "rozi",
                light: "rozi-light",
            }),
        );
        assert_eq!(
            resolved.theme,
            ThemePreset::parse("tokyo-night").unwrap().theme()
        );
        assert!(resolved.warnings.is_empty());
    }

    #[test]
    fn resolve_theme_falls_back_to_the_default_theme_for_unknown_name() {
        let resolved = resolve_theme("definitely-not-a-real-theme-xyz", None);
        assert_eq!(resolved.theme, ThemePreset::ROZI.theme());
        assert!(!resolved.warnings.is_empty());
        assert!(resolved.watch_path.is_none());
    }

    #[test]
    fn custom_theme_without_extends_takes_chrome_from_its_accent() {
        let dir = std::env::temp_dir().join(format!("rozi-theme-accent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("green.toml");
        std::fs::write(&path, "[accent]\nfg = \"#00FF00\"\n").unwrap();

        let theme = load_custom_theme(&path).unwrap_or_else(|err| panic!("{err}"));
        let _ = std::fs::remove_dir_all(&dir);

        let green = Some(Color::hex_u24(0x00FF00).into());
        assert_eq!(theme.accent.fg, green);
        assert_eq!(crate::state::rozi_style(&theme).fg, green);
        assert_ne!(
            crate::state::rozi_style(&theme).fg,
            crate::state::rozi_style(&ThemePreset::LIPAN.theme()).fg
        );
    }

    #[test]
    fn system_theme_falls_back_to_ansi_when_host_colors_are_unavailable() {
        let resolved = resolve_theme("system", None);

        assert_eq!(resolved.theme, ThemePreset::ANSI.theme());
        assert_eq!(resolved.warnings.len(), 1);
        assert!(resolved.warnings[0].contains("using ANSI"));
    }
}
