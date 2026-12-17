use std::time::Duration;

use tui_lipan::animation::{CubicBezier, Easing};

use crate::layout::anim::{
    CursorTrailColor, CursorTrailConfig, CursorTrailMode, CursorTrailMotionStyle, CursorTrailStyle,
    PaneAnimationOverrides, PaneAnimationStyle, PickerAnimationStyle, ScanDirection,
    SessionAnimationStyle, ToastAnimationStyle, WindowAnimationConfig,
};

use super::file::{
    AnimationFileConfig, CursorTrailFileConfig, CursorTrailParticlesFileConfig, CurveSpec,
    PaddingSpec, SessionSpec,
};

/// Cap defensively: padding eats terminal grid on every side, so a large value would leave no
/// usable pane. 8 cells is already generous for a cosmetic inset.
pub const MAX_PANE_PADDING: u16 = 8;

fn clamp_pane_padding(value: u16, warnings: &mut Vec<String>) -> u16 {
    if value > MAX_PANE_PADDING {
        warnings.push(format!(
            "Clamped pane.padding {value} to the maximum of {MAX_PANE_PADDING}"
        ));
        MAX_PANE_PADDING
    } else {
        value
    }
}

/// Resolve a `[pane] padding` spec into `(top, right, bottom, left)` cells using CSS shorthand: one
/// value applies to all sides, two are `[vertical, horizontal]`, four are `[top, right, bottom,
/// left]`. Other array lengths are rejected with a warning and leave the default untouched.
pub(super) fn resolve_pane_padding(
    spec: PaddingSpec,
    warnings: &mut Vec<String>,
) -> Option<(u16, u16, u16, u16)> {
    let sides = match spec {
        PaddingSpec::All(value) => vec![value],
        PaddingSpec::Sides(values) => values,
    };
    match sides.as_slice() {
        [all] => {
            let all = clamp_pane_padding(*all, warnings);
            Some((all, all, all, all))
        }
        [vertical, horizontal] => {
            let vertical = clamp_pane_padding(*vertical, warnings);
            let horizontal = clamp_pane_padding(*horizontal, warnings);
            Some((vertical, horizontal, vertical, horizontal))
        }
        [top, right, bottom, left] => Some((
            clamp_pane_padding(*top, warnings),
            clamp_pane_padding(*right, warnings),
            clamp_pane_padding(*bottom, warnings),
            clamp_pane_padding(*left, warnings),
        )),
        other => {
            warnings.push(format!(
                "Ignored pane.padding with {} value(s) (expected 1, 2, or 4)",
                other.len()
            ));
            None
        }
    }
}

pub(super) fn apply_animations(
    target: &mut WindowAnimationConfig,
    raw: AnimationFileConfig,
    warnings: &mut Vec<String>,
) {
    apply_animation_durations(target, &raw);
    apply_animation_style(
        &mut target.pane_open_style,
        raw.pane_open_style.as_deref().or(raw.pane_style.as_deref()),
        "pane_open_style",
        warnings,
    );
    apply_animation_style(
        &mut target.pane_close_style,
        raw.pane_close_style
            .as_deref()
            .or(raw.pane_style.as_deref()),
        "pane_close_style",
        warnings,
    );
    apply_session_animation(target, raw.session.as_ref(), warnings);
    if let Some(value) = raw.picker.as_deref() {
        match PickerAnimationStyle::parse(value) {
            Some(style) => target.picker = style,
            None => warnings.push(format!(
                "Ignored unknown animations.picker \"{value}\" (expected one of: off, fade, portal, scan)"
            )),
        }
    }
    if let Some(value) = raw.toast.as_deref() {
        match ToastAnimationStyle::parse(value) {
            Some(style) => target.toast = style,
            None => warnings.push(format!(
                "Ignored unknown animations.toast \"{value}\" (expected one of: off, fade, slide)"
            )),
        }
    }
    if let Some(trail) = raw.cursor_trail.as_ref() {
        apply_cursor_trail(&mut target.cursor_trail, trail, warnings);
    }
    apply_animation_flags(target, &raw);
    apply_animation_misc(target, &raw);
    target.pane_overrides = resolve_pane_overrides(&raw, warnings);
}

