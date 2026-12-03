use std::collections::BTreeMap;

use serde::Deserialize;
use tui_lipan::host::WindowFont;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct DesktopFontFileConfig {
    family: Option<Families>,
    size: Option<f32>,
    ligatures: bool,
    features: BTreeMap<String, FeatureValue>,
    variations: BTreeMap<String, f32>,
    hinting: Option<String>,
    icons: Option<String>,
    adjust_cell_height: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Families {
    One(String),
    Ordered(Vec<String>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum FeatureValue {
    Toggle(bool),
    Value(u32),
}

impl DesktopFontFileConfig {
    pub(super) fn resolve(self, warnings: &mut Vec<String>) -> WindowFont {
        let mut font = WindowFont {
            families: match self.family {
                Some(Families::One(family)) => vec![family],
                Some(Families::Ordered(families)) => families,
                None => Vec::new(),
            },
            ligatures: self.ligatures,
            ..WindowFont::default()
        };
        font.families.retain_mut(|family| {
            *family = family.trim().to_owned();
            if family.is_empty() {
                warn(warnings, "family", "expected a non-empty name");
                return false;
            }
            true
        });
        if let Some(size) = self.size {
            if (WindowFont::MIN_POINTS..=WindowFont::MAX_POINTS).contains(&size) {
                font.points = size;
            } else {
                warn(warnings, "size", "expected 6 to 72 points");
            }
        }
        font.features = self
            .features
            .into_iter()
            .filter_map(|(name, value)| {
                let tag = tag(&name, "features", warnings)?;
                let value = match value {
                    FeatureValue::Toggle(enabled) => u32::from(enabled),
                    FeatureValue::Value(value) => value,
                };
                Some((tag, value))
            })
            .collect();
        font.variations = self
            .variations
            .into_iter()
            .filter_map(|(name, value)| {
                let axis = tag(&name, "variations", warnings)?;
                if value.is_finite() {
                    Some((axis, value))
                } else {
                    warn(
                        warnings,
                        &format!("variations.{name}"),
                        "expected a finite number",
                    );
                    None
                }
            })
            .collect();
        match self.hinting.as_deref() {
            None | Some("light") => {}
            Some("none") => font.hinting = false,
            Some(_) => warn(warnings, "hinting", "expected light or none"),
        }
        match self.icons.as_deref() {
            None | Some("next-blank") => {}
            Some("own-cells") => font.wide_icons = false,
            Some(_) => warn(warnings, "icons", "expected next-blank or own-cells"),
        }
        if let Some(height) = self.adjust_cell_height {
            if height.is_finite() {
                font.adjust_cell_height = height;
            } else {
                warn(warnings, "adjust_cell_height", "expected a finite number");
            }
        }
        font
    }
}

pub(crate) fn validate_desktop_font_setting(key: &str, value: &str) -> Result<(), String> {
    let parsed = toml::from_str::<toml::Table>(&format!("{key} = {value}"))
        .map_err(|error| error.message().to_owned())?;
    if parsed.len() != 1 || !parsed.contains_key(key) {
        return Err("Enter one value".to_owned());
    }
    let file: DesktopFontFileConfig = toml::Value::Table(parsed)
        .try_into()
        .map_err(|error: toml::de::Error| error.message().to_owned())?;
    let mut warnings = Vec::new();
    file.resolve(&mut warnings);
    match warnings.into_iter().next() {
        Some(warning) => Err(warning),
        None => Ok(()),
    }
}

fn tag(name: &str, table: &str, warnings: &mut Vec<String>) -> Option<[u8; 4]> {
    if let Ok(tag) = <[u8; 4]>::try_from(name.as_bytes())
        && tag.iter().all(|byte| matches!(byte, b' '..=b'~'))
    {
        return Some(tag);
    }
    warn(
        warnings,
        &format!("{table}.{name}"),
        "expected a four-character OpenType tag",
    );
    None
}

fn warn(warnings: &mut Vec<String>, key: &str, reason: &str) {
    warnings.push(format!("Ignored desktop.font.{key} ({reason})"));
}
