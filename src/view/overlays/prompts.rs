use super::common::HINT_PAD_X;
use super::*;

pub(super) use crate::view::{receding_backdrop, receding_tint};

/// Footer hints shared by the prompt overlays (rename pane/workspace/session, save
/// profile) so they read like the command palette instead of a bare dialog.
///
/// A prompt raised from a picker returns to it on Esc, but that goes unsaid: "back esc" is the one
/// thing every dialog does, so spelling it out only crowds the hints that carry information.
/// `submit` names the commit keys, one pill each, so a prompt with two distinct commits (capture
/// with or without naming the session) spells out what each one does instead of a bare `submit`.
/// The `enter` pill clicks through to `submit_msg`, the message plain Enter sends; any other commit
/// key stays a plain hint because the field alone knows what it sends.
fn prompt_hints(ctx: &Context<AppRoot>, submit: &[(&str, &str)], submit_msg: &Msg) -> Element {
    let theme = &ctx.state.theme;
    let mut row = hint_row().padding((0, HINT_PAD_X));
    for (label, key) in submit {
        row = row.child(if *key == "enter" {
            hint_button(ctx, label, key, submit_msg.clone())
        } else {
            hint_pill(theme, label, key)
        });
    }
    row.into()
}

/// What a prompt has to say about itself, and how loudly.
///
/// The two differ only in whether the modal's own border and title change colour, and that is the
/// whole distinction: the error accent is rozi's "this destroys something, or something is already
/// lost" signal — an armed prompt here, the Session lost overlay elsewhere. Spending it on news the
/// user merely needs to read would make every rejected password look like a warning about to close
/// their sessions.
#[derive(Clone, Copy)]
pub(super) enum PromptCaption<'a> {
    /// Something is about to be destroyed or overwritten and a second Enter will do it. Recolors
    /// the modal to the error accent so the whole dialog reads as armed.
    Armed(&'a str),
    /// Something the user needs to know before answering — a rejected password, a name that will
    /// not do. Stated in the warning colour; the chrome stays as it was.
    Note(&'a str),
}

impl<'a> PromptCaption<'a> {
    pub(super) fn text(self) -> &'a str {
        match self {
            Self::Armed(text) | Self::Note(text) => text,
        }
    }

    pub(super) fn live(self) -> tui_lipan::automation::SemanticLive {
        use tui_lipan::automation::SemanticLive;
        match self {
            Self::Armed(_) => SemanticLive::Assertive,
            Self::Note(_) => SemanticLive::Polite,
        }
    }

    pub(super) fn arms_chrome(self) -> bool {
        matches!(self, Self::Armed(_))
    }
}

/// The question above the answer, wrapped, for one too long to be a title.
///
/// Flex, not intrinsic: an intrinsically-sized child is measured unwrapped, so a multi-line ssh
/// prompt would be given three rows and render five — silently clipping the question it ends with.
pub(super) fn prompt_detail_row(theme: &Theme, detail: &str) -> Element {
    HStack::new()
        .height(Length::Auto)
        .padding((0, 1, 1, 1))
        .child(
            Text::new(detail)
                .overflow(Overflow::Wrap)
                .width(Length::Flex(1))
                .style(fg_only(&theme.muted)),
        )
        .into()
}

/// One string out of the question, repeated on a line of its own directly above the answer: the
/// value being compared, where it can be read straight across instead of around a wrap.
pub(super) fn prompt_highlight_row(theme: &Theme, highlight: &str) -> Element {
    HStack::new()
        .height(Length::Auto)
        .padding((0, 1, 1, 1))
        .child(
            Text::new(highlight)
                .overflow(Overflow::Wrap)
                .width(Length::Flex(1))
                .style(fg_only(&theme.accent).bold()),
        )
        .into()
}

/// The colour a caption speaks in, and recolours the chrome to when it is armed.
pub(super) fn prompt_caption_accent(theme: &Theme, caption: PromptCaption<'_>) -> Color {
    if caption.arms_chrome() {
        theme.status.error
    } else {
        theme.status.warning
    }
}

