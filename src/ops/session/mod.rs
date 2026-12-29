pub(crate) mod attach;
pub(crate) mod control_lease;
pub(crate) mod discovery;
pub(crate) mod lifecycle;
pub(crate) mod open;
pub(crate) mod remotes;

pub(crate) use attach::{
    CONNECT_HOLD, ParkLease, SessionDestination, abandon_session_reconnect,
    apply_pending_background_closes, arm_connect_hold, attach_session_by_name,
    begin_named_attach_parking, clear_pending_session_action, connect_hold_elapsed,
    disconnect_host, ensure_session_for_pty, enter_launcher, enter_sessionless,
    handle_offline_session_key, held_ephemeral_session_in, holding_previous_view,
    install_fresh_attachment, install_pending_attach, kill_current_session,
    land_on_surviving_session, mark_current_parked, may_shutdown_ephemeral, needs_session_for_pty,
    park_current_and_install, park_current_session, reconnect_after_transport_loss,
    reconnect_current_session, reconnect_dropped_sessions, recreate_lost_remote_session,
    release_background_for_exit, release_current_session, restart_current_session,
    run_pending_session_action, start_attach, start_launcher_shell, swap_to_fresh_ephemeral,
    switch_to_neighbour, switch_to_parked, switch_to_previous, upgrade_current_session,
    with_parked_in_front,
};
pub(crate) use control_lease::{
    apply_attach_policy_if_occupied, can_evict, can_restore_pane_size, decline_control,
    evict_client, finish_published_drag, flush_layout_commit, flush_live_layout_gesture,
    grant_control, grant_control_to_requester, nudge_if_follower, open_collaborators, publish_drag,
    request_control, resolve_follow_prompt, restore_pane_size, schedule_layout_commit,
    toggle_control_takeover, toggle_input_lock,
};
pub(crate) use discovery::{
    HostProbeStatus, apply_discovered_sessions, attached_session_rows, discover_picker_sessions,
    discover_remote_host_sessions, discover_sidebar_sessions, local_picker_rows,
    seed_host_registry,
};
pub(crate) use lifecycle::{
    activate_discovered_session, activate_selected_session, activate_selected_session_in,
    apply_rename_session, can_restart_discovered_session, clear_pending_session_arms,
    close_rename_session, close_session_picker, disconnect_discovered_attachment,
    disconnect_selected_attachment, disconnect_selected_host, host_can_disconnect,
    kill_discovered_session, kill_or_forget_session, kill_selected_session, open_create_session,
    open_create_session_on_host, open_ephemeral_session, open_leave_prompt, open_rename_session,
    open_session_picker, open_startup_session_picker, open_startup_session_picker_on,
    restart_discovered_session, restart_selected_session, select_session_picker_tab,
    session_picker_can_create, session_picker_creation_target, session_picker_disconnect_target,
    session_picker_tabs, session_picker_unreached_host, session_row_can_disconnect,
    session_row_can_kill, session_row_can_restart, session_row_is_current,
    session_row_is_current_offline, session_row_is_last_seen, session_row_is_restorable,
    set_session_picker_query,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod reconnect_tests;

#[cfg(test)]
mod background_reconnect_tests;
