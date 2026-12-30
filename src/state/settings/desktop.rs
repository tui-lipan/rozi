use crate::config::{
    Config, DesktopEffects, DesktopMacosOptionAsAlt, DesktopMacosTitlebar, DesktopPaneEffects,
    DesktopSecondInstance, InputFrontend,
};

use super::SettingsChoiceRing;

#[derive(Clone, Copy)]
pub enum DesktopSetting {
    Family,
    Size,
    Ligatures,
    BackgroundOpacity,
    Titlebar,
    OptionAsAlt,
    SecondInstance,
    Effects,
    PaneEffects,
    FloatingActiveOpacity,
    FloatingInactiveOpacity,
}

impl DesktopSetting {
    /// Whether a saved change waits for the next launch. The others apply as soon as they save.
    pub(crate) fn needs_relaunch(self) -> bool {
        matches!(
            self,
            Self::Titlebar | Self::OptionAsAlt | Self::SecondInstance
        )
    }

    pub(crate) fn available_on(self, frontend: InputFrontend) -> bool {
        match frontend {
            InputFrontend::Terminal => false,
            InputFrontend::Desktop => !matches!(self, Self::Titlebar | Self::OptionAsAlt),
            InputFrontend::MacosDesktop => true,
        }
    }

    pub(crate) fn path(self) -> (&'static str, &'static str) {
        use DesktopSetting::*;
        let key = match self {
            BackgroundOpacity => return ("desktop", "background_opacity"),
            Titlebar => return ("desktop", "macos_titlebar"),
            OptionAsAlt => return ("desktop", "macos_option_as_alt"),
            SecondInstance => return ("desktop", "second_instance"),
            Effects => return ("desktop", "effects"),
            PaneEffects => return ("desktop", "pane_effects"),
            FloatingActiveOpacity => return ("desktop", "floating_active_opacity"),
            FloatingInactiveOpacity => return ("desktop", "floating_inactive_opacity"),
            Family => "family",
            Size => "size",
            Ligatures => "ligatures",
        };
        ("desktop.font", key)
    }

    fn options(self) -> &'static [(&'static str, &'static str)] {
        use DesktopSetting::*;
        match self {
            Ligatures => &[("Disabled", "false"), ("Enabled", "true")],
            PaneEffects => &[
                ("Off", "off"),
                ("Floating only", "floating"),
                ("All panes", "all"),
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
            Effects => &[("Full", "full"), ("Plain", "plain")],
            _ => &[],
        }
    }

    fn choice_index(self, config: &Config) -> usize {
        use DesktopSetting::*;
        match self {
            Ligatures => usize::from(config.desktop_font.ligatures),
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
            Effects => usize::from(config.desktop_effects == DesktopEffects::Plain),
            PaneEffects => match config.desktop_pane_effects {
                DesktopPaneEffects::Off => 0,
                DesktopPaneEffects::Floating => 1,
                DesktopPaneEffects::All => 2,
            },
            _ => 0,
        }
    }

    pub(crate) fn is_binary(self) -> bool {
        self.options().len() == 2
    }

    pub(crate) fn apply_choice(self, config: &mut Config, index: usize) -> bool {
        use DesktopSetting::*;
        match self {
            Ligatures if index < 2 => {
                config.desktop_font.ligatures = index == 1;
                true
            }
            Titlebar if index < 2 => {
                config.desktop_macos_titlebar = if index == 1 {
                    DesktopMacosTitlebar::Native
                } else {
                    DesktopMacosTitlebar::Themed
                };
                true
            }
            OptionAsAlt => {
                config.desktop_macos_option_as_alt = match index {
                    0 => DesktopMacosOptionAsAlt::None,
                    1 => DesktopMacosOptionAsAlt::Left,
                    2 => DesktopMacosOptionAsAlt::Right,
                    3 => DesktopMacosOptionAsAlt::Both,
                    _ => return false,
                };
                true
            }
            SecondInstance if index < 2 => {
                config.desktop_second_instance = if index == 1 {
                    DesktopSecondInstance::NewWindow
                } else {
                    DesktopSecondInstance::Focus
                };
                true
            }
            PaneEffects => {
                config.desktop_pane_effects = match index {
                    0 => DesktopPaneEffects::Off,
                    1 => DesktopPaneEffects::Floating,
                    2 => DesktopPaneEffects::All,
                    _ => return false,
                };
                true
            }
            Effects if index < 2 => {
                config.desktop_effects = if index == 1 {
                    DesktopEffects::Plain
                } else {
                    DesktopEffects::Full
                };
                true
            }
            _ => false,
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
        match self {
            Self::Family if config.desktop_font.families.is_empty() => SYSTEM_MONOSPACE.to_owned(),
            Self::Family => config.desktop_font.families.join(", "),
            Self::Size => format!("{} pt", config.desktop_font.points),
            Self::BackgroundOpacity => {
                format!(
                    "{}%",
                    (config.desktop_background_opacity * 100.0).round() as u16
                )
            }
            Self::FloatingActiveOpacity => percent(config.desktop_floating_active_opacity),
            Self::FloatingInactiveOpacity => percent(config.desktop_floating_inactive_opacity),
            _ => self.options()[self.choice_index(config)].0.to_owned(),
        }
    }
}

fn percent(opacity: f32) -> String {
    format!("{}%", (opacity * 100.0).round() as u16)
}

const SYSTEM_MONOSPACE: &str = "System monospace";

pub(crate) fn family_choices(
    title: &'static str,
    config: &Config,
    installed: Vec<String>,
) -> SettingsChoiceRing {
    let families = &config.desktop_font.families;
    let mut options = vec![SYSTEM_MONOSPACE.to_owned()];
    options.extend(installed);
    let index = match families.as_slice() {
        [] => 0,
        [family] if let Some(index) = options[1..].iter().position(|name| name == family) => {
            index + 1
        }
        _ => {
            options.push(families.join(", "));
            options.len() - 1
        }
    };
    SettingsChoiceRing {
        title,
        options,
        index,
    }
}

pub(crate) fn family_choice_value(index: usize, label: &str) -> String {
    if index == 0 {
        "[]".to_owned()
    } else {
        string(label)
    }
}

fn string(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}
