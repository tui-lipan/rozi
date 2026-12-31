use toml::Table;

const TOP_LEVEL_KEYS: &[&str] = &[
    "shell",
    "command_shell",
    "login_shell",
    "shell_integration",
    "environment",
    "cwd",
    "scrollback",
    "frame_rate",
    "nerd_icons",
    "window_title",
    "desktop",
    "input",
    "cursor",
    "animations",
    "theme",
    "profile",
    "worktrees",
    "session",
    "remote",
    "layout",
    "pane",
    "clipboard",
    "mouse",
    "updates",
    "notifications",
    "sounds",
    "navigation",
    "confirm",
    "scratchpad",
    "sidebar",
    "workbar",
    "agents",
    "agent_launch",
    "rules",
    "hints",
    "links",
    "context_menus",
    "hooks",
    "commands",
    "services",
    "extensions",
    "logging",
    "capture",
    "recording",
    "keys",
];

const INPUT_KEYS: &[&str] = &[
    "modifier",
    "prefix",
    "modifier_shortcuts",
    "which_key",
    "scroll_multiplier",
];

const ANIMATION_KEYS: &[&str] = &[
    "enabled",
    "spawn",
    "close",
    "fullscreen",
    "tile_float",
    "axis_change",
    "sidebar",
    "workspace",
    "workspace_ms",
    "session",
    "focus_chrome",
    "agent_handoff",
    "minimize",
    "pane_style",
    "picker",
    "toast",
    "cursor_trail",
    "pane_open_style",
    "pane_close_style",
    "geometry_ms",
    "close_ms",
    "focus_chrome_ms",
    "alert_pulse_ms",
    "open_delay_ms",
    "curve",
    "close_curve",
    "fade",
    "scale_from",
    "portal_origin",
    "scan_direction",
];

const SESSION_KEYS: &[&str] = &[
    "autosave",
    "keep_awake_while_agents_work",
    "path",
    "startup",
    "picker_open_on",
    "resurrect",
    "resurrect_foreground",
    "resurrect_programs",
    "resurrect_agents",
    "allow_takeover",
    "on_attach",
];

const REMOTE_KEYS: &[&str] = &[
    "default_host",
    "identity",
    "connection_timeout_secs",
    "server_alive_interval_secs",
    "server_alive_count_max",
    "reconnect_on_launch",
    "install",
    "batch_mode",
    "predictive_echo",
    "hosts",
    "peers",
    "ports",
];

const REMOTE_PORTS_KEYS: &[&str] = &["auto_forward_links", "prefer_same_port"];

const REMOTE_PEER_KEYS: &[&str] = &["remote", "bridge"];

const REMOTE_HOST_KEYS: &[&str] = &[
    "host",
    "user",
    "port",
    "identity_file",
    "ssh_args",
    "binary_path",
];

const PANE_KEYS: &[&str] = &[
    "resize_debounce_ms",
    "hold_on_exit",
    "highlight_focused_background",
    "highlight_focused_border",
    "highlight_focused_titlebar",
    "show_agent_names",
    "focus_on_hover",
    "focus_on_hover_pause_modifier",
    "show_workbar",
    "workbar_gap",
    "workbar_background",
    "workbar_at_bottom",
    "show_titles",
    "border_mode",
    "alert_border",
    "alert_paint",
    "alert",
    "keep_special_borders",
    "drop_preview",
    "background_follows_terminal",
    "border_style",
    "float_border_style",
    "scratch_border_style",
    "fullscreen_border_style",
    "picker_border_style",
    "picker_tab_background",
    "picker_tab_style",
    "picker_selection_style",
    "padding",
    "titlebar",
    "detached_titlebar",
    "title_style",
    "workbar_badge_style",
    "workbar_powerline",
    "workbar_tab_style",
    "workbar_style",
    "toast_opacity",
    "unfocused_dim",
];

const PANE_ALERT_KEYS: &[&str] = &["blocked", "error", "finished", "working", "idle"];

const NOTIFICATION_KEYS: &[&str] = &[
    "enabled",
    "pane_exit",
    "pane_exit_error",
    "bell",
    "pane_blocked",
    "pane_done",
    "pane_error",
];

