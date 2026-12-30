//! The modal that stands in for the terminal prompt `ssh` would otherwise write over the UI.
//!
//! Two properties matter enough to pin: the question reaches the user verbatim (a host-key
//! fingerprint is unusable summarized), and a secret never lands on screen — including in the
//! frame a capture or a screen share would pick up.

use rozi::AppRoot;
use rozi::msg::HostMsg;
use rozi::session::remote::{
    AskpassKind, InstallPlan, KeyLoginOutcome, KeyLoginPlan, RemoteTarget,
};
use tui_lipan::TestBackend;
use tui_lipan::{KeyCode, KeyEvent, KeyMods, Rect};

/// The offer to create a key, add it and try it.
const KEY_LOGIN: AskpassKind = AskpassKind::KeyLogin {
    plan: KeyLoginPlan {
        creates: true,
        checks: true,
    },
};

/// The offer to install rozi on a host of another platform.
const INSTALL: AskpassKind = AskpassKind::Install {
    probe_epoch: None,
    plan: InstallPlan { downloads: true },
};

fn askpass_backend(kind: AskpassKind, prompt: &str) -> TestBackend<AppRoot> {
    rozi::test_support::isolate_user_dirs();
    let mut backend = TestBackend::new(AppRoot::default());
    backend.state_mut().config.animations.picker = rozi::layout::anim::PickerAnimationStyle::Off;
    backend.set_viewport(Rect {
        x: 0,
        y: 0,
        w: 100,
        h: 30,
    });
    backend
        .dispatch(rozi::Msg::RemoteAskpassPrompt {
            id: 7,
            session: "ssh-1".to_string(),
            attach_epoch: None,
            connect_epoch: None,
            kind,
            prompt: prompt.to_string(),
        })
        .expect("dispatch prompt");
    backend
}

fn rendered_lines(backend: &mut TestBackend<AppRoot>) -> String {
    backend.render();
    backend.advance(std::time::Duration::from_millis(200));
    backend.capture_frame().to_fixed_grid_lines().join("\n")
}

fn type_text(backend: &mut TestBackend<AppRoot>, text: &str) {
    backend.render();
    for character in text.chars() {
        backend
            .send_key(KeyEvent::new(KeyCode::Char(character), KeyMods::NONE))
            .expect("type into the prompt");
    }
}

fn prompt_msg(id: u64, session: &str, prompt: &str) -> rozi::Msg {
    rozi::Msg::RemoteAskpassPrompt {
        id,
        session: session.to_string(),
        attach_epoch: None,
        connect_epoch: None,
        kind: AskpassKind::Secret,
        prompt: prompt.to_string(),
    }
}

/// A backend with the picker's Hosts tab open, which is where an ssh prompt is raised from.
fn picker_backend() -> TestBackend<AppRoot> {
    rozi::test_support::isolate_user_dirs();
    let mut backend = TestBackend::new(AppRoot::default());
    backend.state_mut().config.animations.picker = rozi::layout::anim::PickerAnimationStyle::Off;
    backend.set_viewport(Rect {
        x: 0,
        y: 0,
        w: 100,
        h: 30,
    });
    backend
        .dispatch(rozi::Msg::Host(rozi::msg::HostMsg::Browse))
        .expect("open the hosts tab");
    backend
}

#[test]
fn a_password_prompt_names_the_account_and_masks_what_is_typed() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = askpass_backend(AskpassKind::Secret, "dev@workbox's password: ");
        type_text(&mut backend, "hunter2");
        let frame = rendered_lines(&mut backend);

        assert!(
            frame.contains("dev@workbox"),
            "the prompt says which account:\n{frame}"
        );
        assert!(
            !frame.contains("hunter2"),
            "the secret must never reach the screen:\n{frame}"
        );
        assert!(frame.contains("•••••••"), "masked instead:\n{frame}");
        let snapshot = backend.capture_ui_snapshot();
        let password = snapshot
            .widgets
            .iter()
            .find(|widget| widget.placeholder.as_deref() == Some("Password or passphrase"))
            .expect("password widget");
        assert!(password.value_masked && password.value.is_none());
    });
}

