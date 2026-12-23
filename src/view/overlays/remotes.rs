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

/// Width of the host editor's label column, so `Host`, `Username`, and `Port` line their fields up.
const HOST_FORM_LABEL_WIDTH: u16 = 10;

/// One line of the host editor.
///
/// Only the line the cursor is on mounts an editable `Input`; the others show what they hold as
/// plain text. One input in the dialog means the framework's focus ring has nothing to shuffle
/// between, so `Tab` — claimed at the root, see `input::routing` — is the only thing that moves the
/// cursor, and a keystroke can never land on the line being left.
///
/// A *Username* the host line has already answered never takes the cursor at all: there is nothing
/// to type into it, and stopping there would only invite the user to contradict the host line.
fn host_form_row(
    ctx: &Context<AppRoot>,
    form: &crate::state::HostFormState,
    field: crate::state::HostFormField,
) -> Element {
    let theme = &ctx.state.theme;
    let locked = field == crate::state::HostFormField::User && form.user_is_locked();
    let focused = form.focus == field && !locked;
    let label_style = if focused {
        fg_only(&theme.primary).bold()
    } else {
        fg_only(&theme.muted)
    };
    let input: Element =
        if focused {
            Input::bound(form.input(field))
                .placeholder(field.placeholder())
                .style(theme.primary.patch(Style::new().bg(theme.surface.element)))
                .focus_style(
                    Style::new()
                        .bg(theme.surface.element)
                        .patch(input_focus_style(theme)),
                )
                .selection_style(theme.text_selection)
                .width(Length::Flex(1))
                .border(false)
                .padding((0, 0))
                .on_change(ctx.link().callback(move |event: InputEvent| {
                    Msg::Host(HostMsg::FormChanged(field, event))
                }))
                .on_key(ctx.link().key_handler(|key| {
                    if key.is(KeyCode::Esc) {
                        Some(Msg::Host(HostMsg::CloseForm))
                    } else if key.code == KeyCode::Enter && !key.mods.ctrl && !key.mods.alt {
                        Some(Msg::Host(HostMsg::SubmitForm))
                    } else {
                        None
                    }
                }))
                .key(crate::view::host_form_input_key())
        } else {
            // A locked *Username* shows the host line's login rather than the user's own text, and says
            // so by reading as derived: clearing the `user@` gives the line and its contents back.
            let (text, derived) = if locked {
                (form.shown_user(), true)
            } else {
                (form.input(field).text(), false)
            };
            let (text, style) = if text.is_empty() {
                (field.placeholder(), fg_only(&theme.muted).italic())
            } else if derived {
                (text, fg_only(&theme.muted))
            } else {
                (text, fg_only(&theme.primary))
            };
            Text::new(text)
                .overflow(Overflow::Clip)
                .width(Length::Flex(1))
                .style(style)
                .into()
        };
    HStack::new()
        .height(Length::Auto)
        .padding((0, 1, 0, 0))
        .child(
            // A borderless field in a borderless dialog needs *something* saying which line the
            // next keystroke lands on. The bold label alone is too quiet on a line whose only other
            // content is a placeholder.
            Text::new(if focused { "› " } else { "  " })
                .overflow(Overflow::Clip)
                .width(Length::Px(2))
                .style(fg_only(&theme.accent)),
        )
        .child(
            Text::new(field.label())
                .overflow(Overflow::Clip)
                .width(Length::Px(HOST_FORM_LABEL_WIDTH))
                .style(label_style),
        )
        .child(input)
        .into()
}

/// The *Add host* / *Edit host* form: host, login, and port, always all three.
///
/// Adding and editing show the same shape. A form that reveals its fields as it goes hides what it
/// is going to ask for, and the answer to "what does rozi store about a host" should be legible
/// from the dialog itself rather than discovered one `Enter` at a time.
pub(super) fn host_form_overlay(
    ctx: &Context<AppRoot>,
    form: &crate::state::HostFormState,
) -> Element {
    let theme = &ctx.state.theme;
    let mut body = VStack::new().height(Length::Auto).padding((1, 0, 0, 0));
    for field in crate::state::HostFormField::ORDER {
        body = body.child(host_form_row(ctx, form, field));
    }
    if let Some(error) = form.error.as_deref() {
        body = body.child(
            HStack::new()
                .height(Length::Auto)
                .padding((1, 1, 0, 1))
                .child(
                    Text::new(error)
                        .overflow(Overflow::Wrap)
                        .width(Length::Flex(1))
                        .style(Style::new().fg(theme.status.warning).italic()),
                ),
        );
    }
    // `tab` alone: Shift+Tab goes back, but a hint bar that spells out both halves of one
    // convention spends a pill saying what every dialog already does.
    body = body.child(
        hint_row()
            .child(hint_button(
                ctx,
                "save",
                "enter",
                Msg::Host(HostMsg::SubmitForm),
            ))
            .child(hint_pill(theme, "next field", "tab")),
    );

    action_palette_modal(ctx, form.title())
        .on_close(ctx.link().callback(|_| Msg::Host(HostMsg::CloseForm)))
        .child(body)
        .key("rozi-host-form-modal")
}
