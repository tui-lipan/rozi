use super::*;
use crate::msg::HostMsg;
use tui_lipan::ItemDescription;

/// What a host's row says about it, beside its marker.
///
/// The row lists a remembered session *count*, not live rows, so it never lets that count stand in
/// for having reached the host.
pub(super) fn remote_host_description(
    ctx: &Context<AppRoot>,
    entry: &crate::state::HostEntry,
) -> ItemDescription {
    let cached = crate::session::host_sessions_for(&ctx.state.remote.session_cache, &entry.target)
        .map(|sessions| sessions.len())
        .unwrap_or_default();
    let status = crate::view::vocabulary::host_connection_status(&ctx.state, &entry.target, false);
    // A failure is the one thing worth more than a session count: the row has to say why the last
    // attempt did not land, or the user is left retrying something they cannot diagnose. The short
    // phrase comes from the shared vocabulary.
    if matches!(
        status,
        crate::state::HostStatus::Unreachable | crate::state::HostStatus::Offline
    ) && let Some(error) = entry.probe.error()
    {
        return picker_description(crate::session::discovery::probe_failure_reason(error));
    }
    // Session counts win where they exist and the status is settled — "2 sessions" says more about
    // a reachable host than "reached" does. The status words themselves come from the one shared
    // vocabulary, so this row and the sidebar's badge never call the same state two things.
    let label = match (cached, status, entry.origin) {
        (
            _,
            crate::state::HostStatus::Connecting
            | crate::state::HostStatus::Installing
            | crate::state::HostStatus::Unreachable
            | crate::state::HostStatus::Offline,
            _,
        ) => crate::view::vocabulary::host_progress_label(&ctx.state, &entry.target, status)
            .to_string(),
        (count, _, _) if count > 0 => crate::view::vocabulary::count(count, "session"),
        (_, crate::state::HostStatus::Connected | crate::state::HostStatus::Reachable, _) => {
            crate::view::vocabulary::host_status_label(status).to_string()
        }
        // Listed for this run, and saved once it is reached.
        _ if ctx.state.remote.save_on_reach.contains(&entry.target) => "Not saved".to_string(),
        (_, _, crate::state::HostOrigin::Configured) => "Configured".to_string(),
        (_, _, crate::state::HostOrigin::Saved) => "Saved".to_string(),
        (_, _, crate::state::HostOrigin::Recent) => "Recent".to_string(),
        (_, _, crate::state::HostOrigin::Attached) => "Attached".to_string(),
    };
    picker_description(label)
}

pub(super) fn remote_host_label(
    ctx: &Context<AppRoot>,
    alias: &str,
    target: &crate::session::remote::RemoteTarget,
) -> String {
    let duplicate_label = ctx
        .state
        .remote
        .hosts
        .iter()
        .filter(|candidate| candidate.alias == alias)
        .count()
        > 1;
    if duplicate_label {
        format!("{alias} ({})", target.to_spec())
    } else {
        alias.to_string()
    }
}

pub(super) fn host_form_overlay(
    ctx: &Context<AppRoot>,
    form: &crate::state::HostFormState,
) -> Element {
    use crate::state::HostFormField;
    let mut dialog = super::form::CompactForm::new(
        ctx,
        form.title(),
        10,
        Msg::Host(HostMsg::CloseForm),
        "save",
        Msg::Host(HostMsg::SubmitForm),
    );
    for field in HostFormField::ORDER {
        // An explicit user@host supplies this value. Preserve the editable login until unlocked.
        let control = if field == HostFormField::User && form.user_is_locked() {
            Text::new(form.shown_user())
                .overflow(Overflow::Clip)
                .width(Length::Flex(1))
                .style(fg_only(&ctx.state.theme.muted))
                .into()
        } else {
            let input = dialog
                .input(form.input(field), field.placeholder(), move |event| {
                    Msg::Host(HostMsg::FormChanged(field, event))
                })
                .on_click(
                    ctx.link()
                        .callback(move |_| Msg::Host(HostMsg::FormClicked(field))),
                );
            crate::view::scripted(input, crate::view::host_form_input_key(field))
        };
        dialog = dialog.row(field.label(), form.focus == field, control);
    }
    dialog
        .warning(form.error.as_deref())
        .render("rozi-host-form-modal")
}