/// A fingerprint the user cannot read is a fingerprint they cannot check, so the confirmation
/// carries the whole question and echoes the answer back.
#[test]
fn a_host_key_prompt_shows_the_fingerprint_and_does_not_mask_the_answer() {
    rozi::test_support::on_large_stack(|| {
        // A real-length digest, because the length is the point: inside OpenSSH's sentence a
        // 43-character fingerprint is what breaks across the wrap.
        let mut backend = askpass_backend(
            AskpassKind::HostKey,
            "The authenticity of host 'workbox (192.0.2.7)' can't be established.\n\
             ED25519 key fingerprint is SHA256:BjOtNAS/Ufwm/M92ccSyM40S6UxInjnigz9bv2mmza8.\n\
             This key is not known by any other names.\n\
             Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
        );
        type_text(&mut backend, "yes");
        let frame = rendered_lines(&mut backend);

        assert!(
            frame.contains("SHA256:BjOtNAS"),
            "the fingerprint is the thing being confirmed:\n{frame}"
        );
        assert!(frame.contains("yes"), "the answer is echoed:\n{frame}");
        // Inside OpenSSH's sentence the fingerprint wraps mid-string with a full stop attached,
        // which is the one shape you cannot check against one read out to you. It is repeated
        // whole on its own line; the sentence above still carries it in context.
        assert!(
            frame
                .lines()
                .any(|line| line.contains("SHA256:BjOtNAS/Ufwm/M92ccSyM40S6UxInjnigz9bv2mmza8")),
            "the fingerprint is repeated unbroken on one line:\n{frame}"
        );
        // The trailing question is the last thing a wrapped prompt renders, so it is the first
        // thing lost if the modal ever measures the text unwrapped again.
        assert!(
            frame.contains("Are you sure you want to continue connecting"),
            "the question itself survives wrapping:\n{frame}"
        );
    });
}

/// Two ssh processes can prompt at once. The second waits its turn instead of replacing the first,
/// whose helper is still holding a connection open for an answer.
#[test]
fn a_second_prompt_queues_behind_the_one_on_screen() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = askpass_backend(AskpassKind::Secret, "dev@first's password: ");
        backend
            .dispatch(prompt_msg(8, "ssh-2", "dev@second's password: "))
            .expect("dispatch second prompt");

        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("dev@first"), "first still shown:\n{frame}");
        assert!(!frame.contains("dev@second"), "second waits:\n{frame}");

        backend
            .dispatch(rozi::Msg::SubmitRemoteAskpass)
            .expect("answer the first");
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("dev@second"), "second follows:\n{frame}");

        // Answering the last prompt takes the modal down; nothing is left covering the workspace
        // once ssh has what it asked for.
        backend
            .dispatch(rozi::Msg::SubmitRemoteAskpass)
            .expect("answer the second");
        let frame = rendered_lines(&mut backend);
        assert!(!frame.contains("dev@second"), "modal dismissed:\n{frame}");
    });
}

/// A helper that gave up waiting takes its own prompt with it, and only its own: a queued prompt
/// belongs to a different ssh that is still waiting.
#[test]
fn an_expired_prompt_is_dropped_without_disturbing_the_queue() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = askpass_backend(AskpassKind::Secret, "dev@first's password: ");
        backend
            .dispatch(prompt_msg(8, "ssh-2", "dev@second's password: "))
            .expect("dispatch second prompt");
        backend
            .dispatch(rozi::Msg::RemoteAskpassExpired { id: 7 })
            .expect("first helper gives up");

        let frame = rendered_lines(&mut backend);
        assert!(
            frame.contains("dev@second"),
            "the waiting prompt takes over:\n{frame}"
        );
        assert!(
            !frame.contains("dev@first"),
            "expired one is gone:\n{frame}"
        );
    });
}

/// The prompt stacks on the picker that provoked it and fades it back, rather than replacing it:
/// the picker keeps its state and the user returns to exactly what they left.
#[test]
fn the_prompt_stacks_on_the_session_picker_and_leaves_it_mounted() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = picker_backend();
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("Search hosts"), "picker is up:\n{frame}");

        backend
            .dispatch(prompt_msg(7, "ssh-1", "dev@workbox's password: "))
            .expect("dispatch prompt");
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("dev@workbox"), "prompt is up:\n{frame}");
        // Both frames on one row: the picker is still drawn (and faded) behind the prompt rather
        // than unmounted, which is what keeps its query and highlight.
        assert!(
            frame.contains("\u{2502} \u{2502}"),
            "the picker's frame is still drawn behind it:\n{frame}"
        );
        assert!(
            backend.state().session_picker.is_some(),
            "and its state is untouched"
        );

        backend
            .dispatch(rozi::Msg::CancelRemoteAskpass)
            .expect("refuse the prompt");
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("Search hosts"), "picker returns:\n{frame}");
        assert!(!frame.contains("dev@workbox"), "prompt is gone:\n{frame}");
    });
}