/// Parse a choice key of `[animations.cursor_trail]`, warning about an unknown value.
fn trail_choice<T: Copy>(
    value: Option<&str>,
    key: &str,
    all: &[T],
    id: fn(T) -> &'static str,
    target: &mut T,
    warnings: &mut Vec<String>,
) {
    let Some(value) = value else {
        return;
    };
    match all
        .iter()
        .copied()
        .find(|choice| id(*choice).eq_ignore_ascii_case(value.trim()))
    {
        Some(choice) => *target = choice,
        None => warnings.push(format!(
            "Ignored unknown animations.cursor_trail.{key} \"{value}\" (expected one of: {})",
            all.iter().copied().map(id).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// A number of `[animations.cursor_trail]` that must lie in `range`; anything else is dropped
/// with a warning rather than clamped, like the other animation overrides.
fn trail_number(
    value: Option<f32>,
    key: &str,
    range: std::ops::RangeInclusive<f32>,
    target: &mut f32,
    warnings: &mut Vec<String>,
) {
    let Some(value) = value else {
        return;
    };
    if value.is_finite() && range.contains(&value) {
        *target = value;
    } else {
        warnings.push(format!(
            "Ignored animations.cursor_trail.{key} = {value} (expected {} to {})",
            range.start(),
            range.end()
        ));
    }
}

/// The longest `settle_ms` or `settle_max_ms` may be: past this the cursor reads as stuck.
const MAX_TRAIL_SETTLE_MS: u64 = 1_000;

/// Apply a `[animations.cursor_trail]` settle wait in milliseconds, warning when it is too long.
fn trail_millis(value: Option<u64>, key: &str, target: &mut Duration, warnings: &mut Vec<String>) {
    let Some(value) = value else {
        return;
    };
    if value <= MAX_TRAIL_SETTLE_MS {
        *target = Duration::from_millis(value);
    } else {
        warnings.push(format!(
            "Ignored animations.cursor_trail.{key} = {value} (expected 0 to {MAX_TRAIL_SETTLE_MS})"
        ));
    }
}

/// `#rrggbb` as a color.
fn hex_color(value: &str) -> Option<(u8, u8, u8)> {
    let hex = value.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let byte = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    Some((byte(0)?, byte(2)?, byte(4)?))
}

fn apply_cursor_trail(
    target: &mut CursorTrailConfig,
    raw: &CursorTrailFileConfig,
    warnings: &mut Vec<String>,
) {
    trail_choice(
        raw.mode.as_deref(),
        "mode",
        CursorTrailMode::all(),
        CursorTrailMode::id,
        &mut target.mode,
        warnings,
    );
    trail_choice(
        raw.motion.as_deref(),
        "motion",
        CursorTrailMotionStyle::all(),
        CursorTrailMotionStyle::id,
        &mut target.motion,
        warnings,
    );
    trail_choice(
        raw.style.as_deref(),
        "style",
        CursorTrailStyle::all(),
        CursorTrailStyle::id,
        &mut target.style,
        warnings,
    );
    if let Some(value) = raw.color.as_deref() {
        match value.trim().to_ascii_lowercase().as_str() {
            "cursor" => target.color = CursorTrailColor::Cursor,
            "accent" => target.color = CursorTrailColor::Accent,
            _ => match hex_color(value) {
                Some((r, g, b)) => target.color = CursorTrailColor::Rgb(r, g, b),
                None => warnings.push(format!(
                    "Ignored animations.cursor_trail.color \"{value}\" (expected cursor, accent, or #rrggbb)"
                )),
            },
        }
    }
    let spring = &mut target.spring;
    trail_number(
        raw.stiffness,
        "stiffness",
        0.0..=1.0,
        &mut spring.stiffness,
        warnings,
    );
    trail_number(
        raw.trailing_stiffness,
        "trailing_stiffness",
        0.0..=1.0,
        &mut spring.trailing_stiffness,
        warnings,
    );
    trail_number(
        raw.trailing_exponent,
        "trailing_exponent",
        0.1..=10.0,
        &mut spring.trailing_exponent,
        warnings,
    );
    trail_number(
        raw.damping,
        "damping",
        0.0..=1.0,
        &mut spring.damping,
        warnings,
    );
    if let Some(value) = raw.glide_ms {
        target.glide_duration = Duration::from_millis(value);
    }
    trail_millis(
        raw.settle_ms,
        "settle_ms",
        &mut target.settle.quiet,
        warnings,
    );
    trail_millis(
        raw.settle_max_ms,
        "settle_max_ms",
        &mut target.settle.max,
        warnings,
    );
    trail_number(
        raw.max_length,
        "max_length",
        0.0..=500.0,
        &mut target.max_length,
        warnings,
    );
    trail_number(
        raw.opacity,
        "opacity",
        0.0..=1.0,
        &mut target.opacity,
        warnings,
    );
    trail_number(raw.taper, "taper", 0.0..=1.0, &mut target.taper, warnings);
    if let Some(value) = raw.glyphs.as_deref() {
        use tui_lipan::CursorTrailGlyphs;
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => target.glyphs = CursorTrailGlyphs::Auto,
            "blocks" => target.glyphs = CursorTrailGlyphs::Blocks,
            "sextants" => target.glyphs = CursorTrailGlyphs::Sextants,
            "octants" => target.glyphs = CursorTrailGlyphs::Octants,
            _ => warnings.push(format!(
                "Ignored unknown animations.cursor_trail.glyphs \"{value}\" (expected one of: auto, blocks, sextants, octants)"
            )),
        }
    }
    if let Some(particles) = raw.particles.as_ref() {
        apply_cursor_trail_particles(target, particles, warnings);
    }
}

fn apply_cursor_trail_particles(
    target: &mut CursorTrailConfig,
    raw: &CursorTrailParticlesFileConfig,
    warnings: &mut Vec<String>,
) {
    let particle = &mut target.particle;
    let mut number = |value, key: &str, range, slot: &mut f32| {
        trail_number(value, &format!("particles.{key}"), range, slot, warnings);
    };
    number(raw.per_cell, "per_cell", 0.0..=20.0, &mut particle.per_cell);
    number(raw.spread, "spread", 0.0..=200.0, &mut particle.spread);
    number(raw.inherit, "inherit", 0.0..=1.0, &mut particle.inherit);
    number(
        raw.gravity,
        "gravity",
        -500.0..=500.0,
        &mut particle.gravity,
    );
    number(raw.drag, "drag", 0.0..=100.0, &mut particle.drag);
    match raw.max {
        Some(0) => warnings.push(
            "Ignored animations.cursor_trail.particles.max = 0 (expected 1 or more)".to_string(),
        ),
        Some(value) => particle.max = value,
        None => {}
    }
    match raw.lifetime_ms {
        Some(0) => warnings.push(
            "Ignored animations.cursor_trail.particles.lifetime_ms = 0 (expected 1 or more)"
                .to_string(),
        ),
        Some(value) => particle.lifetime = Duration::from_millis(value),
        None => {}
    }
}

fn apply_animation_style(
    target: &mut PaneAnimationStyle,
    value: Option<&str>,
    key: &str,
    warnings: &mut Vec<String>,
) {
    let Some(value) = value else {
        return;
    };
    match PaneAnimationStyle::parse(value) {
        Some(style) => *target = style,
        None => warnings.push(format!(
            "Ignored unknown animations.{key} \"{value}\" (expected one of: off, scale, slide, portal, scan, particles)"
        )),
    }
}

fn apply_session_animation(
    target: &mut WindowAnimationConfig,
    session: Option<&SessionSpec>,
    warnings: &mut Vec<String>,
) {
    match session {
        None => {}
        Some(SessionSpec::Enabled(true)) => target.session = SessionAnimationStyle::default(),
        Some(SessionSpec::Enabled(false)) => target.session = SessionAnimationStyle::Off,
        Some(SessionSpec::Style(style)) => match SessionAnimationStyle::parse(style) {
            Some(style) => target.session = style,
            None => warnings.push(format!(
                "Ignored unknown animations.session \"{style}\" (expected one of: off, fade, portal)"
            )),
        },
    }
}

fn apply_animation_flags(target: &mut WindowAnimationConfig, raw: &AnimationFileConfig) {
    for (value, target_value) in [
        (raw.enabled, &mut target.enabled),
        (raw.spawn, &mut target.spawn),
        (raw.close, &mut target.close),
        (raw.fullscreen, &mut target.fullscreen),
        (raw.tile_float, &mut target.tile_float),
        (raw.axis_change, &mut target.axis_change),
        (raw.sidebar, &mut target.sidebar),
        (raw.workspace, &mut target.workspace),
        (raw.focus_chrome, &mut target.focus_chrome),
        (raw.agent_handoff, &mut target.agent_handoff),
        (raw.minimize, &mut target.minimize),
    ] {
        if let Some(value) = value {
            *target_value = value;
        }
    }
}

fn apply_animation_misc(target: &mut WindowAnimationConfig, raw: &AnimationFileConfig) {
    if let Some(value) = raw.workspace_ms {
        target.workspace_duration = Duration::from_millis(value);
    }
    if let Some(value) = raw.focus_chrome_ms {
        target.focus_chrome_duration = Duration::from_millis(value);
    }
    if let Some(value) = raw.alert_pulse_ms {
        target.alert_pulse_duration = Duration::from_millis(value);
    }
    if let Some(value) = raw.open_delay_ms {
        target.open_delay = Duration::from_millis(value);
    }
}

fn apply_animation_durations(target: &mut WindowAnimationConfig, raw: &AnimationFileConfig) {
    if let Some(value) = raw.geometry_ms {
        target.geometry_duration = Duration::from_millis(value);
    }
    if let Some(value) = raw.close_ms {
        target.close_duration = Duration::from_millis(value);
    }
}

/// Resolve the flat `[animations]` overrides into the typed form the layout reads.
///
/// Every value is checked and, if out of range, dropped with a warning rather than clamped: a
/// silently corrected `scale_from = 1.4` looks like the setting had no effect.
fn resolve_pane_overrides(
    raw: &AnimationFileConfig,
    warnings: &mut Vec<String>,
) -> PaneAnimationOverrides {
    PaneAnimationOverrides {
        curve: raw
            .curve
            .as_ref()
            .and_then(|spec| resolve_curve("curve", spec, warnings)),
        close_curve: raw
            .close_curve
            .as_ref()
            .and_then(|spec| resolve_curve("close_curve", spec, warnings)),
        fade: raw.fade,
        scale_from: raw
            .scale_from
            .and_then(|value| bounded("scale_from", value, 0.1, 1.0, warnings)),
        portal_origin: raw.portal_origin.and_then(|value| {
            let x = bounded("portal_origin", value[0], 0.0, 1.0, warnings)?;
            let y = bounded("portal_origin", value[1], 0.0, 1.0, warnings)?;
            Some([x, y])
        }),
        scan_direction: raw
            .scan_direction
            .as_deref()
            .and_then(|value| parse_scan_direction(value, warnings)),
    }
}

fn bounded(key: &str, value: f32, low: f32, high: f32, warnings: &mut Vec<String>) -> Option<f32> {
    if value.is_finite() && (low..=high).contains(&value) {
        Some(value)
    } else {
        warnings.push(format!(
            "Ignored animations.{key} {value}: must be finite and in [{low}, {high}]"
        ));
        None
    }
}

/// A curve is either the name of a builtin easing or CSS cubic-Bezier control points.
fn resolve_curve(key: &str, spec: &CurveSpec, warnings: &mut Vec<String>) -> Option<Easing> {
    match spec {
        CurveSpec::Named(name) => match name.trim().to_ascii_lowercase().as_str() {
            "linear" => Some(Easing::Linear),
            "ease_in_quad" => Some(Easing::EaseInQuad),
            "ease_out_quad" => Some(Easing::EaseOutQuad),
            "ease_in_out_cubic" => Some(Easing::EaseInOutCubic),
            "ease_in_out_sine" => Some(Easing::EaseInOutSine),
            _ => {
                warnings.push(format!(
                    "Ignored animations.{key} \"{name}\" (expected linear, ease_in_quad, \
                     ease_out_quad, ease_in_out_cubic, ease_in_out_sine, or [x1, y1, x2, y2])"
                ));
                None
            }
        },
        CurveSpec::Bezier(values) => resolve_bezier(key, *values, warnings),
    }
}

fn resolve_bezier(key: &str, values: [f32; 4], warnings: &mut Vec<String>) -> Option<Easing> {
    /// CSS pins the control points' x to [0, 1] so the curve stays a function of time. y is free to
    /// leave [0, 1] - that is what produces an overshoot - but not without limit.
    const Y_LIMIT: f32 = 4.0;
    let error = if values.iter().any(|value| !value.is_finite()) {
        Some("all coordinates must be finite".to_string())
    } else if !(0.0..=1.0).contains(&values[0]) || !(0.0..=1.0).contains(&values[2]) {
        Some("x coordinates must be in [0, 1]".to_string())
    } else if values[1].abs() > Y_LIMIT || values[3].abs() > Y_LIMIT {
        Some(format!("y coordinates must be in [-{Y_LIMIT}, {Y_LIMIT}]"))
    } else {
        CubicBezier::new(values[0], values[1], values[2], values[3])
            .err()
            .map(|error| error.to_string())
    };
    match error {
        Some(error) => {
            warnings.push(format!("Ignored animations.{key} {values:?}: {error}"));
            None
        }
        None => CubicBezier::new(values[0], values[1], values[2], values[3])
            .ok()
            .map(Easing::CubicBezier),
    }
}

fn parse_scan_direction(value: &str, warnings: &mut Vec<String>) -> Option<ScanDirection> {
    match value.trim().to_ascii_lowercase().as_str() {
        "top-left" => Some(ScanDirection::TopLeft),
        "top-right" => Some(ScanDirection::TopRight),
        "bottom-left" => Some(ScanDirection::BottomLeft),
        "bottom-right" => Some(ScanDirection::BottomRight),
        _ => {
            warnings.push(format!(
                "Ignored animations.scan_direction \"{value}\" (expected top-left, top-right, \
                 bottom-left, or bottom-right)"
            ));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct PaddingOnly {
        padding: PaddingSpec,
    }

    #[test]
    fn overlay_styles_parse_and_unknown_styles_warn() {
        let parsed = |text: &str| {
            let mut config = WindowAnimationConfig::default();
            let mut warnings = Vec::new();
            apply_animations(&mut config, toml::from_str(text).unwrap(), &mut warnings);
            (config, warnings)
        };
        for style in PickerAnimationStyle::all() {
            let (config, warnings) = parsed(&format!("picker = \"{}\"", style.id().to_uppercase()));
            assert_eq!(config.picker, *style);
            assert!(warnings.is_empty());
        }
        for style in ToastAnimationStyle::all() {
            let (config, warnings) = parsed(&format!("toast = \"{}\"", style.id().to_uppercase()));
            assert_eq!(config.toast, *style);
            assert!(warnings.is_empty());
        }
        let (config, warnings) = parsed("picker = \"zoom\"\ntoast = \"zoom\"");
        assert_eq!(config.picker, PickerAnimationStyle::Fade);
        assert_eq!(config.toast, ToastAnimationStyle::Slide);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("animations.picker"));
        assert!(warnings[1].contains("animations.toast"));
    }

    #[test]
    fn the_cursor_trail_table_sets_every_knob_and_warns_about_bad_values() {
        let parsed = |text: &str| {
            let mut config = WindowAnimationConfig::default();
            let mut warnings = Vec::new();
            apply_animations(&mut config, toml::from_str(text).unwrap(), &mut warnings);
            (config.cursor_trail, warnings)
        };
        let (trail, warnings) = parsed(
            r##"
            [cursor_trail]
            mode = "JUMP"
            motion = "glide"
            style = "sparks"
            color = "#ff8000"
            stiffness = 0.7
            trailing_stiffness = 0.3
            trailing_exponent = 2.0
            damping = 0.6
            glide_ms = 240
            settle_ms = 80
            settle_max_ms = 300
            max_length = 12
            opacity = 0.9
            taper = 0.5
            glyphs = "Octants"
            [cursor_trail.particles]
            per_cell = 3
            max = 40
            lifetime_ms = 500
            spread = 9
            inherit = 0.5
            gravity = -5
            drag = 1
            "##,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(trail.mode, CursorTrailMode::Jump);
        assert_eq!(trail.motion, CursorTrailMotionStyle::Glide);
        assert_eq!(trail.style, CursorTrailStyle::Sparks);
        assert_eq!(trail.color, CursorTrailColor::Rgb(255, 128, 0));
        assert_eq!(trail.spring.stiffness, 0.7);
        assert_eq!(trail.spring.trailing_stiffness, 0.3);
        assert_eq!(trail.spring.trailing_exponent, 2.0);
        assert_eq!(trail.spring.damping, 0.6);
        assert_eq!(trail.glide_duration, Duration::from_millis(240));
        assert_eq!(
            (trail.settle.quiet, trail.settle.max),
            (Duration::from_millis(80), Duration::from_millis(300))
        );
        assert_eq!(
            (trail.max_length, trail.opacity, trail.taper),
            (12.0, 0.9, 0.5)
        );
        assert_eq!(trail.glyphs, tui_lipan::CursorTrailGlyphs::Octants);
        assert_eq!(trail.particle.per_cell, 3.0);
        assert_eq!(trail.particle.max, 40);
        assert_eq!(trail.particle.lifetime, Duration::from_millis(500));
        assert_eq!(
            (
                trail.particle.spread,
                trail.particle.inherit,
                trail.particle.gravity,
                trail.particle.drag
            ),
            (9.0, 0.5, -5.0, 1.0)
        );

        let (trail, warnings) = parsed(
            r#"
            [cursor_trail]
            mode = "zoom"
            color = "pink"
            damping = 1.5
            settle_ms = 5000
            [cursor_trail.particles]
            max = 0
            "#,
        );
        assert_eq!(
            trail,
            CursorTrailConfig::default(),
            "bad values change nothing"
        );
        assert_eq!(warnings.len(), 5, "{warnings:?}");
        for key in [
            "cursor_trail.mode",
            "cursor_trail.color",
            "cursor_trail.damping",
            "particles.max",
        ] {
            assert!(
                warnings.iter().any(|warning| warning.contains(key)),
                "{key}: {warnings:?}"
            );
        }
    }

    #[test]
    fn pane_padding_accepts_scalar_and_array_forms() {
        let scalar: PaddingOnly = toml::from_str("padding = 3").expect("scalar parses");
        assert_eq!(scalar.padding, PaddingSpec::All(3));

        let pair: PaddingOnly = toml::from_str("padding = [0, 1]").expect("pair parses");
        assert_eq!(pair.padding, PaddingSpec::Sides(vec![0, 1]));

        let quad: PaddingOnly = toml::from_str("padding = [1, 2, 3, 4]").expect("quad parses");
        assert_eq!(quad.padding, PaddingSpec::Sides(vec![1, 2, 3, 4]));
    }

    #[test]
    fn resolve_pane_padding_maps_css_shorthand() {
        let mut warnings = Vec::new();
        assert_eq!(
            resolve_pane_padding(PaddingSpec::All(2), &mut warnings),
            Some((2, 2, 2, 2))
        );
        assert_eq!(
            resolve_pane_padding(PaddingSpec::Sides(vec![0, 1]), &mut warnings),
            Some((0, 1, 0, 1))
        );
        assert_eq!(
            resolve_pane_padding(PaddingSpec::Sides(vec![1, 2, 3, 4]), &mut warnings),
            Some((1, 2, 3, 4))
        );
        assert!(warnings.is_empty());
    }

    #[test]
    fn resolve_pane_padding_clamps_and_rejects_bad_lengths() {
        let mut warnings = Vec::new();
        assert_eq!(
            resolve_pane_padding(PaddingSpec::All(99), &mut warnings),
            Some((8, 8, 8, 8))
        );
        assert_eq!(warnings.len(), 1);

        let mut warnings = Vec::new();
        assert_eq!(
            resolve_pane_padding(PaddingSpec::Sides(vec![1, 2, 3]), &mut warnings),
            None
        );
        assert_eq!(warnings.len(), 1);

        let mut warnings = Vec::new();
        assert_eq!(
            resolve_pane_padding(PaddingSpec::Sides(Vec::new()), &mut warnings),
            None
        );
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn animations_apply_alert_pulse_duration() {
        let raw: AnimationFileConfig =
            toml::from_str("alert_pulse_ms = 2400").expect("config parses");
        let mut animations = WindowAnimationConfig::default();
        let mut warnings = Vec::new();
        apply_animations(&mut animations, raw, &mut warnings);
        assert_eq!(animations.alert_pulse_duration, Duration::from_millis(2400));
        assert!(warnings.is_empty());
    }

    #[test]
    fn legacy_pane_style_is_the_fallback_for_each_action() {
        for (source, open, close) in [
            (
                "pane_style = \"off\"",
                PaneAnimationStyle::Off,
                PaneAnimationStyle::Off,
            ),
            (
                "pane_style = \"portal\"\npane_open_style = \"slide\"",
                PaneAnimationStyle::Slide,
                PaneAnimationStyle::Portal,
            ),
            (
                "pane_style = \"portal\"\npane_close_style = \"particles\"",
                PaneAnimationStyle::Portal,
                PaneAnimationStyle::Particles,
            ),
            (
                "pane_style = \"off\"\npane_open_style = \"scale\"\npane_close_style = \"scan\"",
                PaneAnimationStyle::Scale,
                PaneAnimationStyle::Scan,
            ),
        ] {
            let raw = toml::from_str(source).unwrap();
            let mut animations = WindowAnimationConfig::default();
            let mut warnings = Vec::new();
            apply_animations(&mut animations, raw, &mut warnings);
            assert_eq!(
                (animations.pane_open_style, animations.pane_close_style),
                (open, close)
            );
            assert!(warnings.is_empty(), "{warnings:?}");
        }
    }

    #[test]
    fn animations_apply_pane_open_style_and_warn_on_an_unknown_one() {
        let mut animations = WindowAnimationConfig::default();
        let mut warnings = Vec::new();
        for style in PaneAnimationStyle::all().iter().copied() {
            let token = style.id().to_ascii_uppercase();
            let raw: AnimationFileConfig = toml::from_str(&format!(
                "pane_open_style = \"{token}\"\npane_close_style = \"{token}\""
            ))
            .expect("config parses");
            apply_animations(&mut animations, raw, &mut warnings);
            assert_eq!(animations.pane_open_style, style);
            assert_eq!(animations.pane_close_style, style);
        }
        assert!(warnings.is_empty());

        let raw: AnimationFileConfig =
            toml::from_str("pane_open_style = \"springy\"").expect("config parses");
        let mut animations = WindowAnimationConfig::default();
        apply_animations(&mut animations, raw, &mut warnings);
        // An unknown token leaves the default rather than silently disabling pane animation.
        assert_eq!(animations.pane_open_style, PaneAnimationStyle::Scale);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("off, scale, slide, portal, scan"),
            "the warning should list the accepted values: {}",
            warnings[0]
        );
    }
}