const SOUND_KEYS: &[&str] = &[
    "enabled",
    "bell",
    "blocked",
    "done",
    "error",
    "throttle_ms",
    "bell_file",
    "blocked_file",
    "done_file",
    "error_file",
    "player",
];

const CONFIRM_KEYS: &[&str] = &[
    "close_pane",
    "kill_workspace",
    "kill_session",
    "quit_ephemeral",
    "new_temporary_session",
    "load_profile",
];

const SIDEBAR_KEYS: &[&str] = &[
    "layout",
    "tabs",
    "startup",
    "background_follows_canvas",
    "gap",
    "background",
    "tab_style",
    "settings",
];

const SIDEBAR_TAB_KEYS: &[&str] = &[
    "name",
    "label",
    "entries",
    "command",
    "interval",
    "on_click",
    "group_prefix",
    "format",
    "stream",
];

const LAUNCHER_ENTRY_KEYS: &[&str] = &["label", "group", "run", "send", "popup", "keep_open"];

const USER_COMMAND_KEYS: &[&str] = &["label", "run", "send", "popup", "exec", "keep_open"];

const COMMAND_KEYS: &[&str] = &["id", "label", "run", "send", "popup", "exec", "keep_open"];

const BINDING_TABLE_KEYS: &[&str] = &["add", "label", "run", "send", "popup", "exec", "keep_open"];

const WORKBAR_KEYS: &[&str] = &[
    "left",
    "center",
    "right",
    "hidden_segments",
    "clock_format",
    "alert",
];

const WORKBAR_ALERT_KEYS: &[&str] = &[
    "bell", "blocked", "error", "finished", "working", "idle", "mode", "paint",
];

const WORKBAR_SEGMENT_KEYS: &[&str] = &["segment", "color", "priority"];

const RULE_KEYS: &[&str] = &[
    "match",
    "match_regex",
    "float",
    "width",
    "height",
    "position",
    "workspace",
    "focus",
    "fullscreen",
];

const SERVICE_KEYS: &[&str] = &["name", "run", "cwd", "restart", "env"];

pub(super) fn collect_unknown_keys(table: &Table) -> Vec<String> {
    let mut unknown = Vec::new();
    report_unknown(table, "", TOP_LEVEL_KEYS, &mut unknown);
    collect_nested(table, &mut unknown);
    unknown
}

