use tui_lipan::CapStyle as TuiCapStyle;

use super::file::{PaneFileConfig, WorkbarFileConfig, WorkbarSegmentSpec};
use super::schema::{
    BadgeColor, ExtensionWorkbarSegment, PaneAlertColors, PaneConfig, WorkbarCommand,
    WorkbarConfig, WorkbarItem, WorkbarSegment,
};
use crate::state::parse_cap_style;

impl ExtensionWorkbarSegment {
    fn segment(&self) -> WorkbarSegment {
        WorkbarSegment::Command {
            command: WorkbarCommand::Extension(self.id.clone()),
            interval_secs: self.interval_secs,
        }
    }
}

pub(super) fn apply_workbar_config(
    workbar: &mut WorkbarConfig,
    raw: WorkbarFileConfig,
    mut extensions: Vec<ExtensionWorkbarSegment>,
    warnings: &mut Vec<String>,
) {
    extensions.retain(|segment| !raw.hidden_segments.contains(&segment.id));
    let mut placed = std::collections::HashSet::new();
    let mut parse_segments = |raw: Vec<WorkbarSegmentSpec>,
                              region: &str,
                              warnings: &mut Vec<String>|
     -> Vec<WorkbarItem> {
        raw.into_iter()
            .filter_map(|spec| {
                let (name, color_name, priority) = match spec {
                    WorkbarSegmentSpec::Name(name) => (name, None, None),
                    WorkbarSegmentSpec::Table { segment, color, priority } => (segment, color, priority),
                };
                let (segment, default_color) = match WorkbarSegment::parse(&name) {
                    Some(segment) => (segment, None),
                    None if super::is_extension_scoped_id(name.trim()) => {
                        let extension = extensions.iter().find(|entry| entry.id == name.trim())?;
                        placed.insert(&extension.id);
                        (extension.segment(), extension.color)
                    }
                    None => {
                        warnings.push(format!(
                            "Unknown {region} workbar segment `{name}`; skipped"
                        ));
                        return None;
                    }
                };
                // An unknown role falls back to the segment's curated default.
                let color = match color_name {
                    Some(color_name) => match BadgeColor::parse(&color_name) {
                        Some(color) => Some(color),
                        None => {
                            warnings.push(format!(
                                "Unknown {region} workbar color `{color_name}` for `{name}` (expected one of: {}); using default",
                                BadgeColor::NAMES
                            ));
                            None
                        }
                    },
                    None => None,
                };
                Some(WorkbarItem { segment, color: color.or(default_color), priority })
            })
            .collect()
    };

    if let Some(left) = raw.left {
        workbar.left = parse_segments(left, "left", warnings);
    }
    if let Some(center) = raw.center {
        workbar.center = parse_segments(center, "center", warnings);
    }
    if let Some(right) = raw.right {
        workbar.right = parse_segments(right, "right", warnings);
    }
    let automatic = extensions
        .iter()
        .filter(|entry| !placed.contains(&entry.id))
        .map(|entry| WorkbarItem {
            segment: entry.segment(),
            color: entry.color,
            priority: None,
        });
    workbar.right.splice(..0, automatic);
    workbar.extension_segments = extensions;
    if let Some(format) = super::file::non_empty(raw.clock_format) {
        // Reject invalid strftime so a clock segment can't panic at render time.
        if chrono::format::StrftimeItems::new(&format).parse().is_ok() {
            workbar.clock_format = format;
        } else {
            warnings.push(format!(
                "Invalid clock_format `{format}`; keeping `{}`",
                workbar.clock_format
            ));
        }
    }
    if let Some(value) = raw.alert.bell {
        workbar.alert.bell = value;
    }
    if let Some(value) = raw.alert.blocked {
        workbar.alert.blocked = value;
    }
    if let Some(value) = raw.alert.error {
        workbar.alert.error = value;
    }
    if let Some(value) = raw.alert.finished {
        workbar.alert.finished = value;
    }
    if let Some(value) = raw.alert.working {
        workbar.alert.working = value;
    }
    if let Some(value) = raw.alert.idle {
        workbar.alert.idle = value;
    }
    if let Some(value) = super::file::non_empty(raw.alert.mode) {
        match crate::state::AlertMode::parse(&value) {
            Some(mode) => workbar.alert.mode = mode,
            None => warnings.push(format!(
                "Unknown workbar alert mode `{value}` (expected one of: off, static, pulse); using `{}`",
                workbar.alert.mode.id()
            )),
        }
    }
    if let Some(value) = super::file::non_empty(raw.alert.paint) {
        match crate::state::AlertPaint::parse(&value) {
            Some(paint) => workbar.alert.paint = paint,
            None => warnings.push(format!(
                "Unknown workbar alert paint `{value}` (expected one of: background, text); using `{}`",
                workbar.alert.paint.id()
            )),
        }
    }
}

