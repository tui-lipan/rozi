#![allow(dead_code)]

use rozi::AppRoot;
use rozi::layout::shared::{
    FracRect, SHARED_LAYOUT_VERSION, SharedLayout, SharedPane, SharedWorkspace,
};
use rozi::layout::tiling::build_dwindle_tree;
use rozi::layout::tree_ser::{SerializedLayoutKind, SerializedSplitAxis, SerializedTree};
use rozi::pane::id::PaneId;
use rozi::session::protocol::{
    ClientInfo, PROTOCOL_VERSION, PaneCommandPhase, PaneCwdSource, PaneMeta, PaneRuntimeState,
    ServerMessage,
};
use rozi::state::Pane;
use tui_lipan::TestBackend;
use tui_lipan::{FloatRect, Rect, TerminalScreen};

const CORPUS_BYTES: usize = 256 * 1024;
pub const SEARCH_COLS: u16 = 250;
pub const SEARCH_ROWS: u16 = 60;
pub const SEARCH_SCROLLBACK: usize = 5_000;
pub const SEARCH_LINES: usize = 5_000;
pub const SEARCH_PANE_COUNTS: [usize; 3] = [1, 8, 16];
pub const SEARCH_SPARSE_QUERY: &str = "styled-search-needle";
pub const SEARCH_DENSE_QUERY: &str = "line-";
pub const SEARCH_NO_MATCH_QUERY: &str = "absent-search-token";
pub const SNAPSHOT_COLS: u16 = 250;
pub const SNAPSHOT_ROWS: u16 = 60;
pub const SNAPSHOT_PANE_COUNTS: [usize; 3] = [1, 8, 16];
pub const SNAPSHOT_HISTORY_ROWS: [usize; 3] = [0, 1_000, 5_000];

pub fn screen(cols: u16, rows: u16) -> TerminalScreen {
    TerminalScreen::new(rows, cols, 5_000)
}

pub fn plain_lines() -> Vec<u8> {
    repeat_to_size(
        b"2026-07-14T12:34:56.789Z INFO worker=17 request=8f31 elapsed_ms=12 path=/api/items\r\n",
        CORPUS_BYTES,
    )
}

pub fn sgr_heavy() -> Vec<u8> {
    repeat_to_size(
        b"\x1b[1;38;5;196mERROR\x1b[0m \x1b[38;2;80;160;240mservice\x1b[0m \x1b[4;3;48;5;235mstyled payload\x1b[0m\r\n",
        CORPUS_BYTES,
    )
}

pub fn scroll_regions() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(CORPUS_BYTES);
    let mut line = 0_u32;
    while bytes.len() < CORPUS_BYTES {
        bytes.extend_from_slice(b"\x1b[2;23r");
        bytes.extend_from_slice(
            format!(
                "\x1b[{};1Hline {line:06} | editor body\x1b[K",
                2 + line % 22
            )
            .as_bytes(),
        );
        bytes.extend_from_slice(b"\x1b[23;1H\n\x1b[1;1Hstatus: NORMAL\x1b[K");
        line += 1;
    }
    bytes.truncate(CORPUS_BYTES);
    bytes
}

pub fn wide_unicode() -> Vec<u8> {
    let line = "東京の端末 測試資料 안녕하세요 🦀🚀🙂 family: 👨‍👩‍👧‍👦 combining: e\u{301}\r\n";
    let mut bytes = Vec::with_capacity(CORPUS_BYTES);
    while bytes.len() + line.len() <= CORPUS_BYTES {
        bytes.extend_from_slice(line.as_bytes());
    }
    bytes
}

pub fn cat_large() -> Vec<u8> {
    let mut line = b"\x1b[0m".to_vec();
    line.extend(std::iter::repeat_n(b'x', 4_089));
    line.extend_from_slice(b"\r\n");
    repeat_to_size(&line, 1024 * 1024)
}

pub fn bytes_of_len(len: usize) -> Vec<u8> {
    let source = plain_lines();
    repeat_to_size(&source, len)
}

pub fn scrollback_search_corpus() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(SEARCH_LINES * 40);
    for line in 0..SEARCH_LINES {
        if line.is_multiple_of(100) {
            bytes.extend_from_slice(
                format!("line-{line:05} styled-search-needle payload\r\n").as_bytes(),
            );
        } else {
            bytes.extend_from_slice(format!("line-{line:05} ordinary payload\r\n").as_bytes());
        }
    }
    bytes
}