fn collect_nested(table: &Table, unknown: &mut Vec<String>) {
    collect_named_table(table, "", "shell_integration", &["mode"], unknown);
    collect_named_table(table, "", "environment", &["forward"], unknown);
    collect_named_table(table, "", "cursor", &["blink", "pointer"], unknown);
    collect_named_table(table, "", "input", INPUT_KEYS, unknown);
    collect_animations(table, unknown);
    collect_named_table(table, "", "theme", &["name", "dark", "light"], unknown);
    collect_named_table(table, "", "profile", &["default"], unknown);
    collect_named_table(
        table,
        "",
        "worktrees",
        &[
            "profile",
            "directory",
            "delete_branch",
            "skip_ignored_confirmation",
            "sidebar_open",
        ],
        unknown,
    );
    collect_named_table(
        table,
        "",
        "desktop",
        &[
            "second_instance",
            "effects",
            "pane_effects",
            "rounded_tiles",
            "rounded_workbar",
            "floating_active_opacity",
            "floating_inactive_opacity",
            "macos_option_as_alt",
            "macos_titlebar",
            "icon",
            "background_opacity",
            "translucent_cells",
            "window_padding",
            "bold_is_bright",
            "native_pane_accessibility",
            "native_pane_drag_and_drop",
            "window_size",
            "font",
        ],
        unknown,
    );
    if let Some(desktop) = named_table(table, "desktop") {
        collect_named_table(
            desktop,
            "desktop",
            "font",
            &[
                "family",
                "size",
                "ligatures",
                "features",
                "variations",
                "hinting",
                "icons",
                "adjust_cell_height",
            ],
            unknown,
        );
    }
    collect_named_table(table, "", "session", SESSION_KEYS, unknown);
    collect_remote(table, unknown);
    collect_named_table(
        table,
        "",
        "layout",
        &["split_width_multiplier", "default"],
        unknown,
    );
    collect_pane(table, unknown);
    collect_named_table(
        table,
        "",
        "clipboard",
        &[
            "copy_on_select",
            "copy_toast",
            "middle_click_paste",
            "right_click",
            "enable_osc52",
            "drag_and_drop",
            "copy_feedback",
            "copy_feedback_on_select",
            "clear_selection_after_copy",
        ],
        unknown,
    );
    collect_named_table(
        table,
        "",
        "mouse",
        &["context_menus", "context_menu_modifier", "hidden_menus"],
        unknown,
    );
    collect_named_table(
        table,
        "",
        "updates",
        &["check", "interval_hours", "count_usage", "release_notes"],
        unknown,
    );
    collect_named_table(table, "", "notifications", NOTIFICATION_KEYS, unknown);
    collect_named_table(table, "", "sounds", SOUND_KEYS, unknown);
    collect_named_table(table, "", "navigation", &["editors"], unknown);
    collect_named_table(table, "", "confirm", CONFIRM_KEYS, unknown);
    collect_named_table(
        table,
        "",
        "scratchpad",
        &["command", "cwd", "height"],
        unknown,
    );
    collect_sidebar(table, unknown);
    collect_workbar(table, unknown);
    collect_named_table(
        table,
        "",
        "agent_launch",
        &["agents", "args", "custom"],
        unknown,
    );
    if let Some(launch) = named_table(table, "agent_launch") {
        collect_array_tables(
            launch,
            "agent_launch",
            "custom",
            &["label", "command"],
            unknown,
        );
    }
    collect_array_tables(table, "", "rules", RULE_KEYS, unknown);
    collect_array_tables(table, "", "hints", &["pattern", "open", "on_open"], unknown);
    if let Some(hints) = table.get("hints").and_then(toml::Value::as_array) {
        for (index, hint) in hints.iter().enumerate() {
            if let Some(hint) = hint.as_table() {
                collect_named_table(
                    hint,
                    &format!("hints[{index}]"),
                    "on_open",
                    &["command", "run", "popup", "exec", "keep_open"],
                    unknown,
                );
            }
        }
    }
    collect_array_tables(table, "", "context_menus", CONTEXT_MENU_KEYS, unknown);
    if let Some(menus) = table.get("context_menus").and_then(toml::Value::as_array) {
        for (index, menu) in menus.iter().enumerate() {
            if let Some(menu) = menu.as_table() {
                collect_array_tables(
                    menu,
                    &format!("context_menus[{index}]"),
                    "entries",
                    &[
                        "label",
                        "command",
                        "run",
                        "send",
                        "popup",
                        "exec",
                        "keep_open",
                    ],
                    unknown,
                );
            }
        }
    }
    collect_named_table(table, "", "links", &["handlers"], unknown);
    if let Some(links) = named_table(table, "links") {
        collect_array_tables(
            links,
            "links",
            "handlers",
            &[
                "schemes",
                "files",
                "command",
                "run",
                "popup",
                "exec",
                "keep_open",
            ],
            unknown,
        );
    }
    collect_array_tables(table, "", "hooks", &["event", "run"], unknown);
    collect_array_tables(table, "", "commands", COMMAND_KEYS, unknown);
    collect_services(table, unknown);
    collect_named_table(table, "", "logging", &["dir", "max_bytes"], unknown);
    collect_named_table(table, "", "capture", &["dir", "scale"], unknown);
    collect_named_table(
        table,
        "",
        "recording",
        &["dir", "max_fps", "duration", "max_bytes", "ui_indicator"],
        unknown,
    );
    collect_keys(table, unknown);
}

const CONTEXT_MENU_KEYS: &[&str] = &[
    "label",
    "on",
    "entries",
    "command",
    "run",
    "send",
    "popup",
    "exec",
    "keep_open",
];

const CURSOR_TRAIL_KEYS: &[&str] = &[
    "mode",
    "style",
    "motion",
    "color",
    "stiffness",
    "trailing_stiffness",
    "trailing_exponent",
    "damping",
    "glide_ms",
    "settle_ms",
    "settle_max_ms",
    "max_length",
    "opacity",
    "taper",
    "glyphs",
    "particles",
];

