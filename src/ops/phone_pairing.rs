//! The *Pair a phone* dialog: lets a phone in to the machine that the session on screen runs on.
//!
//! It runs `rozi pair`'s own code as the person at this client, so neither the session server nor
//! the client's role in the session matters.

use std::sync::Arc;
use std::time::Duration;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::msg::Msg;
use crate::pairing::{End, Open, Terms};
use crate::state::{PairedPhone, PairingStage, PhonePairing};
use crate::update::phone_pairing::{Msg as PairingMsg, Progress};

/// How often it looks for the phone's answer.
const LOOK: Duration = Duration::from_millis(250);
/// Time to read who is in.
const SETTLE: Duration = Duration::from_millis(3500);

pub(crate) fn open(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.phone_pairing.is_some() {
        crate::ops::focus::request_phone_pairing_focus(ctx);
        return Update::full();
    }
    start(ctx)
}

/// Make a code, in place of the last one if there is any.
pub(crate) fn start(ctx: &mut Context<AppRoot>) -> Update {
    let target = ctx.state.current().remote_target.clone();
    let host = target.as_ref().map(|target| target.display_label());
    let pairing = PhonePairing::new(host);
    let id = pairing.id();
    let wanted = Arc::downgrade(&pairing.attempt);
    ctx.state.phone_pairing = Some(pairing);
    ctx.state.commands_dirty = true;
    crate::ops::focus::request_phone_pairing_focus(ctx);
    // A test must not let a key into the account that runs it.
    if cfg!(test) {
        return Update::full();
    }
    let config = ctx.state.config.remote.clone();
    let run = move |link: CommandLink<Msg>| {
        let tell = |progress| link.send(Msg::PhonePairing(PairingMsg::Of(id, progress)));
        let opened = match &target {
            Some(target) => Open::there(target, &config),
            None => Open::here(Terms::default(), || wanted.strong_count() > 0),
        };
        let open = match opened {
            Ok(open) => Arc::new(open),
            Err(why) => {
                tell(Progress::Ended(End::Failed(why)));
                return;
            }
        };
        // The dialog alone keeps it open.
        let watched = Arc::downgrade(&open);
        tell(Progress::Opened(open));
        let mut told = None;
        while let Some(open) = watched.upgrade() {
            if let Some(end) = open.end() {
                tell(Progress::Ended(end));
                return;
            }
            let left = open.left().as_secs();
            if told.replace(left) != Some(left) {
                tell(Progress::Waiting);
            }
            drop(open);
            std::thread::sleep(LOOK);
        }
    };
    Update::full_with_command(ctx.link().command(move |link| {
        std::thread::spawn(move || run(link));
    }))
}

pub(crate) fn close(ctx: &mut Context<AppRoot>) -> Update {
    if ctx.state.phone_pairing.take().is_none() {
        return Update::none();
    }
    ctx.state.commands_dirty = true;
    crate::update::focus_beneath_ssh_prompts(ctx);
    Update::full()
}

pub(crate) fn copy_link(ctx: &mut Context<AppRoot>) -> Update {
    let Some(PairingStage::Open { open, .. }) =
        ctx.state.phone_pairing.as_ref().map(|open| &open.stage)
    else {
        return Update::none();
    };
    let link = open.link.clone();
    match ctx.clipboard().copy(&link) {
        Ok(()) => crate::pane::pty_events::notify_info(ctx, "Copied pairing link"),
        Err(error) => crate::pane::pty_events::notify_error(ctx, "Copy failed", error.to_string()),
    };
    Update::full()
}