pub fn resurrection_snapshot_corpus(pane_id: u32, history_rows: usize) -> Vec<u8> {
    let line_count = history_rows + usize::from(SNAPSHOT_ROWS) - 1;
    let line_width = usize::from(SNAPSHOT_COLS) - 1;
    let mut bytes = Vec::with_capacity(line_count * (line_width + 2));
    for line in 0..line_count {
        let prefix = format!("pane={pane_id:02} history={line:05} ");
        bytes.extend_from_slice(prefix.as_bytes());
        for col in prefix.len()..line_width {
            bytes.push(b'a' + ((line + col + pane_id as usize) % 26) as u8);
        }
        bytes.extend_from_slice(b"\r\n");
    }
    bytes
}

pub fn dirty_screen(cols: u16, rows: u16) -> TerminalScreen {
    let mut terminal = screen(cols, rows);
    let mut seed = Vec::with_capacity(usize::from(cols) * usize::from(rows) * 2);
    for row in 0..rows {
        seed.extend_from_slice(
            format!("\x1b[{};1H\x1b[38;5;{}m", row + 1, 16 + row % 216).as_bytes(),
        );
        for col in 0..cols {
            seed.push(b'a' + ((u32::from(row) + u32::from(col)) % 26) as u8);
        }
    }
    terminal.process_bytes(&seed);
    terminal
}

pub fn attached_message() -> ServerMessage {
    let layout = large_layout();
    ServerMessage::Attached {
        capabilities: None,
        session_instance: rozi::session::protocol::SessionInstanceId::generate(),
        origin: rozi::session::origin::SessionOrigin::default(),
        rozi_version: None,
        handoff_claimed: None,
        protocol_min: None,
        protocol_version: PROTOCOL_VERSION,
        effective_protocol: PROTOCOL_VERSION,
        session: "benchmark-session".to_string(),
        client_id: 7,
        panes: layout
            .workspaces
            .iter()
            .flat_map(|workspace| workspace.panes.iter())
            .map(|pane| PaneMeta {
                scrollback: 5000,
                pane_id: pane.pane_id,
                generation: pane.generation,
                agents: Vec::new(),
                cols: 200,
                rows: 60,
                fit: None,
                pid: Some(10_000 + pane.pane_id),
                title: pane.title.clone(),
                program_title: None,
                original_user: Some("benchmark".to_string()),
                exited: None,
                logging: pane.pane_id.is_multiple_of(3),
                runtime: PaneRuntimeState {
                    link_launch: None,
                    cwd: pane.cwd.clone(),
                    cwd_host: None,
                    display_path: pane.cwd.clone(),
                    project_root: pane.cwd.clone(),
                    git_branch: Some("bench".to_string()),
                    repository: None,
                    foreground_pid: None,
                    cwd_source: PaneCwdSource::ShellReport,
                    command_phase: PaneCommandPhase::Executing,
                    foreground_program: Some("benchmark-worker".to_string()),
                    foreground_shell: false,
                    foreground_programs: vec!["benchmark-worker".to_string()].into_boxed_slice(),
                    foreground_executable: None,
                    foreground_arguments: Vec::new(),
                    last_exit_status: Some(0),
                    status: None,
                    detected_agent: None,
                    agent_launch: 0,
                    work_started_at: None,
                    rows: Vec::new(),
                    integration: None,
                    recording: false,
                    drag_and_drop: Default::default(),
                    command: None,
                    sequence: u64::from(pane.pane_id),
                },
            })
            .collect(),
        layout_rev: 4_096,
        layout: Some(layout),
        controller: Some(7),
        clients: (0_u64..32)
            .map(|id| ClientInfo {
                id,
                label: format!("client-{id:02}-workstation"),
                read_only: id % 5 == 0,
                requesting_control: id % 7 == 0,
                parked: id % 3 == 0,
                role: None,
                user: None,
            })
            .collect(),
        input_locked: false,
        allow_takeover: false,
    }
}

pub fn layout_committed_message() -> ServerMessage {
    ServerMessage::LayoutCommitted {
        rev: 4_097,
        author: 7,
        layout: large_layout(),
        live: false,
    }
}