/// What one single-input prompt differs by. Grouped so [`prompt_overlay`] keeps a readable
/// signature as prompts grow options: the messages stay positional, the appearance does not.
struct PromptDocument {
    key: &'static str,
    max_height: u16,
    scroll_offset: usize,
    on_scroll: Callback<ScrollEvent>,
    scroll_up: Msg,
    scroll_down: Msg,
}

pub(super) struct PromptChrome<'a> {
    title: &'a str,
    placeholder: &'a str,
    /// Wrapped text between the title and the field, for a question too long to be a title.
    detail: Option<&'a str>,
    /// One string out of [`Self::detail`] repeated on a line of its own, directly above the field.
    /// For a value that has to be compared exactly and is unreadable broken across a wrap — a
    /// host-key fingerprint. Additive: the detail above still carries it in context.
    highlight: Option<&'a str>,
    /// Glyph standing in for every typed character. `Some` for anything the user would not want
    /// on screen — or in a capture.
    mask: Option<char>,
    /// An inline caption above the hints, so what the modal has to say reads off the modal itself
    /// rather than a separate toast. See [`PromptCaption`] for what each kind costs the chrome.
    caption: Option<PromptCaption<'a>>,
    /// Render the caption as a selectable, scrollable document capped at this many rows. Ordinary
    /// one-line prompt feedback stays as text; detailed failures opt in.
    caption_document: Option<PromptDocument>,
    submit_hints: &'a [(&'a str, &'a str)],
    /// Fade whatever is already on screen behind this prompt, so whatever it lands on recedes
    /// instead of competing with it. The modal's own backdrop does the work, so it covers a dialog's
    /// border and title too, not just the body. A stacked prompt (see `parent_reserve_percent`)
    /// always fades through [`crate::view::stack_modal`]; set this for one over the workspace.
    dim_behind: bool,
    /// When this prompt stacks on a list overlay, pin it one row below that overlay's top.
    parent_reserve_percent: Option<u16>,
    /// How many cards stack between that list overlay and this prompt, counting the prompt: one
    /// row lower each. 1 unless the prompt is raised over a picker that is itself stacked.
    layers: u16,
}

impl<'a> PromptChrome<'a> {
    pub(super) fn new(
        title: &'a str,
        placeholder: &'a str,
        submit_hints: &'a [(&'a str, &'a str)],
    ) -> Self {
        Self {
            title,
            placeholder,
            detail: None,
            highlight: None,
            mask: None,
            caption: None,
            caption_document: None,
            submit_hints,
            dim_behind: false,
            parent_reserve_percent: None,
            layers: 1,
        }
    }

    pub(super) fn detail(mut self, detail: &'a str) -> Self {
        self.detail = Some(detail);
        self
    }

    pub(super) fn mask(mut self, glyph: char) -> Self {
        self.mask = Some(glyph);
        self
    }

    pub(super) fn caption(mut self, caption: Option<PromptCaption<'a>>) -> Self {
        self.caption = caption;
        self
    }

    /// For a prompt raised over a picker that stays open beneath it, `layers` cards above the
    /// bottom one (see [`Self::layers`]): everything below recedes once more and the prompt pins
    /// one row below the top picker's top.
    pub(super) fn over_picker(mut self, layers: u16) -> Self {
        self.dim_behind = true;
        self.parent_reserve_percent = Some(ACTION_PALETTE_MAX_HEIGHT_PERCENT);
        self.layers = layers;
        self
    }
}

fn prompt_input(theme: &Theme, input_state: &TextInput) -> Input {
    Input::bound(input_state)
        .style(theme.primary.patch(Style::new().bg(theme.surface.element)))
        .focus_style(
            Style::new()
                .bg(theme.surface.element)
                .patch(input_focus_style(theme)),
        )
        .selection_style(theme.text_selection)
        .width(Length::Flex(1))
        .border(false)
}