pub(crate) fn progress(ctx: &mut Context<AppRoot>, id: u64, progress: Progress) -> Update {
    let at = ctx.effect_phase();
    let link = ctx.link().clone();
    // Dropping what comes for a dialog that is gone closes its pairing.
    let Some(pairing) = ctx
        .state
        .phone_pairing
        .as_mut()
        .filter(|pairing| pairing.id() == id)
    else {
        return Update::none();
    };
    match progress {
        Progress::Opened(open) => {
            let left = open.left();
            pairing.stage = PairingStage::Open { open, left };
        }
        Progress::Waiting => {
            let PairingStage::Open { open, left } = &mut pairing.stage else {
                return Update::none();
            };
            *left = open.left();
        }
        Progress::Ended(End::Paired { phone, user }) => {
            let PairingStage::Open { open, .. } = &pairing.stage else {
                return Update::none();
            };
            pairing.stage = PairingStage::Paired {
                link: open.link.clone(),
                phone: PairedPhone {
                    name: phone,
                    user,
                    at,
                },
            };
            let settled = link.command_after(SETTLE, move |link: CommandLink<Msg>| {
                link.send(Msg::PhonePairing(PairingMsg::Of(id, Progress::Settled)))
            });
            return Update::full_with_command(settled);
        }
        Progress::Ended(End::Failed(why)) => pairing.stage = PairingStage::Failed(why),
        Progress::Ended(End::RanOut | End::Cancelled) => pairing.stage = PairingStage::RanOut,
        Progress::Settled => return close(ctx),
    }
    Update::full()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tui_lipan::{KeyCode, KeyEvent, KeyMods, Rect, TestBackend};

    use super::*;
    use crate::input::Action;

    fn backend(columns: u16, rows: u16) -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: columns,
            h: rows,
        });
        backend.state_mut().config.animations.enabled = false;
        // It needs no session, and so none that knows about phones.
        backend.dispatch(Msg::RunAction(Action::PairPhone)).unwrap();
        backend.render();
        backend
    }

    fn tell(backend: &mut TestBackend<AppRoot>, id: u64, progress: Progress) {
        backend
            .dispatch(Msg::PhonePairing(PairingMsg::Of(id, progress)))
            .unwrap();
        backend.render();
    }

    fn attempt(backend: &TestBackend<AppRoot>) -> u64 {
        backend.state().phone_pairing.as_ref().unwrap().id()
    }

    fn screen(backend: &TestBackend<AppRoot>) -> String {
        backend.capture_frame().to_fixed_grid_lines().join("\n")
    }

    fn press(backend: &mut TestBackend<AppRoot>, code: KeyCode) {
        let mods = KeyMods::default();
        backend.send_key(KeyEvent::new(code, mods)).unwrap();
        backend.render();
    }

    fn keys(directory: &Path) -> String {
        std::fs::read_to_string(directory.join("authorized_keys")).unwrap()
    }

    #[test]
    fn a_code_is_valid_for_as_long_as_its_dialog_is_open() {
        crate::test_support::on_large_stack(|| {
            let directory = tempfile::tempdir().unwrap();
            let mut backend = backend(80, 24);
            assert!(screen(&backend).contains("Looking for a way"));
            let id = attempt(&backend);
            let open = Arc::new(Open::in_directory(directory.path()));
            tell(&mut backend, id, Progress::Opened(open));
            let shown = screen(&backend);
            for words in ["Pair a phone", "Hosts, then Add host", "me@workbox", "left"] {
                assert!(shown.contains(words), "{words}\n{shown}");
            }
            assert!(keys(directory.path()).contains("--pair-accept"));

            press(&mut backend, KeyCode::Esc);
            assert!(backend.state().phone_pairing.is_none());
            assert_eq!(keys(directory.path()), "");
        });
    }

    #[test]
    fn a_code_that_comes_after_its_dialog_closed_lets_nobody_in() {
        crate::test_support::on_large_stack(|| {
            let directory = tempfile::tempdir().unwrap();
            let mut backend = backend(80, 24);
            let earlier = attempt(&backend);
            press(&mut backend, KeyCode::Esc);
            backend.dispatch(Msg::RunAction(Action::PairPhone)).unwrap();
            let open = Arc::new(Open::in_directory(directory.path()));
            tell(&mut backend, earlier, Progress::Opened(open));
            assert!(screen(&backend).contains("Looking for a way"));
            assert_eq!(keys(directory.path()), "");
        });
    }

    #[test]
    fn it_says_who_is_in_and_offers_another_code_when_nobody_is() {
        crate::test_support::on_large_stack(|| {
            let directory = tempfile::tempdir().unwrap();
            let mut backend = backend(80, 24);
            let id = attempt(&backend);
            tell(&mut backend, id, Progress::Ended(End::RanOut));
            assert!(screen(&backend).contains("No phone answered in time"));

            press(&mut backend, KeyCode::Enter);
            assert!(screen(&backend).contains("Looking for a way"));
            let id = attempt(&backend);
            let open = Arc::new(Open::in_directory(directory.path()));
            tell(&mut backend, id, Progress::Opened(open));
            let end = End::Paired {
                phone: "Pixel".into(),
                user: "me".into(),
            };
            let code = |backend: &TestBackend<AppRoot>| {
                let lines = backend.capture_frame().to_fixed_grid_lines();
                let code = lines.iter().map(|line| line.chars().take(44).collect());
                code.take(20).collect::<Vec<String>>()
            };
            let before = code(&backend);
            tell(&mut backend, id, Progress::Ended(end));
            assert!(screen(&backend).contains("Pixel is in"));
            assert_eq!(code(&backend)[1..], before[1..], "nothing moves");
            tell(&mut backend, id, Progress::Settled);
            assert!(backend.state().phone_pairing.is_none());
        });
    }

    #[test]
    fn the_whole_code_shows_wherever_there_is_room_for_it() {
        crate::test_support::on_large_stack(|| {
            let directory = tempfile::tempdir().unwrap();
            for (columns, rows, words) in [
                (140, 50, true),
                (80, 24, true),
                (77, 23, true),
                (50, 34, true),
                (46, 32, true),
                (60, 22, false),
                (37, 20, false),
            ] {
                let mut backend = backend(columns, rows);
                let id = attempt(&backend);
                let open = Arc::new(Open::in_directory(directory.path()));
                tell(&mut backend, id, Progress::Opened(open));
                let shown = screen(&backend);
                let size = format!("{columns}x{rows}\n{shown}");
                // A code of 33 modules has 17 rows of them, and its frame is whole.
                let code = shown.lines().filter(|line| line.contains(['█', '▀', '▄']));
                let code = code.count();
                assert!(code >= 17, "{code} {size}");
                assert!(shown.contains('╭') && shown.contains('╯'), "{size}");
                assert_eq!(shown.contains("Add host"), words, "{size}");
                assert_eq!(shown.contains("copy link"), words, "{size}");
            }
            let mut backend = backend(36, 19);
            let id = attempt(&backend);
            let open = Arc::new(Open::in_directory(directory.path()));
            tell(&mut backend, id, Progress::Opened(open));
            assert!(screen(&backend).contains("copy link"));
        });
    }
}