pub(super) fn apply_pane_alert_colors(
    colors: &mut PaneAlertColors,
    raw: super::file::PaneAlertFileConfig,
    warnings: &mut Vec<String>,
) {
    fn apply(
        target: &mut Option<BadgeColor>,
        value: Option<String>,
        state: &str,
        warnings: &mut Vec<String>,
    ) {
        let Some(value) = value else {
            return;
        };
        if value.trim().eq_ignore_ascii_case("off") {
            *target = None;
        } else if let Some(color) = BadgeColor::parse(&value) {
            *target = Some(color);
        } else {
            warnings.push(format!(
                "Unknown pane alert color `{value}` for `{state}` (expected one of: {}, off); using default",
                BadgeColor::NAMES
            ));
        }
    }

    apply(&mut colors.blocked, raw.blocked, "blocked", warnings);
    apply(&mut colors.error, raw.error, "error", warnings);
    apply(&mut colors.finished, raw.finished, "finished", warnings);
    apply(&mut colors.working, raw.working, "working", warnings);
    apply(&mut colors.idle, raw.idle, "idle", warnings);
}

pub(super) fn apply_workbar_style_config(
    config: &mut PaneConfig,
    parsed: &PaneFileConfig,
    warnings: &mut Vec<String>,
) {
    if let Some(workbar_badge_style) = parsed.workbar_badge_style.as_deref() {
        match parse_cap_style(workbar_badge_style) {
            Some(TuiCapStyle::Half) => warnings.push(format!(
                "Ignored pane.workbar_badge_style \"{workbar_badge_style}\" (half block is not available for workbar badges)"
            )),
            Some(style) => {
                config.workbar_badge_style = style;
                if parsed.workbar_tab_style.is_none() {
                    config.workbar_tab_style = style;
                }
            }
            None => warnings.push(format!(
                "Ignored unknown pane.workbar_badge_style \"{workbar_badge_style}\" (expected one of: padded, round, arrow, slant, trapezoid, or two single-width characters)"
            )),
        }
    }
    if let Some(workbar_tab_style) = parsed.workbar_tab_style.as_deref() {
        match parse_cap_style(workbar_tab_style) {
            Some(TuiCapStyle::Half) => warnings.push(format!(
                "Ignored pane.workbar_tab_style \"{workbar_tab_style}\" (half block is not available for tab bars)"
            )),
            Some(style) => config.workbar_tab_style = style,
            None => warnings.push(format!(
                "Ignored unknown pane.workbar_tab_style \"{workbar_tab_style}\" (expected one of: padded, round, arrow, slant, trapezoid, or two single-width characters)"
            )),
        }
    }
    if let Some(workbar_style) = parsed.workbar_style.as_deref() {
        match parse_cap_style(workbar_style) {
            Some(style) => config.workbar_style = style,
            None => warnings.push(format!(
                "Ignored unknown pane.workbar_style \"{workbar_style}\" (expected one of: padded, half, round, arrow, slant, trapezoid, or two single-width characters)"
            )),
        }
    }
    if let Some(workbar_powerline) = parsed.workbar_powerline {
        config.workbar_powerline = workbar_powerline;
    }
    if let Some(opacity) = parsed.toast_opacity {
        if opacity.is_finite() && (0.0..=1.0).contains(&opacity) {
            config.toast_opacity = opacity;
        } else {
            warnings.push(format!(
                "Ignored pane.toast_opacity {opacity} (expected a number between 0.0 and 1.0)"
            ));
        }
    }
    if let Some(dim) = parsed.unfocused_dim {
        if dim.is_finite() && (0.0..=1.0).contains(&dim) {
            config.unfocused_dim = dim;
        } else {
            warnings.push(format!(
                "Ignored pane.unfocused_dim {dim} (expected a number between 0.0 and 1.0)"
            ));
        }
    }
}