const CURSOR_TRAIL_PARTICLE_KEYS: &[&str] = &[
    "per_cell",
    "max",
    "lifetime_ms",
    "spread",
    "inherit",
    "gravity",
    "drag",
];

fn collect_animations(table: &Table, unknown: &mut Vec<String>) {
    collect_named_table(table, "", "animations", ANIMATION_KEYS, unknown);
    let Some(trail) = named_table(table, "animations")
        .and_then(|animations| named_table(animations, "cursor_trail"))
    else {
        return;
    };
    report_unknown(trail, "animations.cursor_trail", CURSOR_TRAIL_KEYS, unknown);
    collect_named_table(
        trail,
        "animations.cursor_trail",
        "particles",
        CURSOR_TRAIL_PARTICLE_KEYS,
        unknown,
    );
}

fn collect_pane(table: &Table, unknown: &mut Vec<String>) {
    collect_named_table(table, "", "pane", PANE_KEYS, unknown);
    let Some(pane) = named_table(table, "pane") else {
        return;
    };
    collect_named_table(pane, "pane", "alert", PANE_ALERT_KEYS, unknown);
}

fn collect_sidebar(table: &Table, unknown: &mut Vec<String>) {
    collect_named_table(table, "", "sidebar", SIDEBAR_KEYS, unknown);
    let Some(sidebar) = named_table(table, "sidebar") else {
        return;
    };
    collect_tab_list(sidebar, unknown);
}

fn collect_tab_list(sidebar: &Table, unknown: &mut Vec<String>) {
    let Some(tabs) = sidebar.get("tabs").and_then(toml::Value::as_array) else {
        return;
    };
    for (index, tab) in tabs.iter().enumerate() {
        let Some(tab_table) = tab.as_table() else {
            continue;
        };
        let path = format!("sidebar.tabs[{index}]");
        report_unknown(tab_table, &path, SIDEBAR_TAB_KEYS, unknown);
        collect_array_tables(tab_table, &path, "entries", LAUNCHER_ENTRY_KEYS, unknown);
        collect_named_table(tab_table, &path, "on_click", USER_COMMAND_KEYS, unknown);
    }
}

fn collect_workbar(table: &Table, unknown: &mut Vec<String>) {
    collect_named_table(table, "", "workbar", WORKBAR_KEYS, unknown);
    let Some(workbar) = named_table(table, "workbar") else {
        return;
    };
    collect_named_table(workbar, "workbar", "alert", WORKBAR_ALERT_KEYS, unknown);
    collect_segment_list(workbar, "left", unknown);
    collect_segment_list(workbar, "center", unknown);
    collect_segment_list(workbar, "right", unknown);
}

fn collect_segment_list(workbar: &Table, name: &str, unknown: &mut Vec<String>) {
    let Some(items) = workbar.get(name).and_then(toml::Value::as_array) else {
        return;
    };
    for (index, item) in items.iter().enumerate() {
        let Some(item_table) = item.as_table() else {
            continue;
        };
        report_unknown(
            item_table,
            &format!("workbar.{name}[{index}]"),
            WORKBAR_SEGMENT_KEYS,
            unknown,
        );
    }
}

fn collect_remote(table: &Table, unknown: &mut Vec<String>) {
    collect_named_table(table, "", "remote", REMOTE_KEYS, unknown);
    let Some(remote) = named_table(table, "remote") else {
        return;
    };
    collect_named_table(remote, "remote", "ports", REMOTE_PORTS_KEYS, unknown);
    if let Some(hosts) = named_table(remote, "hosts") {
        for (name, host) in hosts {
            let Some(host_table) = host.as_table() else {
                continue;
            };
            report_unknown(
                host_table,
                &format!("remote.hosts.{name}"),
                REMOTE_HOST_KEYS,
                unknown,
            );
        }
    }
    if let Some(peers) = named_table(remote, "peers") {
        for (name, peer) in peers {
            let Some(peer_table) = peer.as_table() else {
                continue;
            };
            report_unknown(
                peer_table,
                &format!("remote.peers.{name}"),
                REMOTE_PEER_KEYS,
                unknown,
            );
        }
    }
}

