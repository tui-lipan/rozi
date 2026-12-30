pub(crate) mod close;
pub(crate) mod namespace;
pub(crate) mod spawn;
pub(crate) mod timers;

pub(crate) use close::{
    close_pane, close_pane_inner_without_focus, prune_closed_batch_command, prune_closed_command,
    prune_closed_pane, remove_pane_after_exit,
};
pub(crate) use namespace::{
    find_displayed_pane, find_pane, find_pane_in_namespace, find_pane_in_namespace_mut,
    find_pane_mut, pane_env, pane_is_local,
};
pub(crate) use spawn::{
    PaneSpawnRequest, SpawnFloat, SpawnPlacement, focused_local_cwd, focused_server_cwd_ref,
    focused_spawn_cwd, interactive_spawn_target, pump_shared_spawns, request_pane_spawn,
    respawn_focused_pane, send_pane_spawn, session_spawn_cwd, spawn_floating_pane_at_cursor,
    spawn_interactive_pane, spawn_interactive_pane_with_focus, spawn_pane, spawn_pane_in_scratch,
    split_pane,
};
pub use timers::{LOCAL_PANE_EPOCH, lifecycle_epoch};
pub(crate) use timers::{
    finish_pane_transitions, open_timers_batch_command, open_timers_command, rearm_pane_transitions,
};

#[cfg(test)]
pub(crate) mod tests;