/// One Esc has to mean "stop asking". `ssh` re-raises the same question three times whatever the
/// helper answers, and a probe runs several ssh invocations back to back, so a refusal that only
/// dismissed one dialog would leave the user pressing Esc at nine of them.
#[test]
fn refusing_one_prompt_silences_the_retries_behind_it() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = picker_backend();
        backend
            .dispatch(prompt_msg(7, "ssh-1", "dev@workbox's password: "))
            .expect("dispatch prompt");
        backend
            .dispatch(rozi::Msg::CancelRemoteAskpass)
            .expect("refuse");

        for id in 8..=9 {
            backend
                .dispatch(prompt_msg(id, "ssh-1", "dev@workbox's password: "))
                .expect("ssh asks again");
            let frame = rendered_lines(&mut backend);
            assert!(
                !frame.contains("dev@workbox"),
                "retry {id} must not reopen the dialog:\n{frame}"
            );
        }
    });
}

/// Refusing gives up on the connection that raised the prompt and on no other, so the picker stops
/// spinning on a host the user has just called off while the rest carry on.
#[test]
fn refusing_a_prompt_gives_up_on_that_host_only() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = picker_backend();
        // `update_level` throughout, not `dispatch`: opening a host starts a real SSH probe, and
        // `dispatch` keeps draining replies. Whenever that probe failed fast enough, its failure
        // ended the probe before the refusal could, and the test passed or failed on the race.
        // `update_level` never reads the reply, so only the refusal can end it.
        let mut prompts = Vec::new();
        for (id, name) in [(7, "workbox"), (8, "buildbox")] {
            let target = rozi::session::remote::RemoteTarget::Alias(name.to_string());
            backend
                .update_level(rozi::Msg::Host(rozi::msg::HostMsg::Open(target.clone())))
                .expect("open the host");
            let connection = backend.state().remote.connection(&target);
            let epoch = connection.expect("the host is connecting").epoch;
            let prompt = rozi::Msg::RemoteAskpassPrompt {
                id,
                session: format!("ssh-{name}"),
                attach_epoch: None,
                connect_epoch: Some(epoch),
                kind: AskpassKind::Secret,
                prompt: format!("dev@{name}'s password: "),
            };
            backend.update_level(prompt.clone()).expect("ask");
            prompts.push((target, prompt));
        }
        backend
            .update_level(rozi::Msg::CancelRemoteAskpass)
            .expect("refuse the first");

        let (refused, late) = &prompts[0];
        let (other, _) = &prompts[1];
        assert!(!backend.state().remote.is_connecting(refused));
        assert!(backend.state().remote.is_connecting(other));
        let shown = backend.state().askpass.as_ref().map(|open| open.current.id);
        assert_eq!(shown, Some(8), "the other host's question comes up");

        // The refused host's next ssh belongs to a connection that is over.
        backend.update_level(late.clone()).expect("ask late");
        assert!(backend.state().askpass.as_ref().unwrap().queued.is_empty());

        // Stopping a connection takes the question it is waiting on along.
        backend
            .update_level(rozi::Msg::CloseSessionPicker)
            .expect("Esc on the connecting host");
        assert!(!backend.state().remote.is_connecting(other));
        assert!(backend.state().askpass.is_none());
        assert!(backend.state().show_session_picker);
    });
}

/// `ssh` re-asks in silence after a wrong password, so the modal has to say why it came back —
/// otherwise it reads as a submit that did nothing.
#[test]
fn a_rejected_password_says_so_when_ssh_asks_again() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = picker_backend();
        backend
            .dispatch(prompt_msg(7, "ssh-1", "dev@workbox's password: "))
            .expect("dispatch prompt");
        backend
            .dispatch(rozi::Msg::SubmitRemoteAskpass)
            .expect("answer it");
        backend
            .dispatch(prompt_msg(8, "ssh-1", "dev@workbox's password: "))
            .expect("ssh asks again");

        let frame = rendered_lines(&mut backend);
        assert!(
            frame.contains("dev@workbox"),
            "the dialog is back:\n{frame}"
        );
        assert!(
            frame.contains("Rejected"),
            "and it says the answer was refused:\n{frame}"
        );
    });
}