/// Shared chrome for the single-input prompt overlays so they all read like the command palette:
/// palette placement/border, no inner input border, a leading gap, and a submit hint footer.
/// Callers supply only what differs (see [`PromptChrome`], plus the bound state, focus key, and
/// messages).
pub(super) fn prompt_overlay(
    ctx: &Context<AppRoot>,
    chrome: PromptChrome<'_>,
    input_state: &TextInput,
    input_key: &'static str,
    on_change: impl Fn(InputEvent) -> Msg + 'static,
    close: Msg,
    submit: Msg,
) -> Element {
    let PromptChrome {
        title,
        placeholder,
        detail,
        highlight,
        mask,
        caption,
        caption_document,
        submit_hints,
        dim_behind,
        parent_reserve_percent,
        layers,
    } = chrome;
    let theme = &ctx.state.theme;
    let scroll_up = caption_document
        .as_ref()
        .map(|document| document.scroll_up.clone());
    let scroll_down = caption_document
        .as_ref()
        .map(|document| document.scroll_down.clone());
    let close_on_key = close.clone();
    let submit_on_click = submit.clone();
    let input = prompt_input(theme, input_state)
        .placeholder(placeholder)
        .mask(mask)
        .padding((0, 1))
        .on_change(ctx.link().callback(on_change))
        .on_key(ctx.link().key_handler(move |key| {
            if key.is(KeyCode::Esc) {
                Some(close_on_key.clone())
            } else if key.code == KeyCode::Up
                && let Some(scroll) = scroll_up.as_ref()
            {
                Some(scroll.clone())
            } else if key.code == KeyCode::Down
                && let Some(scroll) = scroll_down.as_ref()
            {
                Some(scroll.clone())
            } else if key.code == KeyCode::Enter
                && !key.mods.ctrl
                && !key.mods.alt
                && !key.mods.super_key
            {
                Some(submit.clone())
            } else {
                None
            }
        }));

    let mut body = VStack::new().height(Length::Auto).padding((1, 0, 0, 0));
    if let Some(detail) = detail {
        body = body.child(prompt_detail_row(theme, detail));
    }
    if let Some(highlight) = highlight {
        body = body.child(prompt_highlight_row(theme, highlight));
    }
    // Underlines the field itself, so it stays with the input when a caption follows, and takes the
    // caption's colour so the message reads as being about this field.
    let underline = Element::from(Divider::horizontal().ch('⎺').join_frame(false).style(
        match caption {
            Some(caption) => Style::new().fg(prompt_caption_accent(theme, caption)),
            None => fg_only(&theme.border),
        },
    ))
    .semantic_hidden();
    body = body.child(crate::view::scripted(input, input_key)).child(
        HStack::new()
            .height(Length::Auto)
            .padding((0, HINT_PAD_X))
            .child(underline),
    );
    if let Some(caption) = caption {
        let accent = prompt_caption_accent(theme, caption);
        let caption_content: Element = match caption_document {
            Some(document) => DocumentView::new(caption.text())
                .wrap(true)
                .line_numbers(false)
                .border(false)
                .height(Length::Auto)
                .padding((0, 0, 0, 0))
                .scroll_offset(document.scroll_offset)
                .scrollbar(true)
                .scrollbar_config(modal_scrollbar_config(theme))
                .focusable(false)
                .tab_stop(false)
                .style(Style::new().fg(accent).italic())
                .focus_content_style(Style::new().fg(accent).italic())
                .selection_style(theme.text_selection)
                .on_scroll(document.on_scroll)
                .key(document.key)
                .max_height(Length::Px(document.max_height)),
            None => Text::new(caption.text())
                .overflow(Overflow::Wrap)
                .width(Length::Flex(1))
                .style(Style::new().fg(accent).italic())
                .into(),
        };
        body = body.child(
            HStack::new()
                .height(Length::Auto)
                .padding((0, 1, 1, 1))
                .child(
                    caption_content
                        .semantic_name(caption.text().to_owned())
                        .semantic_live(caption.live()),
                ),
        );
    }
    body = body.child(prompt_hints(ctx, submit_hints, &submit_on_click));

    let mut modal = match parent_reserve_percent {
        Some(parent) => {
            crate::view::stack_modal(ctx, action_palette_modal(ctx, title), parent, layers)
        }
        None => action_palette_modal(ctx, title),
    }
    .on_close(ctx.link().callback(move |_| close.clone()))
    .child(body);
    if dim_behind {
        // The same recession the workspace makes for any dialog, applied by the overlay stack, so
        // every layer already on screen fades together rather than one panel at a time.
        modal = modal.backdrop_style(receding_backdrop(ctx));
    }
    if caption.is_some_and(PromptCaption::arms_chrome) {
        // Recolor the shared modal chrome so the whole dialog reads as "armed", matching the
        // inline caption.
        modal = crate::view::error_modal_chrome(theme, modal);
    }
    modal.key(format!("rozi-prompts-{title}"))
}

