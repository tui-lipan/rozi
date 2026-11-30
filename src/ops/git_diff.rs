use tui_lipan::prelude::*;

use tui_lipan::DiffViewMode;

use crate::session::protocol::{Capability, GitDiffPatches};
use crate::state::git_diff::{DiffSection, GitDiff};
use crate::state::{AttachmentId, SidebarFileMenu, State};
use crate::{AppRoot, Msg};

#[derive(Clone, Debug)]
pub enum Message {
    Loaded {
        epoch: AttachmentId,
        request_id: u64,
        patches: GitDiffPatches,
        error: Option<String>,
    },
    TimedOut(u64),
    Select(usize),
    Hunk {
        forward: bool,
    },
    Scrolled(DiffViewMode, usize),
    Close,
}

pub(crate) fn unavailable_reason(state: &State) -> Option<String> {
    let session = state.current();
    if session.is_guest_session() {
        return Some("Only the session owner can read Git diffs".into());
    }
    match session.session_client.as_ref() {
        None => Some("Session disconnected".into()),
        Some(client) if !client.supports(Capability::GitDiff) => Some(format!(
            "Needs this session on rozi ≥ {}",
            Capability::GitDiff.introduced_in(),
        )),
        Some(_) => None,
    }
}

pub(crate) fn open(ctx: &mut Context<AppRoot>, file: SidebarFileMenu) -> Update {
    if let Some(reason) = unavailable_reason(&ctx.state) {
        crate::pane::pty_events::notify_info(ctx, reason);
        return Update::full();
    }
    let path = file
        .path
        .strip_prefix(&file.root)
        .map_or(file.path.as_ref(), |relative| {
            relative.trim_start_matches(['/', '\\'])
        });
    let title = format!("Git diff · {path}");
    let request_id = ctx.state.next_git_diff_request;
    ctx.state.next_git_diff_request = request_id.wrapping_add(1);
    let sent = ctx
        .state
        .current()
        .session_client
        .as_ref()
        .is_some_and(|client| client.read_git_diff(request_id, file.root, file.path.to_string()));
    ctx.state.git_diff = Some(GitDiff {
        title,
        epoch: ctx.state.runtime_epoch,
        request_id,
        active: 0,
        hunk: None,
        scroll: None,
        result: (!sent).then(|| Err("Could not send the Git diff request".into())),
    });
    if !sent {
        return Update::full();
    }
    Update::full_with_command(ctx.link().command_after(
        std::time::Duration::from_secs(15),
        move |link: CommandLink<Msg>| link.send(Msg::GitDiff(Message::TimedOut(request_id))),
    ))
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, message: Message) -> Update {
    let Some(diff) = ctx.state.git_diff.as_mut() else {
        return Update::none();
    };
    match message {
        Message::Loaded {
            epoch,
            request_id,
            patches,
            error,
        } if (epoch, request_id) == (diff.epoch, diff.request_id) && diff.result.is_none() => {
            diff.result = Some(error.map_or_else(|| Ok(DiffSection::nonempty(patches)), Err));
            ctx.request_focus(crate::view::GIT_DIFF_CONTENT);
        }
        Message::TimedOut(request_id) if request_id == diff.request_id && diff.result.is_none() => {
            diff.result = Some(Err("Timed out waiting for the session host".into()));
        }
        Message::Select(index)
            if diff.result.as_ref().is_some_and(|result| {
                result
                    .as_ref()
                    .is_ok_and(|sections| index < sections.len() && index != diff.active)
            }) =>
        {
            diff.active = index;
            diff.hunk = None;
            diff.scroll = None;
            ctx.request_focus(crate::view::GIT_DIFF_CONTENT);
        }
        Message::Hunk { forward } => {
            let Some(Ok(sections)) = diff.result.as_ref() else {
                return Update::none();
            };
            let current = diff.hunk.unwrap_or(0);
            let next = if forward {
                current.checked_add(1)
            } else {
                current.checked_sub(1)
            };
            let Some(next) = next.filter(|&next| {
                sections
                    .get(diff.active)
                    .is_some_and(|section| next < section.hunks)
            }) else {
                return Update::none();
            };
            diff.hunk = Some(next);
            diff.scroll = None;
        }
        Message::Scrolled(mode, row) => {
            if diff.scroll.replace((mode, row)) == Some((mode, row)) {
                return Update::none();
            }
        }
        Message::Close => {
            ctx.state.git_diff = None;
            if ctx.state.sidebar.focused {
                crate::update::sidebar::refocus_body(ctx);
            } else {
                crate::ops::focus::request_current_pane_focus(ctx);
            }
        }
        _ => return Update::none(),
    }
    Update::full()
}

pub(crate) fn sync(state: &mut State) -> bool {
    if state
        .git_diff
        .as_ref()
        .is_some_and(|diff| diff.epoch != state.runtime_epoch)
    {
        state.git_diff = None;
        return true;
    }
    false
}