fn large_layout() -> SharedLayout {
    SharedLayout {
        version: SHARED_LAYOUT_VERSION,
        pane_geometry: Default::default(),
        canvas_cols: 320,
        canvas_rows: 90,
        workspaces: (0..10)
            .map(|index| {
                let first_id = (index * 16 + 1) as u32;
                let panes = (0..16)
                    .map(|offset| {
                        let pane_id = first_id + offset;
                        SharedPane {
                            place: None,
                            pane_id,
                            generation: 100 + u64::from(pane_id),
                            title: Some(format!("workspace-{index}-pane-{offset}")),
                            profile_name: Some(format!("benchmark-profile-{}", offset % 4)),
                            cwd: Some(format!("/workspace/project-{index}/module-{offset}")),
                            launch: Some(rozi::pane::launch::PaneLaunch::shell(format!(
                                "benchmark-worker --shard {offset} --verbose"
                            ))),
                            replay: false,
                            keep_open: offset % 3 == 0,
                            floating: offset == 15,
                            pinned: false,
                            minimized: false,
                            fullscreen: false,
                            rect: (offset == 15).then_some(FracRect {
                                x: 0.15,
                                y: 0.1,
                                w: 0.7,
                                h: 0.75,
                            }),
                            scrollable_width: rozi::layout::model::DEFAULT_SCROLLABLE_WIDTH,
                        }
                    })
                    .collect();
                SharedWorkspace {
                    spatial: false,
                    index,
                    name: Some(format!("benchmark-workspace-{index}")),
                    synchronized: index % 2 == 0,
                    layout: SerializedLayoutKind::Dwindle,
                    start_axis: SerializedSplitAxis::Horizontal,
                    split_ratios: (0..15)
                        .map(|offset| 0.35 + (offset % 5) as f32 * 0.05)
                        .collect(),
                    tree: Some(balanced_tree(first_id, 16)),
                    panes,
                    canvas: None,
                    window: None,
                    reopen: None,
                }
            })
            .collect(),
    }
}

fn balanced_tree(first: u32, count: u32) -> SerializedTree<u32> {
    if count == 1 {
        return SerializedTree::Leaf { pane: first };
    }
    let left = count / 2;
    SerializedTree::Split {
        axis: if count.is_multiple_of(2) {
            SerializedSplitAxis::Horizontal
        } else {
            SerializedSplitAxis::Vertical
        },
        ratio: 0.5,
        first: Box::new(balanced_tree(first, left)),
        second: Box::new(balanced_tree(first + left, count - left)),
    }
}

fn repeat_to_size(pattern: &[u8], size: usize) -> Vec<u8> {
    assert!(!pattern.is_empty());
    let mut bytes = Vec::with_capacity(size);
    while bytes.len() < size {
        let remaining = size - bytes.len();
        bytes.extend_from_slice(&pattern[..remaining.min(pattern.len())]);
    }
    bytes
}

const VIEWPORT: Rect = Rect {
    x: 0,
    y: 0,
    w: 200,
    h: 60,
};

/// A backend with `panes` tiled panes, each pre-filled with `corpus` so every pane carries a
/// realistic styled snapshot rather than an empty screen.
///
/// The setup details here are load-bearing and are pinned by `tests/suites/pane/bench_setup_sanity.rs`:
/// `opening` must be cleared (an opening pane animates in from nothing) and ids must start past
/// the pane `State::new` seeds (a reused id inherits stale transition entries). Getting either
/// wrong renders an almost empty frame while the state still looks correct.
pub fn backend_with_panes(panes: usize, corpus: &[u8]) -> TestBackend<AppRoot> {
    rozi::test_support::isolate_user_dirs();
    let mut backend = TestBackend::new(AppRoot::default());
    backend.set_viewport(VIEWPORT);
    {
        let state = backend.state_mut();
        state.current_mut().workspaces[0].panes.clear();
        state.current_mut().workspaces[0].tile_tree = None;
        let rect = FloatRect {
            x: 0.0,
            y: 0.0,
            w: f32::from(VIEWPORT.w),
            h: f32::from(VIEWPORT.h),
        };
        let mut ids = Vec::with_capacity(panes);
        for index in 0..panes {
            let id = index as PaneId + 10;
            let mut pane = Pane::new(id, 5_000, rect);
            pane.opening = false;
            pane.terminal_active = true;
            pane.terminal.process_server_output(corpus);
            state.current_mut().workspaces[0].panes.push(pane);
            ids.push(id);
        }
        let start_axis = state.current().workspaces[0].start_axis;
        let ratios = state.current().workspaces[0].split_ratios.clone();
        state.current_mut().workspaces[0].tile_tree = build_dwindle_tree(&ids, start_axis, &ratios);
        state.current_mut().next_pane_id = panes as PaneId + 10;
        state.current_mut().focused_pane = Some(10);
        state.current_mut().workspaces[0].focused_pane = Some(10);
    }
    backend.render();
    backend
}