/// The picker behind the prompt has to recede, not just sit there competing with it. Measured on
/// the picker's own frame rather than the text grid, because fading is a colour change and a
/// colourless capture cannot see it.
#[test]
fn the_prompt_fades_the_picker_behind_it() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = picker_backend();
        backend.render();
        // A cell on the picker's left border, outside where the narrower prompt is drawn.
        let (x, y) = (18, 7);
        let lit = backend.capture_frame().cell(x, y).fg;

        backend
            .dispatch(prompt_msg(7, "ssh-1", "dev@workbox's password: "))
            .expect("dispatch prompt");
        backend.render();
        let faded = backend.capture_frame().cell(x, y).fg;

        assert_ne!(
            lit, faded,
            "the picker's frame is repainted, not left as it was"
        );
        assert!(
            channel_sum(faded) < channel_sum(lit),
            "and repainted darker: {lit:?} -> {faded:?}"
        );
    });
}

fn channel_sum(color: tui_lipan::Color) -> u32 {
    let (r, g, b) = color
        .to_rgb()
        .expect("a captured cell reports a concrete color");
    u32::from(r) + u32::from(g) + u32::from(b)
}

#[test]
fn remote_install_names_what_it_would_write_and_offers_the_two_answers() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = askpass_backend(
            INSTALL,
            "Host: dev@workbox\nDestination: ~/.local/share/rozi/remote/0.0.17/rozi\nVersion: 0.0.17",
        );
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("Install rozi on remote"), "{frame}");
        assert!(frame.contains("dev@workbox"), "{frame}");
        assert!(
            frame.contains("~/.local/share/rozi/remote/0.0.17/rozi"),
            "{frame}"
        );
        // The buttons name the action rather than agreeing with an unstated question: nothing on
        // screen asks "install?", so a bare `Yes` would answer nothing.
        assert!(frame.contains("Install"), "{frame}");
        assert!(frame.contains("Cancel"), "{frame}");

        // The facts are rows, not one grey paragraph: the host — what the user is deciding about —
        // stands out from the labels beside it.
        let (label_x, label_y) = label_cell(&mut backend, "Host");
        let (host_x, host_y) = label_cell(&mut backend, "dev@workbox");
        let (path_x, path_y) = label_cell(&mut backend, "~/.local/share/rozi/remote/0.0.17/rozi");
        assert_eq!(label_y, host_y, "label and value share a row");
        let cells = backend.capture_frame();
        let label = cells.cell(label_x, label_y).fg;
        let host = cells.cell(host_x, host_y).fg;
        let path = cells.cell(path_x, path_y).fg;
        assert_ne!(label, host, "the host is not drawn in the label's colour");
        assert_ne!(label, path, "a value is not drawn in the label's colour");
        assert_ne!(host, path, "the host is the accented value");
        assert!(!rendered_lines(&mut backend).contains("Host:"));

        backend.dispatch(rozi::Msg::CancelRemoteAskpass).unwrap();
        assert!(backend.state().askpass.is_none());
    });
}

/// After `Install`, the copy can take a while; the host row says what is happening meanwhile.
#[test]
fn an_accepted_install_shows_the_host_as_installing() {
    rozi::test_support::on_large_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.state_mut().config.animations.picker =
            rozi::layout::anim::PickerAnimationStyle::Off;
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 30,
        });
        backend
            .state_mut()
            .config
            .remote
            .hosts
            .insert("workbox".into(), rozi::config::RemoteHostConfig::default());
        backend
            .dispatch(rozi::Msg::Host(rozi::msg::HostMsg::Browse))
            .expect("open the hosts tab");
        let target = rozi::session::remote::RemoteTarget::Alias("workbox".into());
        backend
            .dispatch(rozi::Msg::RemoteInstallProgress {
                target: target.clone(),
                installing: true,
            })
            .unwrap();
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("Installing…"), "{frame}");
        backend
            .dispatch(rozi::Msg::RemoteInstallProgress {
                target,
                installing: false,
            })
            .unwrap();
        let frame = rendered_lines(&mut backend);
        assert!(!frame.contains("Installing…"), "{frame}");
    });
}