pub(crate) fn extension_install_prompt_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(prompt) = ctx
        .state
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.install_prompt.as_ref())
    else {
        return Text::new("").into();
    };
    let caption = Some(PromptCaption::Note(prompt.error.as_deref().unwrap_or(
        "An extension runs as you, with no sandbox. Install only a source you have reviewed.",
    )));
    let caption_document = prompt.error.as_ref().map(|_| PromptDocument {
        key: extension_install_error_key(),
        max_height: 6,
        scroll_offset: prompt.error_scroll_offset,
        on_scroll: ctx
            .link()
            .callback(|event: ScrollEvent| Msg::ExtensionsInstallErrorScrolled {
                offset: event.offset,
                max_offset: event.metrics.max_offset,
            }),
        scroll_up: Msg::ExtensionsInstallErrorScrollBy(-1),
        scroll_down: Msg::ExtensionsInstallErrorScrollBy(1),
    });
    prompt_overlay(
        ctx,
        PromptChrome {
            caption,
            caption_document,
            ..PromptChrome::new(
                "Install extension",
                "Local path or Git HTTPS/SSH URL",
                &[("install", "enter")],
            )
            .over_picker(1)
        },
        &prompt.input,
        extension_install_input_key(),
        Msg::ExtensionsInstallSourceChanged,
        Msg::ExtensionsCloseInstall,
        Msg::ExtensionsSubmitInstall,
    )
}

pub(crate) fn rename_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(rename) = ctx.state.rename.as_ref() else {
        return Text::new("").into();
    };
    prompt_overlay(
        ctx,
        PromptChrome::new(
            "Rename pane",
            "Pane name, empty clears custom title",
            &[("submit", "enter")],
        ),
        &rename.input,
        rename_input_key(),
        Msg::RenamePaneChanged,
        Msg::CloseRenamePane,
        Msg::SubmitRenamePane,
    )
}

pub(crate) fn launcher_overlay(
    ctx: &Context<AppRoot>,
    editor: &crate::state::LauncherEditor,
) -> Element {
    use crate::ops::context_menu::{ContextMenuMsg, agents::EDITOR_KEY};
    use crate::state::LauncherField;
    match &editor.field {
        LauncherField::Arguments { id, .. } => prompt_overlay(
            ctx,
            PromptChrome::new(
                &format!("Launch arguments · {id}"),
                "No extra arguments",
                &[("save", "enter")],
            )
            .detail("Quote values with spaces. Clear to reset in your local config.")
            .caption(editor.error.as_deref().map(PromptCaption::Note)),
            &editor.input,
            EDITOR_KEY,
            |event| Msg::ContextMenu(ContextMenuMsg::LauncherChanged(event)),
            Msg::ContextMenu(ContextMenuMsg::LauncherCancel),
            Msg::ContextMenu(ContextMenuMsg::LauncherSave),
        ),
        LauncherField::Custom {
            name,
            name_error,
            original,
        } => {
            use crate::ops::context_menu::agents::{COMMAND_KEY, NAME_KEY};
            use tui_lipan::{Field, Form};
            let title = if original.is_some() {
                "Edit launcher"
            } else {
                "New launcher"
            };
            let theme = &ctx.state.theme;
            // Keep both fields and their errors visible inside the palette height cap.
            let rows = ctx.viewport().h * ACTION_PALETTE_MAX_HEIGHT_PERCENT / 100;
            let field = |key: &'static str,
                         label: &'static str,
                         placeholder: &'static str,
                         value: &TextInput,
                         error: Option<&str>,
                         change: fn(InputEvent) -> ContextMenuMsg| {
                let input = prompt_input(theme, value)
                    .placeholder(placeholder)
                    .padding(0)
                    .on_change(
                        ctx.link()
                            .callback(move |event| Msg::ContextMenu(change(event))),
                    )
                    .on_key(ctx.link().key_handler(|key| {
                        if key.is(KeyCode::Esc) {
                            Some(Msg::ContextMenu(ContextMenuMsg::LauncherCancel))
                        } else if key.is(KeyCode::Enter) {
                            Some(Msg::ContextMenu(ContextMenuMsg::LauncherSave))
                        } else {
                            None
                        }
                    }));
                let field = Field::new(label)
                    .padding((0, HINT_PAD_X))
                    .label_style(fg_only(&theme.primary).bold())
                    .child(crate::view::scripted(input, key))
                    .error(error)
                    .error_style(Style::new().fg(theme.status.warning).italic());
                if error.is_some() || rows < 11 {
                    field
                } else {
                    field.help(
                        Divider::horizontal()
                            .ch('⎺')
                            .join_frame(false)
                            .style(fg_only(&theme.border)),
                    )
                }
            };
            let save = Msg::ContextMenu(ContextMenuMsg::LauncherSave);
            let form = Form::new()
                .name(title)
                .gap(u16::from(rows >= 11))
                .padding((u16::from(rows >= 12), 0, 0, 0))
                .child(field(
                    NAME_KEY,
                    "Name",
                    "Review",
                    name,
                    name_error.as_deref(),
                    ContextMenuMsg::LauncherNameChanged,
                ))
                .child(field(
                    COMMAND_KEY,
                    "Command",
                    "Shell command",
                    &editor.input,
                    editor.error.as_deref(),
                    ContextMenuMsg::LauncherChanged,
                ))
                .child(prompt_hints(
                    ctx,
                    &[("save", "enter"), ("next field", "tab")],
                    &save,
                ));
            action_palette(
                ctx,
                title,
                "rozi-launcher-form",
                Msg::ContextMenu(ContextMenuMsg::LauncherCancel),
                form,
                60,
            )
        }
    }
}

