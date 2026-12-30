pub(crate) mod input;
pub(crate) mod notifications;
pub(crate) mod pointer_flow;
pub(crate) mod resize;

pub(crate) use input::{
    PendingPasteQueue, ReadyPaneInput, forward_key_to_pane, handle_pane_input, handle_pane_mouse,
    handle_pane_scroll, paste_pane_bytes_in_namespace, paste_pane_bytes_in_namespace_now,
    prepare_pane_paste_in_namespace, scroll_pane_in_namespace, send_pane_bytes,
    send_pane_bytes_now,
};
pub(crate) use notifications::{
    ANNOUNCEMENT_TOAST_SECS, PaneStatusNotification, ToastBody, ToastKey, TrackedToast,
    confirm_toast, dismiss_tour_reminder, dismiss_update_notice, failed_rows_notice,
    finished_rows_notice, maybe_notify_pane_exit, maybe_notify_pane_failure,
    maybe_notify_pane_status, maybe_notify_program_status, maybe_notify_rows_done,
    maybe_notify_rows_failed, maybe_notify_session_agent, notify_announcement, notify_error,
    notify_info, notify_offer, notify_on, notify_path_error, notify_path_info,
    notify_screenshot_saved, notify_update, notify_update_installed, notify_warning, push_toast,
    toast_may_be_up,
};
pub(crate) use resize::{flush_background_resizes, flush_pending_resizes, handle_pane_resize};

#[cfg(test)]
mod tests;