/// A permission question has two answers and no field. Both of them are answers: refusing tells
/// the ssh that asked, which is not the same as calling the connection off.
#[test]
fn a_permission_prompt_is_answered_by_choosing_and_no_is_still_an_answer() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = askpass_backend(
            AskpassKind::Confirm,
            "Allow use of key /home/dev/.ssh/id_ed25519?\n\
             Key fingerprint SHA256:BjOtNAS/Ufwm/M92ccSyM40S6UxInjnigz9bv2mmza8.",
        );
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("SSH confirmation"), "{frame}");
        assert!(frame.contains("Allow use of key"), "{frame}");
        assert!(frame.contains("Yes") && frame.contains("No"), "{frame}");
        // No field: nothing typed can reach the answer.
        assert!(!frame.contains("Password or passphrase"), "{frame}");

        backend
            .dispatch(rozi::Msg::AnswerRemoteAskpass(false))
            .unwrap();
        assert!(backend.state().askpass.is_none());
        assert!(
            !backend.state().askpass_history.refuses("ssh-1"),
            "a refusal answers this question; only Esc gives up on the connection"
        );
    });
}

/// Where a label starts, in grid cells. Byte offsets are not columns once the modal's own border
/// glyphs are in the line.
fn label_cell(backend: &mut TestBackend<AppRoot>, label: &str) -> (u16, u16) {
    backend.render();
    let lines = backend.capture_frame().to_fixed_grid_lines();
    for (y, line) in lines.iter().enumerate() {
        if let Some(offset) = line.find(label) {
            return (line[..offset].chars().count() as u16, y as u16);
        }
    }
    panic!("`{label}` is not on screen:\n{}", lines.join("\n"));
}

/// Focus is the selection in an answer row, so what the arrows move is what `Enter` commits.
#[test]
fn the_answer_row_opens_on_the_affirmative_and_the_arrows_walk_it() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = askpass_backend(AskpassKind::Confirm, "Allow use of key?");
        backend.render();
        assert!(
            backend
                .focused_key()
                .is_some_and(|key| key.as_ref() == "rozi-dialog-answer-1"),
            "the dialog opens on the answer the user came for"
        );
        // Which answer `Enter` commits is legible without reading a word of it. A grid of
        // characters cannot see that, so this measures the fill.
        let (yes_x, yes_y) = label_cell(&mut backend, "Yes");
        let (no_x, no_y) = label_cell(&mut backend, "No");
        let filled = backend.capture_frame().cell(yes_x, yes_y).bg;
        let plain = backend.capture_frame().cell(no_x, no_y).bg;
        assert_ne!(
            filled, plain,
            "the focused chip carries a fill the unfocused one does not: {filled:?} / {plain:?}"
        );
        backend
            .send_key(KeyEvent::new(KeyCode::Left, KeyMods::NONE))
            .expect("walk the answer row");
        backend.render();
        assert!(
            backend
                .focused_key()
                .is_some_and(|key| key.as_ref() == "rozi-dialog-answer-0"),
            "Left moves onto the refusal"
        );
    });
}

#[test]
fn remote_install_policy_and_abandoned_probes_do_not_open_a_modal() {
    rozi::test_support::on_large_stack(|| {
        for policy in [
            rozi::config::RemoteInstallPolicy::Always,
            rozi::config::RemoteInstallPolicy::Never,
        ] {
            let mut backend = picker_backend();
            backend.state_mut().config.remote.install = policy;
            backend
                .dispatch(rozi::Msg::RemoteAskpassPrompt {
                    id: 100,
                    session: "install-policy".into(),
                    attach_epoch: None,
                    connect_epoch: None,
                    kind: INSTALL,
                    prompt: "Host: workbox".into(),
                })
                .unwrap();
            assert!(backend.state().askpass.is_none());
        }
        let mut backend = picker_backend();
        backend
            .dispatch(rozi::Msg::RemoteAskpassPrompt {
                id: 101,
                session: "abandoned-install".into(),
                attach_epoch: None,
                connect_epoch: None,
                kind: AskpassKind::Install {
                    probe_epoch: Some(u64::MAX),
                    plan: InstallPlan { downloads: true },
                },
                prompt: "Host: abandoned".into(),
            })
            .unwrap();
        assert!(backend.state().askpass.is_none());
    });
}

/// Row of the first line containing `needle`.
fn row_of(frame: &str, needle: &str) -> usize {
    frame
        .lines()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("`{needle}` is on screen:\n{frame}"))
}