pub(crate) fn recording_mark_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(prompt) = ctx.state.recording_mark.as_ref() else {
        return Text::new("").into();
    };
    let title = match prompt.target {
        crate::state::RecordingMarkTarget::Pane(_) => "Mark pane recording",
        crate::state::RecordingMarkTarget::Ui => "Mark UI recording",
    };
    prompt_overlay(
        ctx,
        PromptChrome::new(title, "Label", &[("mark", "enter")]),
        &prompt.input,
        recording_mark_input_key(),
        Msg::RecordingMarkChanged,
        Msg::CloseRecordingMark,
        Msg::SubmitRecordingMark,
    )
}

pub(crate) fn rename_session_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(rename) = ctx.state.rename_session.as_ref() else {
        return Text::new("").into();
    };
    let (title, placeholder) = match rename.mode {
        crate::state::NamingMode::CreateSession => {
            let title = match &rename.host_target {
                Some(target) => format!("New session on {}", target.display_label()),
                None => "Create session".to_string(),
            };
            (title, "Session name".to_string())
        }
        crate::state::NamingMode::OpenProfileAs => (
            "Launch profile as".to_string(),
            "Name (empty: ephemeral)".to_string(),
        ),
        // The same ephemeral-naming prompt serves in-place naming and the leave prompt. The latter
        // is the last chance to keep the session, so it says what each answer does. It never shows
        // the generated `eph-<id>` name: everywhere else calls these "temporary" sessions, and a
        // name the user has never seen is no help when deciding whether to close one.
        crate::state::NamingMode::NameEphemeralSession if rename.leave.is_some() => (
            "Keep this session?".to_string(),
            "Name it to keep it running (empty closes it)".to_string(),
        ),
        crate::state::NamingMode::NameEphemeralSession => {
            ("Name session".to_string(), "Session name".to_string())
        }
        crate::state::NamingMode::RenameSession => {
            ("Rename session".to_string(), "Session name".to_string())
        }
        crate::state::NamingMode::RenameWorkspace { index } => (
            format!("Rename workspace {}", index + 1),
            "Workspace name, empty clears it".to_string(),
        ),
    };
    // The armed line is the whole safety step for closing a temporary session, so it says how many
    // go and stays on screen under the finger — not in a toast that may already have faded.
    // A rejected name takes the same slot and wins it: the two never apply at once (arming needs an
    // empty submit, rejection needs a bad one), and the reason belongs beside the field it is about.
    let confirm = rename.error.clone().or_else(|| {
        rename
            .leave
            .filter(|leave| leave.armed)
            .map(|leave| match leave.temporary {
                1 => "Enter again closes this temporary session and quits".to_string(),
                count => format!("Enter again closes {count} temporary sessions and quits"),
            })
    });
    prompt_overlay(
        ctx,
        PromptChrome {
            caption: confirm.as_deref().map(PromptCaption::Armed),
            ..PromptChrome::new(&title, &placeholder, &[("submit", "enter")])
        },
        &rename.input,
        rename_session_input_key(),
        Msg::RenameSessionChanged,
        Msg::CloseRenameSession,
        Msg::SubmitRenameSession,
    )
}

