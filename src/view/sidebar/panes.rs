use super::super::pane::PaneContent;
use super::row::{self, Priority, Row, RowTarget, Shape, SidebarRow};
use crate::state::State;

/// The Panes tab as a tree: each workspace is a heading naming the directory its panes share, with
/// a one-line row per pane and the way to open another beneath it.
pub(super) fn panes_rows(state: &State) -> Vec<SidebarRow> {
    let mut rows = Vec::new();
    let active = state.current().active_workspace;
    let muted = super::super::fg_only(&state.theme.muted).dim();
    let budget =
        location_budget(state.sidebar_tab_width(&crate::config::SidebarTabId::new("panes")));
    for (workspace_index, workspace) in state.current().workspaces.iter().enumerate() {
        let panes = ordered_sidebar_panes(workspace);
        if panes.is_empty() && workspace_index != active {
            continue;
        }
        let label = super::workspace_heading(state, workspace_index);
        let locations: Vec<Option<String>> = panes.iter().map(|pane| pane_location(pane)).collect();
        let shared = shared_directory(&locations);
        let heading = match shared.as_deref() {
            Some(directory) => row::header_with_note(state, label, directory, Priority::Label),
            None => row::header(state, label, false),
        };
        rows.push(
            SidebarRow::header(heading)
                .shape(Shape::Heading)
                .apart()
                .keyed(format!("workspace:{workspace_index}")),
        );
        for (pane, location) in panes.into_iter().zip(locations) {
            let id = pane.id;
            let content = PaneContent::resolve(state, pane);
            let name = content
                .unavailable
                .map(str::to_owned)
                .unwrap_or_else(|| pane_identity(content.pane));
            let badge = content.linked_badge(state).unwrap_or_else(|| {
                let program = pane
                    .terminal
                    .foreground_program
                    .as_deref()
                    .unwrap_or("shell");
                // The heading already says where the workspace is; a pane elsewhere says where.
                match place(location.as_deref(), shared.as_deref()) {
                    Some(place) => format!("{} · {program}", row::truncate_start(place, budget)),
                    None => program.to_string(),
                }
            });
            // Off screen until restored; choosing the row brings it back.
            let badge = if pane.minimized {
                format!("minimized · {badge}")
            } else {
                badge
            };
            let row = Row::new(name)
                .active(state.current().focused_pane == Some(id))
                .title_style(super::super::fg_only(&state.theme.primary))
                .priority(Priority::Balanced)
                .badge_text(badge, muted);
            rows.push(
                SidebarRow::item(row, RowTarget::Pane(id))
                    .closable(crate::state::SidebarClose::Pane(id))
                    .at(1)
                    .keyed(format!("pane:{id}")),
            );
        }
        rows.push(
            SidebarRow::action(
                state,
                "New pane",
                RowTarget::NewPane {
                    workspace: workspace_index,
                },
            )
            .keyed(format!("new-pane:{workspace_index}")),
        );
    }
    rows
}

/// The deepest directory every pane is in, for the workspace heading. `None` when a pane's location
/// is unknown or on another machine, or when the panes share nothing more specific than the root.
fn shared_directory(locations: &[Option<String>]) -> Option<String> {
    let mut shared: Option<Vec<&str>> = None;
    for location in locations {
        let location = location
            .as_deref()
            .filter(|location| !location.contains('@'))?;
        let parts: Vec<&str> = location.split('/').collect();
        shared = Some(match shared {
            None => parts,
            Some(shared) => shared
                .into_iter()
                .zip(parts)
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| a)
                .collect(),
        });
    }
    let shared = shared?.join("/");
    (!shared.is_empty()).then_some(shared)
}

/// Where a pane is, said relative to its workspace's shared directory: nothing when it is there, the
/// path beneath it when below, and the whole location otherwise.
fn place<'a>(location: Option<&'a str>, shared: Option<&str>) -> Option<&'a str> {
    let location = location?;
    let Some(shared) = shared else {
        return Some(location);
    };
    if location == shared {
        return None;
    }
    let below = location
        .strip_prefix(shared)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|rest| !rest.is_empty());
    Some(below.unwrap_or(location))
}

/// Sidebar order follows the authoritative tiling tree, while floating panes retain their
/// workspace storage order because they have no tiling position. Keep the two groups separate so a
/// tree reorder is visible here without mutating `Workspace::panes`.
fn ordered_sidebar_panes(workspace: &crate::state::Workspace) -> Vec<&crate::state::Pane> {
    let mut ordered = Vec::new();
    let mut seen = Vec::new();

    for id in workspace.tiled_ids() {
        if let Some(pane) = workspace
            .panes
            .iter()
            .find(|pane| pane.id == id && !pane.floating && !pane.closing)
            && !seen.contains(&id)
        {
            seen.push(id);
            ordered.push(pane);
        }
    }

    for pane in &workspace.panes {
        if pane.floating && !pane.closing && !seen.contains(&pane.id) {
            seen.push(pane.id);
            ordered.push(pane);
        }
    }

    ordered
}