/// Raised over Sessions, the install offer is a card stacked on that list and drops one row
/// below its top, the way every stacked card does. Over the panes it is centred like any dialog.
#[test]
fn an_ssh_prompt_over_a_dialog_sits_one_row_below_its_top() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = picker_backend();
        let parent_top = row_of(&rendered_lines(&mut backend), "Sessions");
        backend
            .dispatch(rozi::Msg::RemoteAskpassPrompt {
                id: 9,
                session: "ssh-1".into(),
                attach_epoch: None,
                connect_epoch: None,
                kind: INSTALL,
                prompt: "Host: dev@workbox".into(),
            })
            .expect("dispatch install offer");
        let frame = rendered_lines(&mut backend);
        assert_eq!(
            row_of(&frame, "Install rozi on remote"),
            parent_top + 1,
            "{frame}"
        );

        let mut alone = askpass_backend(INSTALL, "Host: dev@workbox");
        let frame = rendered_lines(&mut alone);
        assert_eq!(
            row_of(&frame, "Install rozi on remote"),
            parent_top,
            "with nothing beneath it the prompt keeps the ordinary dialog position:\n{frame}"
        );
    });
}

/// The offer follows a connection the user was waiting for, so it opens on the answer that changes
/// nothing, and has one more answer than the other questions.
#[test]
fn the_key_login_offer_changes_nothing_unless_a_key_is_chosen() {
    rozi::test_support::on_large_stack(|| {
        let facts = "Host: dev@workbox\nKey: ~/.ssh/id_ed25519 (new, without a passphrase)\n\
                     Added to: ~/.ssh/authorized_keys on the host";
        let mut backend = askpass_backend(KEY_LOGIN, facts);
        let frame = rendered_lines(&mut backend);
        for shown in [
            "Use an SSH key next time?",
            "dev@workbox",
            "~/.ssh/id_ed25519 (new, without a passphrase)",
            "~/.ssh/authorized_keys on the host",
            "Never",
            "Not now",
            "Use key",
        ] {
            assert!(frame.contains(shown), "{shown}: {frame}");
        }
        let focused = |backend: &TestBackend<AppRoot>| {
            backend
                .focused_key()
                .and_then(|key| key.as_ref().rsplit('-').next()?.parse::<usize>().ok())
        };
        assert_eq!(focused(&backend), Some(1), "opens on Not now");
        for (code, expected) in [
            (KeyCode::Right, 2),
            (KeyCode::Right, 0),
            (KeyCode::Char('h'), 2),
            (KeyCode::Char('l'), 0),
            (KeyCode::Tab, 1),
        ] {
            backend
                .send_key(KeyEvent::new(code, KeyMods::NONE))
                .unwrap();
            backend.render();
            assert_eq!(focused(&backend), Some(expected));
        }
        backend
            .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
            .unwrap();
        assert!(backend.state().askpass.is_none());

        // "Never" belongs to this question alone.
        let mut other = askpass_backend(AskpassKind::Confirm, "Allow use of key?");
        other.dispatch(rozi::Msg::NeverOfferKeyLogin).unwrap();
        assert!(other.state().askpass.is_some());
    });
}

const OFFER: &str = "Host: dev@workbox\nKey: ~/.ssh/id_ed25519 (new, without a passphrase)\n\
                     Added to: ~/.ssh/authorized_keys on the host";

/// Sessions with the offer over it, answered with **Use key**.
fn accepted_offer() -> TestBackend<AppRoot> {
    let mut backend = picker_backend();
    raise(&mut backend, 7, "offer", KEY_LOGIN, OFFER);
    backend
        .send_key(KeyEvent::new(KeyCode::Right, KeyMods::NONE))
        .unwrap();
    backend.render();
    backend
        .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
        .unwrap();
    backend
}

fn raise(
    backend: &mut TestBackend<AppRoot>,
    id: u64,
    session: &str,
    kind: AskpassKind,
    prompt: &str,
) {
    backend
        .dispatch(rozi::Msg::RemoteAskpassPrompt {
            id,
            session: session.into(),
            attach_epoch: None,
            connect_epoch: None,
            kind,
            prompt: prompt.into(),
        })
        .unwrap();
    backend.render();
}