pub(crate) fn save_profile_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(prompt) = ctx.state.save_profile_prompt.as_ref() else {
        return Text::new("").into();
    };
    let confirm = prompt.pending_overwrite.then(|| {
        format!(
            "`{}` exists - Enter again overwrites it",
            prompt.input.text().trim()
        )
    });
    prompt_overlay(
        ctx,
        PromptChrome {
            caption: confirm.as_deref().map(PromptCaption::Armed),
            ..PromptChrome::new(
                "Save session as profile",
                "Profile name",
                &[("save", "enter")],
            )
        },
        &prompt.input,
        save_profile_key(),
        Msg::SaveProfileNameChanged,
        Msg::CloseSaveProfile,
        Msg::SubmitSaveProfile,
    )
}

/// The longest question that still fits the palette's title border beside the `SSH · ` prefix.
/// Past it the question moves into the body, where it can wrap instead of being truncated.
const ASKPASS_TITLE_QUESTION_MAX: usize = 48;

/// The modal standing in for the terminal password prompt `ssh` would otherwise write over the UI.
///
/// A password prompt is one short line naming an account or a key, so it becomes the modal's own
/// label rather than a sentence floating above the field — the same shape every other dialog uses
/// for "which thing is this about". A host-key prompt is several lines ending in a fingerprint,
/// which has to stay in the body where it has room to wrap; it is also the one prompt shown
/// unmasked, because reading back what you typed is half of confirming a fingerprint.
pub(crate) fn askpass_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(askpass) = ctx.state.askpass.as_ref() else {
        return Text::new("").into();
    };
    let kind = askpass.current.kind;
    let secret = kind.is_secret();
    // Trailing prompt punctuation reads as a stray colon once the text is a label rather than
    // something a cursor sits after.
    let question = askpass
        .current
        .prompt
        .trim()
        .trim_end_matches(':')
        .trim_end();
    // Only a question shown in clear names one, and only those are unmasked — repeating a
    // fingerprint above a masked password field would be repeating the wrong prompt's business.
    let fingerprint = (!secret)
        .then(|| crate::session::remote::askpass::host_key_fingerprint(question))
        .flatten();
    // A rejected password is news, not a warning: the error accent is reserved for a dialog that
    // is about to destroy something.
    let caption = askpass.current.error.as_deref().map(PromptCaption::Note);
    if kind.is_choice() {
        return askpass_choice_overlay(ctx, kind, question, fingerprint, caption);
    }
    let inline_title = secret
        && !question.contains('\n')
        && question.chars().count() <= ASKPASS_TITLE_QUESTION_MAX;
    let title = if inline_title {
        format!("SSH · {question}")
    } else if secret {
        "SSH authentication".to_string()
    } else {
        "SSH host key".to_string()
    };
    let placeholder = if secret {
        "Password or passphrase"
    } else {
        "yes / no / fingerprint"
    };
    let (parent_reserve_percent, layers) = askpass_stack(ctx);
    prompt_overlay(
        ctx,
        PromptChrome {
            detail: (!inline_title).then_some(question),
            highlight: fingerprint,
            mask: secret.then_some('•'),
            dim_behind: true,
            caption,
            parent_reserve_percent,
            layers,
            ..PromptChrome::new(&title, placeholder, &[("send", "enter")])
        },
        &askpass.input,
        askpass_input_key(),
        Msg::RemoteAskpassChanged,
        Msg::CancelRemoteAskpass,
        Msg::SubmitRemoteAskpass,
    )
}