pub(super) fn apply_picker_style_config(
    config: &mut PaneConfig,
    parsed: &PaneFileConfig,
    warnings: &mut Vec<String>,
) {
    if let Some(picker_tab_background) = parsed.picker_tab_background {
        config.picker_tab_background = picker_tab_background;
    }
    if parsed.picker_tab_style.is_none() {
        config.picker_tab_style = config.workbar_tab_style;
    } else if let Some(picker_tab_style) = parsed.picker_tab_style.as_deref() {
        match parse_cap_style(picker_tab_style) {
            Some(TuiCapStyle::Half) => warnings.push(format!(
                "Ignored pane.picker_tab_style \"{picker_tab_style}\" (half block is not available for tab bars)"
            )),
            Some(style) => config.picker_tab_style = style,
            None => warnings.push(format!(
                "Ignored unknown pane.picker_tab_style \"{picker_tab_style}\" (expected one of: padded, round, arrow, slant, trapezoid, or two single-width characters)"
            )),
        }
    }
    if let Some(picker_selection_style) = parsed.picker_selection_style.as_deref() {
        match parse_cap_style(picker_selection_style) {
            Some(TuiCapStyle::Half) => warnings.push(format!(
                "Ignored pane.picker_selection_style \"{picker_selection_style}\" (half block is not available for picker selection)"
            )),
            Some(style) => config.picker_selection_style = style,
            None => warnings.push(format!(
                "Ignored unknown pane.picker_selection_style \"{picker_selection_style}\" (expected one of: padded, round, arrow, slant, trapezoid, or two single-width characters)"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::CapStyle as TuiCapStyle;

    #[test]
    fn workbar_center_parses_and_schedules_its_clock_and_commands() {
        let raw: WorkbarFileConfig = toml::from_str(
            r#"center = [{ segment = "clock", color = "info", priority = 230 }, "command:uptime -p", "text:build"]"#,
        )
        .expect("config parses");
        let mut workbar = WorkbarConfig::default();
        assert!(workbar.center.is_empty());
        let mut warnings = Vec::new();
        apply_workbar_config(&mut workbar, raw, Vec::new(), &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(workbar.center.len(), 3);
        assert_eq!(workbar.center[0].segment, WorkbarSegment::Clock);
        assert_eq!(workbar.center[0].color, Some(BadgeColor::Info));
        assert_eq!(workbar.center[0].retention_priority(), 230);
        assert_eq!(workbar.center[2].retention_priority(), 50);
        assert_eq!(
            workbar.center[2].segment,
            WorkbarSegment::Text("build".into())
        );
        assert!(workbar.has_clock());
        assert_eq!(
            workbar.command_specs(),
            vec![(
                WorkbarCommand::Shell("uptime -p".into()),
                super::super::schema::DEFAULT_WORKBAR_COMMAND_INTERVAL_SECS
            )]
        );

        // The table form with an omitted priority, followed by a bare segment, on `right`.
        let raw: WorkbarFileConfig =
            toml::from_str(r#"right = [{ segment = "clock", color = "info" }, "session"]"#)
                .expect("config parses");
        let mut workbar = WorkbarConfig::default();
        let mut warnings = Vec::new();
        apply_workbar_config(&mut workbar, raw, Vec::new(), &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            workbar.right,
            vec![
                WorkbarItem {
                    segment: WorkbarSegment::Clock,
                    color: Some(BadgeColor::Info),
                    priority: None,
                },
                WorkbarItem {
                    segment: WorkbarSegment::Session,
                    color: None,
                    priority: None,
                },
            ]
        );
    }

    #[test]
    fn workbar_unknown_color_warns_and_falls_back_to_default() {
        let raw: WorkbarFileConfig =
            toml::from_str(r#"right = [{ segment = "clock", color = "chartreuse" }]"#)
                .expect("config parses");
        let mut workbar = WorkbarConfig::default();
        let mut warnings = Vec::new();
        apply_workbar_config(&mut workbar, raw, Vec::new(), &mut warnings);
        assert_eq!(
            workbar.right,
            vec![WorkbarItem {
                segment: WorkbarSegment::Clock,
                color: None,
                priority: None,
            }]
        );
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn workbar_alert_config_overrides_each_trigger() {
        let raw: WorkbarFileConfig = toml::from_str(
            "[alert]\nbell = false\nblocked = false\nerror = false\nfinished = false\nworking = true\nidle = true\nmode = \"static\"",
        )
        .expect("config parses");
        let mut workbar = WorkbarConfig::default();
        apply_workbar_config(&mut workbar, raw, Vec::new(), &mut Vec::new());
        assert_eq!(
            workbar.alert,
            super::super::schema::WorkbarAlertConfig {
                bell: false,
                blocked: false,
                error: false,
                finished: false,
                working: true,
                idle: true,
                mode: crate::state::AlertMode::Static,
                paint: crate::state::AlertPaint::Background,
            }
        );
    }

    #[test]
    fn workbar_alert_mode_warns_and_keeps_the_default_when_unknown() {
        let raw: WorkbarFileConfig =
            toml::from_str("[alert]\nmode = \"blinky\"").expect("config parses");
        let mut workbar = WorkbarConfig::default();
        let mut warnings = Vec::new();
        apply_workbar_config(&mut workbar, raw, Vec::new(), &mut warnings);
        assert_eq!(workbar.alert.mode, crate::state::AlertMode::Pulse);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("blinky"), "{warnings:?}");
    }

    #[test]
    fn pane_alert_colors_parse_roles_and_preserve_invalid_defaults() {
        let raw: PaneFileConfig = toml::from_str(
            "[alert]\nblocked = \"warning\"\nfinished = \"off\"\nworking = \"info\"\nidle = \"chartreuse\"",
        )
        .expect("config parses");
        let mut colors = PaneAlertColors::default();
        let mut warnings = Vec::new();
        apply_pane_alert_colors(&mut colors, raw.alert, &mut warnings);
        assert_eq!(colors.blocked, Some(BadgeColor::Warning));
        assert_eq!(colors.finished, None);
        assert_eq!(colors.working, Some(BadgeColor::Info));
        assert_eq!(colors.idle, None);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains(BadgeColor::NAMES));

        // Turning one role off leaves the others at their defaults.
        let raw: PaneFileConfig = toml::from_str("[alert]\nerror = \"off\"").unwrap();
        let mut colors = PaneAlertColors::default();
        apply_pane_alert_colors(&mut colors, raw.alert, &mut Vec::new());
        assert_eq!(colors.error, None);
        assert_eq!(colors.blocked, Some(BadgeColor::Warning));
    }

    #[test]
    fn workbar_powerline_parses_and_applies() {
        let parsed: PaneFileConfig =
            toml::from_str("workbar_powerline = false").expect("config parses");
        let mut pane = PaneConfig::default();
        let mut warnings = Vec::new();
        apply_workbar_style_config(&mut pane, &parsed, &mut warnings);
        assert!(warnings.is_empty());
        assert!(!pane.workbar_powerline);
    }

    #[test]
    fn toast_opacity_defaults_to_glass_and_accepts_a_unit_fraction() {
        assert_eq!(
            PaneConfig::default().toast_opacity,
            0.8,
            "toasts default to tinted glass rather than a solid panel",
        );

        let parsed: PaneFileConfig = toml::from_str("toast_opacity = 0.82").expect("config parses");
        let mut pane = PaneConfig::default();
        let mut warnings = Vec::new();
        apply_workbar_style_config(&mut pane, &parsed, &mut warnings);
        assert!(warnings.is_empty());
        assert_eq!(pane.toast_opacity, 0.82);

        for raw in ["toast_opacity = 1.5", "toast_opacity = -0.2"] {
            let parsed: PaneFileConfig = toml::from_str(raw).expect("config parses");
            let mut pane = PaneConfig::default();
            let mut warnings = Vec::new();
            apply_workbar_style_config(&mut pane, &parsed, &mut warnings);
            assert_eq!(warnings.len(), 1, "{raw} should warn");
            assert_eq!(pane.toast_opacity, 0.8, "{raw} must not take effect");
        }
    }

    #[test]
    fn unfocused_dim_is_off_by_default_and_takes_only_a_unit_fraction() {
        assert_eq!(PaneConfig::default().unfocused_dim, 0.0);

        let apply = |raw: &str| {
            let parsed: PaneFileConfig = toml::from_str(raw).expect("config parses");
            let mut pane = PaneConfig::default();
            let mut warnings = Vec::new();
            apply_workbar_style_config(&mut pane, &parsed, &mut warnings);
            (pane.unfocused_dim, warnings.len())
        };
        assert_eq!(apply("unfocused_dim = 0.25"), (0.25, 0));
        // Settings saves the whole percentages at either end as bare integers.
        assert_eq!(apply("unfocused_dim = 1"), (1.0, 0));
        assert_eq!(apply("unfocused_dim = 0"), (0.0, 0));
        assert_eq!(apply("unfocused_dim = 1.5"), (0.0, 1));
        assert_eq!(apply("unfocused_dim = -0.2"), (0.0, 1));
    }

    #[test]
    fn workbar_badge_style_backfills_workbar_tabs_when_tabs_are_unset() {
        let parsed: PaneFileConfig =
            toml::from_str(r#"workbar_badge_style = "arrow""#).expect("config parses");
        let mut pane = PaneConfig::default();
        let mut warnings = Vec::new();

        apply_workbar_style_config(&mut pane, &parsed, &mut warnings);

        assert!(warnings.is_empty());
        assert_eq!(pane.workbar_badge_style, TuiCapStyle::Arrow);
        assert_eq!(pane.workbar_tab_style, TuiCapStyle::Arrow);
    }

    #[test]
    fn explicit_workbar_tab_style_overrides_only_tabs() {
        let parsed: PaneFileConfig = toml::from_str(
            r#"
            workbar_badge_style = "arrow"
            workbar_tab_style = "round"
            "#,
        )
        .expect("config parses");
        let mut pane = PaneConfig::default();
        let mut warnings = Vec::new();

        apply_workbar_style_config(&mut pane, &parsed, &mut warnings);

        assert!(warnings.is_empty());
        assert_eq!(pane.workbar_badge_style, TuiCapStyle::Arrow);
        assert_eq!(pane.workbar_tab_style, TuiCapStyle::Round);
    }

    #[test]
    fn omitted_picker_tab_style_follows_workbar_tabs() {
        let parsed: PaneFileConfig =
            toml::from_str(r#"workbar_tab_style = "round""#).expect("config parses");
        let mut pane = PaneConfig::default();
        let mut warnings = Vec::new();
        apply_workbar_style_config(&mut pane, &parsed, &mut warnings);
        apply_picker_style_config(&mut pane, &parsed, &mut warnings);
        assert!(warnings.is_empty());
        assert_eq!(pane.picker_tab_style, TuiCapStyle::Round);
        assert_eq!(pane.picker_selection_style, TuiCapStyle::Padded);
        assert!(pane.picker_tab_background);

        // The inheritance is transitive: a tab style that was itself inherited from the badge
        // style carries through to the picker.
        let parsed: PaneFileConfig =
            toml::from_str(r#"workbar_badge_style = "arrow""#).expect("config parses");
        let mut pane = PaneConfig::default();
        let mut warnings = Vec::new();
        apply_workbar_style_config(&mut pane, &parsed, &mut warnings);
        apply_picker_style_config(&mut pane, &parsed, &mut warnings);
        assert!(warnings.is_empty());
        assert_eq!(pane.picker_tab_style, TuiCapStyle::Arrow);
    }

    #[test]
    fn explicit_picker_styles_win_and_half_is_rejected() {
        let parsed: PaneFileConfig = toml::from_str(
            r#"
            workbar_tab_style = "round"
            picker_tab_background = false
            picker_tab_style = "arrow"
            picker_selection_style = "round"
            "#,
        )
        .expect("config parses");
        let mut pane = PaneConfig::default();
        let mut warnings = Vec::new();
        apply_workbar_style_config(&mut pane, &parsed, &mut warnings);
        apply_picker_style_config(&mut pane, &parsed, &mut warnings);
        assert!(warnings.is_empty());
        assert!(!pane.picker_tab_background);
        assert_eq!(pane.picker_tab_style, TuiCapStyle::Arrow);
        assert_eq!(pane.picker_selection_style, TuiCapStyle::Round);

        let parsed: PaneFileConfig = toml::from_str(
            r#"
            picker_tab_style = "half"
            picker_selection_style = "half"
            "#,
        )
        .expect("config parses");
        let mut pane = PaneConfig::default();
        let mut warnings = Vec::new();
        apply_picker_style_config(&mut pane, &parsed, &mut warnings);
        assert_eq!(warnings.len(), 2);
        assert_eq!(pane.picker_tab_style, TuiCapStyle::Padded);
        assert_eq!(pane.picker_selection_style, TuiCapStyle::Padded);
    }
}