fn finish(backend: &mut TestBackend<AppRoot>, outcome: KeyLoginOutcome) {
    backend
        .dispatch(rozi::Msg::Host(HostMsg::KeyLogin {
            session: "offer".into(),
            target: RemoteTarget::Alias("workbox".into()),
            outcome,
        }))
        .unwrap();
}

fn line_with<'a>(frame: &'a str, needle: &str) -> &'a str {
    frame
        .lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("`{needle}` is on screen:\n{frame}"))
}

#[test]
fn an_accepted_key_login_shows_each_step_and_closes_itself_once_it_works() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = accepted_offer();
        assert!(backend.state().askpass.is_none());
        let frame = rendered_lines(&mut backend);
        let top = row_of(&frame, "Setting up key login");
        assert!(line_with(&frame, "Create the key").contains("Creating…"));
        assert!(line_with(&frame, "Add it to the host").contains('○'));

        backend
            .dispatch(rozi::Msg::Host(HostMsg::TaskAdvanced {
                session: "offer".into(),
                step: 2,
            }))
            .unwrap();
        let frame = rendered_lines(&mut backend);
        assert!(line_with(&frame, "Add it to the host").contains("Done"));
        assert!(line_with(&frame, "Log in with it").contains("Checking…"));
        let answer = row_of(&frame, "Run in background");

        // A timer that fires early closes nothing.
        backend
            .dispatch(rozi::Msg::Host(HostMsg::TaskSettled {
                session: "offer".into(),
            }))
            .unwrap();
        assert!(backend.state().task_card.is_some(), "nothing settled yet");

        finish(&mut backend, KeyLoginOutcome::Works);
        let frame = rendered_lines(&mut backend);
        assert_eq!(row_of(&frame, "Key login works"), top, "{frame}");
        assert!(line_with(&frame, "Log in with it").contains("Done"));
        assert!(frame.contains("dev@workbox now logs you in"), "{frame}");
        assert_eq!(row_of(&frame, "Close"), answer, "the answer stays put");

        backend
            .dispatch(rozi::Msg::Host(HostMsg::TaskSettled {
                session: "offer".into(),
            }))
            .unwrap();
        assert!(backend.state().task_card.is_none());
        backend.render();
        type_text(&mut backend, "box");
        let frame = rendered_lines(&mut backend);
        assert!(line_with(&frame, "box").contains("box"), "{frame}");
        assert!(
            !frame.contains("Search sessions and hosts"),
            "typing reaches Sessions again:\n{frame}"
        );
    });
}

#[test]
fn a_key_login_that_stopped_stays_until_it_is_closed() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = accepted_offer();
        backend
            .dispatch(rozi::Msg::Host(HostMsg::TaskAdvanced {
                session: "offer".into(),
                step: 1,
            }))
            .unwrap();
        finish(
            &mut backend,
            KeyLoginOutcome::Failed("No space left on device".into()),
        );
        backend
            .dispatch(rozi::Msg::Host(HostMsg::TaskSettled {
                session: "offer".into(),
            }))
            .unwrap();
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("Could not set up key login"), "{frame}");
        assert!(line_with(&frame, "Create the key").contains("Done"));
        assert!(line_with(&frame, "Add it to the host").contains("Failed"));
        assert!(line_with(&frame, "Log in with it").contains('○'));
        assert!(frame.contains("No space left on device"), "{frame}");
        backend
            .send_key(KeyEvent::new(KeyCode::Esc, KeyMods::NONE))
            .unwrap();
        assert!(backend.state().task_card.is_none());
    });
}

/// Whoever put the card away, or is busy with another prompt, still hears how it ended.
#[test]
fn a_key_login_out_of_sight_ends_in_a_toast() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = accepted_offer();
        backend.render();
        backend
            .send_key(KeyEvent::new(KeyCode::Enter, KeyMods::NONE))
            .unwrap();
        assert!(backend.state().task_card.is_none(), "put away");
        finish(&mut backend, KeyLoginOutcome::Works);
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("now logs you in"), "{frame}");

        // An SSH prompt takes the card's place, and gives it back while the work goes on.
        let mut backend = accepted_offer();
        raise(&mut backend, 8, "other", AskpassKind::Confirm, "Allow it?");
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("Allow it?"), "{frame}");
        assert!(!frame.contains("Setting up key login"), "{frame}");
        backend
            .dispatch(rozi::Msg::AnswerRemoteAskpass(true))
            .unwrap();
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("Setting up key login"), "{frame}");
        assert!(
            backend
                .focused_key()
                .is_some_and(|key| key.as_ref().ends_with("-0")),
            "the card has focus again"
        );

        raise(&mut backend, 9, "third", AskpassKind::Confirm, "Again?");
        finish(&mut backend, KeyLoginOutcome::Refused);
        let frame = rendered_lines(&mut backend);
        assert!(frame.contains("Again?"), "{frame}");
        assert!(frame.contains("still asks for a password"), "{frame}");
        backend
            .dispatch(rozi::Msg::AnswerRemoteAskpass(true))
            .unwrap();
        assert!(backend.state().task_card.is_none());
    });
}

