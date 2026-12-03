use tui_lipan::TextInput;

use crate::config::{Config, DesktopMacosOptionAsAlt, DesktopMacosTitlebar, DesktopSecondInstance};

use super::SettingsChoiceRing;

#[derive(Clone, Copy)]
pub enum DesktopSetting {
    Family,
    Size,
    Ligatures,
    Features,
    Variations,
    Hinting,
    Icons,
    CellHeight,
    Titlebar,
    Icon,
    OptionAsAlt,
    SecondInstance,
}

pub struct DesktopSettingEditor {
    pub setting: DesktopSetting,
    pub title: &'static str,
    pub input: TextInput,
    pub error: Option<String>,
}

impl DesktopSetting {
    pub(crate) fn path(self) -> (&'static str, &'static str) {
        use DesktopSetting::*;
        let key = match self {
            Titlebar => return ("desktop", "macos_titlebar"),
            Icon => return ("desktop", "icon"),
            OptionAsAlt => return ("desktop", "macos_option_as_alt"),
            SecondInstance => return ("desktop", "second_instance"),
            Family => "family",
            Size => "size",
            Ligatures => "ligatures",
            Features => "features",
            Variations => "variations",
            Hinting => "hinting",
            Icons => "icons",
            CellHeight => "adjust_cell_height",
        };
        ("desktop.font", key)
    }

    fn options(self) -> &'static [(&'static str, &'static str)] {
        use DesktopSetting::*;
        match self {
            Ligatures => &[("Off", "false"), ("On", "true")],
            Hinting => &[("Light", "light"), ("None", "none")],
            Icons => &[
                ("Next blank cell", "next-blank"),
                ("Assigned cells", "own-cells"),
            ],
            Titlebar => &[("Themed", "themed"), ("Native", "native")],
            OptionAsAlt => &[
                ("Neither", "none"),
                ("Left", "left"),
                ("Right", "right"),
                ("Both", "both"),
            ],
            SecondInstance => &[
                ("Focus existing window", "focus"),
                ("Open new window", "new-window"),
            ],
            _ => &[],
        }
    }

    fn choice_index(self, config: &Config) -> usize {
        use DesktopSetting::*;
        match self {
            Ligatures => usize::from(config.desktop_font.ligatures),
            Hinting => usize::from(!config.desktop_font.hinting),
            Icons => usize::from(!config.desktop_font.wide_icons),
            Titlebar => usize::from(config.desktop_macos_titlebar == DesktopMacosTitlebar::Native),
            OptionAsAlt => match config.desktop_macos_option_as_alt {
                DesktopMacosOptionAsAlt::None => 0,
                DesktopMacosOptionAsAlt::Left => 1,
                DesktopMacosOptionAsAlt::Right => 2,
                DesktopMacosOptionAsAlt::Both => 3,
            },
            SecondInstance => {
                usize::from(config.desktop_second_instance == DesktopSecondInstance::NewWindow)
            }
            _ => 0,
        }
    }

    pub(crate) fn choice(self, title: &'static str, config: &Config) -> Option<SettingsChoiceRing> {
        let options = self.options();
        (!options.is_empty()).then(|| SettingsChoiceRing {
            title,
            options: options
                .iter()
                .map(|(label, _)| (*label).to_owned())
                .collect(),
            index: self.choice_index(config),
        })
    }

    pub(crate) fn choice_value(self, index: usize) -> Option<String> {
        let &(_, value) = self.options().get(index)?;
        Some(if matches!(self, Self::Ligatures) {
            value.to_owned()
        } else {
            string(value)
        })
    }

    pub(crate) fn status(self, config: &Config) -> String {
        if let Some((label, _)) = self.options().get(self.choice_index(config)) {
            return (*label).to_owned();
        }
        let font = &config.desktop_font;
        match self {
            Self::Family if font.families.is_empty() => "System monospace".to_owned(),
            Self::Family => font.families.join(", "),
            Self::Size => format!("{} pt", font.points),
            Self::Icon if config.desktop_icon.is_none() => "Rozi icon".to_owned(),
            _ => self.editor_text(config),
        }
    }

    pub(crate) fn editor_text(self, config: &Config) -> String {
        use DesktopSetting::*;
        let font = &config.desktop_font;
        match self {
            Family => match font.families.as_slice() {
                [] => String::new(),
                [name] if !name.starts_with(['[', '"', '\'']) => name.clone(),
                names => {
                    toml::Value::Array(names.iter().cloned().map(toml::Value::String).collect())
                        .to_string()
                }
            },
            Size => font.points.to_string(),
            CellHeight => font.adjust_cell_height.to_string(),
            Features => inline_map(
                font.features
                    .iter()
                    .map(|(tag, value)| (*tag, value.to_string())),
            ),
            Variations => inline_map(
                font.variations
                    .iter()
                    .map(|(tag, value)| (*tag, value.to_string())),
            ),
            Icon => config
                .desktop_icon
                .as_deref()
                .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
            _ => String::new(),
        }
    }

    pub(crate) fn hint(self) -> &'static str {
        match self {
            Self::Family => {
                "Family name or list, e.g. [\"Menlo\", \"Monaco\"]. Empty uses the system font."
            }
            Self::Size => "6 to 72 points",
            Self::CellHeight => "Signed row height adjustment in logical pixels",
            Self::Features => "OpenType values, e.g. { zero = true, ss01 = 1 }",
            Self::Variations => "Variable font axes, e.g. { wght = 500 }",
            Self::Icon => "PNG path. Empty uses the Rozi icon. Relaunch to apply.",
            _ => "",
        }
    }

    pub(crate) fn parse_edit(self, text: &str) -> Result<String, String> {
        let text = text.trim();
        let value = match self {
            Self::Family if text.is_empty() => "[]".to_owned(),
            Self::Family if !text.starts_with(['[', '"', '\'']) => string(text),
            Self::Icon => return Ok(string(text)),
            _ => text.to_owned(),
        };
        let (_, key) = self.path();
        crate::config::validate_desktop_font_setting(key, &value)?;
        Ok(value)
    }
}

fn string(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}

fn inline_map(entries: impl Iterator<Item = ([u8; 4], String)>) -> String {
    let values = entries
        .map(|(tag, value)| format!("{} = {value}", string(&String::from_utf8_lossy(&tag))))
        .collect::<Vec<_>>();
    format!("{{ {} }}", values.join(", "))
}