/// The chosen-answer form of the ssh modal: a permission question, or rozi's own offer to install
/// itself on the far side or to log in there with a key.
///
/// All are questions the user answers by picking, not by typing, so they get the button row
/// instead of a field. The labels differ because the questions do: OpenSSH asks something ending
/// in a question mark, while the install prompt is a fact sheet about what is about to be written
/// where — which is named by the button rather than by a "yes" that names nothing.
fn askpass_choice_overlay(
    ctx: &Context<AppRoot>,
    kind: crate::session::remote::AskpassKind,
    question: &str,
    fingerprint: Option<&str>,
    caption: Option<PromptCaption<'_>>,
) -> Element {
    use crate::session::remote::AskpassKind;
    let (title, answers): (_, &[_]) = match kind {
        AskpassKind::Install { .. } => (
            "Install rozi on remote",
            &[
                ("Cancel", Msg::AnswerRemoteAskpass(false)),
                ("Install", Msg::AnswerRemoteAskpass(true)),
            ],
        ),
        AskpassKind::KeyLogin { .. } => (
            "Use an SSH key next time?",
            &[
                ("Never", Msg::NeverOfferKeyLogin),
                ("Not now", Msg::AnswerRemoteAskpass(false)),
                ("Use key", Msg::AnswerRemoteAskpass(true)),
            ],
        ),
        _ => (
            "SSH confirmation",
            &[
                ("No", Msg::AnswerRemoteAskpass(false)),
                ("Yes", Msg::AnswerRemoteAskpass(true)),
            ],
        ),
    };
    let buttons: Vec<_> = answers
        .iter()
        .enumerate()
        .map(|(index, (label, answer))| {
            DialogButton::new(label, answer.clone(), Msg::RemoteAskpassFocusAnswer(index))
        })
        .collect();
    // Rozi's own offers arrive as `Label: value` lines. Shown as rows, so the host one is about to
    // write to reads at a glance instead of drowning in one grey paragraph.
    let facts = (kind != AskpassKind::Confirm)
        .then(|| offer_facts(question))
        .flatten();
    let (parent_reserve_percent, layers) = askpass_stack(ctx);
    dialog_overlay(
        ctx,
        DialogChrome {
            title,
            detail: facts.is_none().then_some(question),
            facts: facts.as_deref().unwrap_or_default(),
            rows: None,
            highlight: fingerprint,
            caption,
            dim_behind: true,
            parent_reserve_percent,
            layers,
            // Rozi's own offers become the card that carries them out.
            key: matches!(
                kind,
                AskpassKind::KeyLogin { .. } | AskpassKind::Install { .. }
            )
            .then_some(super::task_card::CARD_KEY),
            tone: None,
            light: None,
        },
        Msg::CancelRemoteAskpass,
        &buttons,
    )
}

/// An SSH prompt arrives over whatever is open. Over other dialogs it is a stacked card and drops
/// one row per dialog below the bottom dialog's top; over the panes it is centred like any other.
pub(super) fn askpass_stack(ctx: &Context<AppRoot>) -> (Option<u16>, u16) {
    let depth = ctx.state.askpass_stack_depth();
    if depth > 0 {
        (Some(ACTION_PALETTE_MAX_HEIGHT_PERCENT), depth)
    } else {
        (None, 1)
    }
}

/// The `Label: value` lines of an offer rozi makes itself, or `None` when any line is not one.
fn offer_facts(question: &str) -> Option<Vec<(&str, &str)>> {
    question
        .lines()
        .map(|line| {
            line.split_once(": ")
                .map(|(label, value)| (label.trim(), value.trim()))
        })
        .collect()
}

/// Assemble a palette-style overlay: shared modal chrome, a close handler, and the overlay's
/// focus key. `content` is the palette itself, or a body wrapping a palette plus a hint footer.
pub(super) fn action_palette(
    ctx: &Context<AppRoot>,
    title: &str,
    key: &'static str,
    close: Msg,
    content: impl Into<Element>,
    width: u16,
) -> Element {
    let modal = action_palette_modal_with_width(ctx, title, width)
        .on_close(ctx.link().callback(move |_| close.clone()))
        .child(content);
    crate::view::scripted(modal, key)
}
