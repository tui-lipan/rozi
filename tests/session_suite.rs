mod common;

#[path = "suites/session/headless_control_e2e.rs"]
mod headless_control_e2e;
#[path = "suites/session/pane_status_e2e.rs"]
mod pane_status_e2e;
#[path = "suites/session/pane_transfer.rs"]
mod pane_transfer;
#[cfg(unix)]
#[path = "suites/session/program_status_e2e.rs"]
mod program_status_e2e;
#[path = "suites/session/published_rows_e2e.rs"]
mod published_rows_e2e;
#[cfg(unix)]
#[path = "suites/session/record_e2e.rs"]
mod record_e2e;
#[path = "suites/session/session_file_tree.rs"]
mod session_file_tree;
#[cfg(unix)]
#[path = "suites/session/session_login_environment.rs"]
mod session_login_environment;
#[path = "suites/session/session_multi_client.rs"]
mod session_multi_client;
#[path = "suites/session/session_platform_env.rs"]
mod session_platform_env;
#[path = "suites/session/session_protocol_errors.rs"]
mod session_protocol_errors;
#[path = "suites/session/session_protocol_skew.rs"]
mod session_protocol_skew;
#[path = "suites/session/session_protocol_smoke.rs"]
mod session_protocol_smoke;
#[cfg(unix)]
#[path = "suites/session/session_scrollback.rs"]
mod session_scrollback;
#[cfg(unix)]
#[path = "suites/session/session_subscribe_e2e.rs"]
mod session_subscribe_e2e;
#[path = "suites/session/session_wire_tolerance.rs"]
mod session_wire_tolerance;
#[path = "suites/session/session_worktree.rs"]
mod session_worktree;