/// What a pane row calls itself.
///
/// A user-set title always wins. After that the terminal title is only trusted when a program
/// actually chose it (`nvim src/main.rs`): a shell sets OSC 2 to its prompt, which is the same
/// `user@host:` on every row followed by a path that clips before it says anything. For those the
/// working directory's leaf is the honest identity — it is the thing that differs between panes.
/// The short name a pane goes by in lists: its given name, its program's title, or its directory.
pub(crate) fn pane_identity(pane: &crate::state::Pane) -> String {
    if let Some(custom) = pane.identity.custom_title.as_deref() {
        return custom.to_string();
    }
    if let Some(title) = pane.terminal.title()
        && prompt_echo_path(&title).is_none()
    {
        return title;
    }
    if let Some(leaf) =
        pane_cwd(pane).and_then(|cwd| crate::platform::paths::path_leaf(&cwd).map(str::to_string))
    {
        return leaf;
    }
    pane.display_title(pane.terminal.title())
}

/// The pane's working directory: the one the server reports live, else the directory it was
/// launched in, else whatever a shell prompt put in the title. The last two matter on a host where
/// rozi cannot inspect the process for a live cwd — without them such a pane would know nothing
/// about itself.
fn pane_cwd(pane: &crate::state::Pane) -> Option<String> {
    let usable = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    usable(pane.terminal.cwd.as_deref())
        .or_else(|| usable(pane.identity.cwd.as_deref()))
        .or_else(|| {
            pane.terminal
                .title()
                .and_then(|title| prompt_echo_path(&title).map(str::to_string))
        })
}

/// Where the pane is, for the detail line: its working directory with `$HOME` compressed to `~`,
/// and an `@host` suffix when the shell reports a directory on another machine — whose home is not
/// this machine's, so it is left uncompressed.
fn pane_location(pane: &crate::state::Pane) -> Option<String> {
    let cwd = pane_cwd(pane)?;
    Some(match pane.terminal.cwd_host.as_deref() {
        Some(host) if !host.is_empty() => format!("{cwd}@{host}"),
        _ => crate::platform::paths::compress_home(&cwd),
    })
}

/// Character budget for a pane's place in its badge: half the sidebar's width, so the title keeps
/// the rest.
fn location_budget(width: u16) -> usize {
    usize::from(width / 2).max(8)
}