fn collect_services(table: &Table, unknown: &mut Vec<String>) {
    collect_array_tables(table, "", "services", SERVICE_KEYS, unknown);
}

fn collect_keys(table: &Table, unknown: &mut Vec<String>) {
    let Some(keys) = named_table(table, "keys") else {
        return;
    };
    for (action, spec) in keys {
        let Some(spec_table) = spec.as_table() else {
            continue;
        };
        report_unknown(
            spec_table,
            &format!("keys.{action}"),
            BINDING_TABLE_KEYS,
            unknown,
        );
    }
}

fn collect_named_table(
    parent: &Table,
    path: &str,
    name: &str,
    keys: &[&str],
    unknown: &mut Vec<String>,
) {
    let Some(table) = named_table(parent, name) else {
        return;
    };
    report_unknown(table, &qualify(path, name), keys, unknown);
}

fn collect_array_tables(
    parent: &Table,
    path: &str,
    name: &str,
    keys: &[&str],
    unknown: &mut Vec<String>,
) {
    let Some(items) = parent.get(name).and_then(toml::Value::as_array) else {
        return;
    };
    let prefix = qualify(path, name);
    for (index, item) in items.iter().enumerate() {
        let Some(table) = item.as_table() else {
            continue;
        };
        report_unknown(table, &format!("{prefix}[{index}]"), keys, unknown);
    }
}

fn named_table<'a>(parent: &'a Table, name: &str) -> Option<&'a Table> {
    parent.get(name).and_then(toml::Value::as_table)
}

fn report_unknown(table: &Table, path: &str, known: &[&str], unknown: &mut Vec<String>) {
    for key in table.keys() {
        if !known.contains(&key.as_str()) {
            unknown.push(qualify(path, key));
        }
    }
}

fn qualify(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

#[cfg(test)]
mod tests {
    use super::collect_unknown_keys;

    fn parse(text: &str) -> Vec<String> {
        let value: toml::Value = toml::from_str(text).expect("toml parses");
        collect_unknown_keys(value.as_table().expect("root table"))
    }

    #[test]
    fn known_keys_are_silent() {
        assert!(
            parse("[sidebar]\ngap = false\n[theme]\nname = \"system\"\ndark = \"rozi\"\nlight = \"rozi-light\"\n")
                .is_empty()
        );
    }

    #[test]
    fn unknown_nested_key_is_reported() {
        let unknown = parse("[sidebar]\ngap = false\nwidht = 7\n");
        assert_eq!(unknown, ["sidebar.widht"]);
    }

    #[test]
    fn unknown_top_level_key_is_reported() {
        let unknown = parse("theem = \"rozi\"\nframe_rate = 60\n");
        assert_eq!(unknown, ["theem"]);
    }

    #[test]
    fn on_click_id_is_unknown() {
        let unknown = parse(
            "[sidebar]\ntabs = [{ name = \"rows\", label = \"Rows\", on_click = { id = \"x\", send = \"hi\" } }]\n",
        );
        assert_eq!(unknown, ["sidebar.tabs[0].on_click.id"]);
    }

    #[test]
    fn unknown_sidebar_tab_field_is_reported() {
        let unknown = parse(
            "[sidebar]\ntabs = [{ name = \"x\", label = \"X\", entries = [], typo = true }]\n",
        );
        assert_eq!(unknown, ["sidebar.tabs[0].typo"]);
    }

    #[test]
    fn removed_tree_icons_option_is_reported() {
        assert_eq!(
            parse("nerd_icons = true\n[sidebar]\ntabs = [{ name = \"files\", icons = false }]\n"),
            ["sidebar.tabs[0].icons"]
        );
    }

    #[test]
    fn open_extension_tables_are_not_unknown() {
        assert!(
            parse("[extensions]\ndisabled = []\n[extensions.tasks]\nrunner = \"just\"\n")
                .is_empty()
        );
    }

    #[test]
    fn open_key_action_ids_are_not_unknown() {
        assert!(parse("[keys]\ncopy-mode = \"b\"\ncustom = { run = \"echo hi\" }\n").is_empty());
    }
}