const INSTALL_QUESTION: &str =
    "Host: dev@workbox\nDestination: ~/.local/share/rozi/remote/0.0.17/rozi\nVersion: 0.0.17";

fn installed(
    backend: &mut TestBackend<AppRoot>,
    connect_epoch: Option<u64>,
    result: Result<(), String>,
) {
    backend
        .dispatch(rozi::Msg::Host(HostMsg::Installed {
            session: "install".into(),
            target: RemoteTarget::Alias("workbox".into()),
            connect_epoch,
            result,
        }))
        .unwrap();
}

#[test]
fn an_accepted_install_shows_its_progress_until_the_waiting_attach_takes_over() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = picker_backend();
        raise(&mut backend, 7, "install", INSTALL, INSTALL_QUESTION);
        let question = rendered_lines(&mut backend);
        backend
            .dispatch(rozi::Msg::AnswerRemoteAskpass(true))
            .unwrap();
        let frame = rendered_lines(&mut backend);
        assert_eq!(
            row_of(&frame, "Installing rozi"),
            row_of(&question, "Install rozi on remote"),
            "the dialog changes where it is:\n{frame}"
        );
        assert!(line_with(&frame, "Download").contains("Downloading…"));

        // What is reported for another question changes nothing here.
        for (session, step) in [("other", 2), ("install", 1)] {
            backend
                .dispatch(rozi::Msg::Host(HostMsg::TaskAdvanced {
                    session: session.into(),
                    step,
                }))
                .unwrap();
        }
        backend
            .dispatch(rozi::Msg::Host(HostMsg::TaskProgressed {
                session: "install".into(),
                done: 5 * 1024 * 1024,
                total: 10 * 1024 * 1024,
            }))
            .unwrap();
        let frame = rendered_lines(&mut backend);
        assert!(line_with(&frame, "Download").contains("Done"), "{frame}");
        assert!(line_with(&frame, "Copy").contains("50%"), "{frame}");
        assert!(line_with(&frame, "Copy").contains("5.0 MB"), "{frame}");

        // The next step starts without the last one's bytes.
        backend
            .dispatch(rozi::Msg::Host(HostMsg::TaskAdvanced {
                session: "install".into(),
                step: 2,
            }))
            .unwrap();
        let frame = rendered_lines(&mut backend);
        assert!(line_with(&frame, "Check that it runs").contains("Checking…"));
        assert!(!frame.contains("5.0 MB"), "{frame}");

        installed(&mut backend, None, Ok(()));
        assert!(backend.state().task_card.is_none());
    });
}

/// An offer raised as the card says it worked would cover that, so it waits for its turn.
#[test]
fn the_key_login_offer_waits_for_the_install_card_to_close() {
    rozi::test_support::on_large_stack(|| {
        let mut backend = picker_backend();
        raise(&mut backend, 7, "install", INSTALL, INSTALL_QUESTION);
        backend
            .dispatch(rozi::Msg::AnswerRemoteAskpass(true))
            .unwrap();
        raise(&mut backend, 8, "offer", KEY_LOGIN, OFFER);
        raise(&mut backend, 9, "gone", KEY_LOGIN, OFFER);
        assert!(backend.state().askpass.is_none(), "both wait");
        backend
            .dispatch(rozi::Msg::RemoteAskpassExpired { id: 9 })
            .unwrap();

        backend
            .dispatch(rozi::Msg::Host(HostMsg::TaskClose))
            .unwrap();
        let askpass = backend.state().askpass.as_ref().expect("the offer is up");
        assert_eq!(askpass.current.id, 8);
        assert!(askpass.queued.is_empty(), "nobody waits for the other");
    });
}