/// The working directory a shell prompt echoed into OSC 2, if that is what the title is.
///
/// Shells conventionally set the title to `user@host:cwd`, or to a bare `cwd`. Neither is an
/// identity: the `user@host` half is the same on every row, and the path is what the location line
/// already says — so as a title it clips away the leaf and tells you nothing. Recognizing it also
/// recovers a working directory on a host where rozi cannot inspect the process for one.
///
/// Matched by shape and deliberately narrow: the remainder must be a bare path and nothing else, so
/// a real title that merely mentions one (`nvim ~/Work/rozi/src/main.rs`) is left alone.
fn prompt_echo_path(title: &str) -> Option<&str> {
    crate::pane::shell_title_parts(title).map(|(_, cwd)| cwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tiling::{build_dwindle_tree, swap_tree_leaves};
    use crate::state::Pane;
    use tui_lipan::FloatRect;

    fn pane(title: Option<&str>, cwd: Option<&str>) -> Pane {
        let mut pane = Pane::new(
            1,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 20.0,
                h: 10.0,
            },
        );
        pane.terminal.title = title.map(str::to_string);
        pane.terminal.cwd = cwd.map(str::to_string);
        pane
    }

    #[test]
    fn sidebar_panes_follow_tree_order_then_stable_floats_without_closing_or_duplicates() {
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 20.0,
            h: 10.0,
        };
        let mut workspace = crate::state::Workspace::new(0);
        // Storage order deliberately differs from the tree order.
        for id in [20, 10, 30] {
            workspace.panes.push(Pane::new(id, 100, rect));
        }
        workspace.tile_tree = build_dwindle_tree(
            &[10, 20, 30],
            crate::layout::model::SplitAxis::Horizontal,
            &[],
        );
        assert!(swap_tree_leaves(
            workspace.tile_tree.as_mut().expect("tree"),
            10,
            30
        ));

        let mut floating = Pane::new(40, 100, rect);
        floating.floating = true;
        workspace.panes.push(floating);

        let mut duplicate = Pane::new(20, 100, rect);
        duplicate.floating = true;
        workspace.panes.push(duplicate);

        let mut closing = Pane::new(50, 100, rect);
        closing.closing = true;
        workspace.panes.push(closing);

        assert_eq!(
            ordered_sidebar_panes(&workspace)
                .into_iter()
                .map(|pane| pane.id)
                .collect::<Vec<_>>(),
            [30, 20, 10, 40]
        );
    }

    #[test]
    fn a_pinned_pane_is_listed_under_the_workspace_it_has_followed_to() {
        let mut state = State::new(crate::config::Config::default(), Default::default());
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: 20.0,
            h: 10.0,
        };
        let mut pinned = Pane::new(2, 100, rect);
        pinned.floating = true;
        pinned.pinned = true;
        state.current_mut().workspaces[0].panes.push(pinned);
        let heading_of = |state: &State, id: crate::pane::id::PaneId| {
            let keys: Vec<String> = panes_rows(state)
                .into_iter()
                .filter_map(|row| row.key)
                .collect();
            let at = keys
                .iter()
                .position(|key| *key == format!("pane:{id}"))
                .expect("pane listed");
            keys[..at]
                .iter()
                .rev()
                .find(|key| key.starts_with("workspace:"))
                .cloned()
        };
        assert_eq!(heading_of(&state, 2).as_deref(), Some("workspace:0"));

        crate::ops::focus::switch_workspace(&mut state, 2);
        assert_eq!(heading_of(&state, 2).as_deref(), Some("workspace:2"));
        assert_eq!(heading_of(&state, 1).as_deref(), Some("workspace:0"));
    }

    #[test]
    fn the_heading_names_the_deepest_directory_every_pane_shares() {
        let at = |paths: &[&str]| -> Vec<Option<String>> {
            paths.iter().map(|path| Some(path.to_string())).collect()
        };
        assert_eq!(
            shared_directory(&at(&["~/src/rozi/src/view", "~/src/rozi"])).as_deref(),
            Some("~/src/rozi")
        );
        assert_eq!(
            shared_directory(&at(&["~/src/rozi"])).as_deref(),
            Some("~/src/rozi")
        );
        // A shared prefix that is not a whole component is not a directory.
        assert_eq!(
            shared_directory(&at(&["~/src/rozi", "~/src/rozi-docs"])).as_deref(),
            Some("~/src")
        );
        // Nothing more specific than the root, an unknown pane, or a remote one: no heading note.
        assert_eq!(shared_directory(&at(&["/srv/a", "/home/b"])), None);
        assert_eq!(shared_directory(&at(&["~/a", "/srv"])), None);
        assert_eq!(shared_directory(&[Some("~/a".into()), None]), None);
        assert_eq!(shared_directory(&at(&["/srv/a@builder"])), None);
    }

    #[test]
    fn a_pane_says_where_it_is_only_when_the_heading_does_not() {
        assert_eq!(place(Some("~/src/rozi"), Some("~/src/rozi")), None);
        assert_eq!(
            place(Some("~/src/rozi/src/view"), Some("~/src/rozi")),
            Some("src/view")
        );
        assert_eq!(place(Some("/srv/a"), None), Some("/srv/a"));
        assert_eq!(place(None, Some("~/src/rozi")), None);
    }

    #[test]
    fn a_shell_prompt_title_is_recognized_by_shape_and_yields_its_path() {
        // The two conventional spellings, with and without the `user@host:` half.
        assert_eq!(
            prompt_echo_path("razuer@razuer:~/Work/Projects/rozi"),
            Some("~/Work/Projects/rozi")
        );
        assert_eq!(prompt_echo_path("/home/you/repo"), Some("/home/you/repo"));
        assert_eq!(prompt_echo_path("~"), Some("~"));

        // A title a program chose is left alone, even when it names a path.
        assert_eq!(prompt_echo_path("nvim ~/Work/rozi/src/main.rs"), None);
        assert_eq!(prompt_echo_path("cargo test"), None);
        // A colon that is not a `user@host` separator must not be eaten.
        assert_eq!(prompt_echo_path("make: *** [all] Error 1"), None);
        assert_eq!(prompt_echo_path("~/a:b"), Some("~/a:b"));
    }

    #[test]
    fn identity_prefers_a_real_title_and_falls_back_to_the_directory_leaf() {
        // A prompt echo is not an identity: the directory leaf is what differs between panes.
        assert_eq!(
            pane_identity(&pane(
                Some("razuer@razuer:~/Work/Projects/rozi"),
                Some("/home/razuer/Work/Projects/rozi")
            )),
            "rozi"
        );
        // A title a program set describes the pane better than its directory does.
        assert_eq!(
            pane_identity(&pane(Some("nvim src/main.rs"), Some("/home/you/repo"))),
            "nvim src/main.rs"
        );
        // A user-set title outranks both.
        let mut named = pane(Some("nvim src/main.rs"), Some("/home/you/repo"));
        named.set_custom_title("build");
        assert_eq!(pane_identity(&named), "build");
    }

    #[test]
    fn location_recovers_a_directory_from_a_prompt_title_and_marks_remote_ones() {
        // No reported cwd, but the prompt title carries one.
        assert_eq!(
            pane_location(&pane(Some("you@host:~/repo"), None)).as_deref(),
            Some("~/repo")
        );
        // A remote directory keeps its host and is never compressed against this machine's home.
        let mut remote = pane(None, Some("/srv/build"));
        remote.terminal.cwd_host = Some("builder".into());
        assert_eq!(
            pane_location(&remote).as_deref(),
            Some("/srv/build@builder")
        );
        // Nothing known at all: the row falls back to its program instead.
        assert_eq!(pane_location(&pane(None, None)), None);
    }
}
