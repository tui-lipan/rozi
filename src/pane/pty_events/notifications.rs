use tui_lipan::prelude::*;
use tui_lipan::{OverlayId, ToastCopyAffordance};

use crate::AppRoot;
use crate::pane::id::PaneId;
use crate::state::ToastChannel;

/// Why input was rejected, and what surfacing that rejection did to the screen.
pub(crate) struct BlockedInput {
    pub(crate) reason: String,
    pub(crate) notified: Notified,
}

pub(crate) fn input_blocked(ctx: &mut Context<AppRoot>) -> Option<BlockedInput> {
    let reason = ctx.state.pane_input_block_reason()?.to_string();
    // A held key against a read-only pane fires this at key-repeat rate. The first press pushes;
    // every repeat renews the same message in place, which costs no frame, so the toast stays up
    // for as long as the key is down without redrawing an identical view.
    let notified = notify_on(ctx, ToastChannel::InputState, None, reason.clone());
    Some(BlockedInput { reason, notified })
}

/// How long a tracked toast stays in [`crate::state::State::replaceable_toasts`] before it is
/// assumed expired and pruned. Comfortably longer than [`ANNOUNCEMENT_TOAST_SECS`], which is the
/// longest anything routed through [`notify`] can live.
const TOAST_TRACKING_TTL: std::time::Duration = std::time::Duration::from_secs(20);

/// How long a once-only announcement stays up. A toast that is raised a single time for a whole
/// release cannot be as fleeting as feedback on a keypress: it usually lands while the user is
/// looking at something else. It still leaves on its own, and a click dismisses it sooner.
pub(crate) const ANNOUNCEMENT_TOAST_SECS: f64 = 15.0;

/// A toast this app is still tracking, so a repeat of it can be recognized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackedToast {
    id: OverlayId,
    /// Refreshed on every push *and* renew, so pruning measures time since the toast was last
    /// known to be alive rather than since it first appeared.
    touched_at: std::time::Instant,
    /// The exact rendered text. Compared rather than hashed so a hash collision degrades to an
    /// ordinary replace instead of silently renewing an unrelated message.
    content: std::sync::Arc<str>,
}

#[cfg(test)]
impl TrackedToast {
    /// The overlay this entry points at. A renew keeps it; a replace mints a new one, which is how
    /// tests tell the two apart.
    pub(crate) fn id(&self) -> OverlayId {
        self.id
    }

    /// The rendered text, title and body joined by the NUL separator [`toast_content`] uses.
    pub(crate) fn content(&self) -> &str {
        &self.content
    }
}

/// Which slot a toast occupies for de-duplication purposes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ToastKey {
    /// An explicit slot: the newest state wins even when its text differs, so `Layout controlled
    /// by client 2` supersedes `Layout controlled by client 1` instead of stacking beside it.
    Channel(ToastChannel),
    /// The implicit slot every unkeyed toast lands in: its own content. Only a byte-identical
    /// repeat collides, which is exactly when renewing is right.
    Content(u64),
}

/// What a [`notify`] did, and therefore whether the screen changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Notified {
    /// A new toast entered the stack.
    Pushed,
    /// An identical toast was already up; its countdown restarted in place. Nothing the renderer
    /// reads changed.
    Renewed,
}

impl Notified {
    /// The frame this notification needs. A renew is invisible by construction, so it asks for
    /// nothing — that is what keeps a held key from repainting.
    pub(crate) fn update(self) -> Update {
        match self {
            Self::Pushed => Update::full(),
            Self::Renewed => Update::none(),
        }
    }
}

pub(crate) fn content_key(content: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

/// Drop tracking entries whose toasts must already have expired, bounding the map to whatever was
/// raised in the last [`TOAST_TRACKING_TTL`]. Without this, content-keyed entries would accumulate
/// one per distinct message for the life of the process.
fn prune_tracked_toasts(ctx: &mut Context<AppRoot>) {
    ctx.state
        .replaceable_toasts
        .retain(|_, tracked| tracked.touched_at.elapsed() < TOAST_TRACKING_TTL);
}

/// Whether a tracked toast could still be on screen, for news that should not pile onto it.
pub(crate) fn toast_may_be_up(state: &crate::state::State) -> bool {
    state
        .replaceable_toasts
        .values()
        .any(|tracked| tracked.touched_at.elapsed().as_secs_f64() < ANNOUNCEMENT_TOAST_SECS)
}

/// Raise `toast`, collapsing it into an identical one that is already on screen.
///
/// Three outcomes, in order of preference: an unchanged message in the same slot is *renewed* (the
/// existing toast keeps its place and its look, and just lives longer); a changed message in an
/// explicit channel *replaces* what was there; anything else is *pushed*.
fn notify(
    ctx: &mut Context<AppRoot>,
    key: ToastKey,
    content: std::sync::Arc<str>,
    toast: Toast,
) -> Notified {
    prune_tracked_toasts(ctx);
    let mut replacing = false;
    if let Some(tracked) = ctx.state.replaceable_toasts.get(&key).cloned() {
        // `renew` reports false once the toast has expired or begun fading, neither of which can be
        // extended - then this falls through and pushes a fresh one.
        if tracked.content == content && ctx.toast().renew(tracked.id) {
            if let Some(tracked) = ctx.state.replaceable_toasts.get_mut(&key) {
                tracked.touched_at = std::time::Instant::now();
            }
            return Notified::Renewed;
        }
        // A changed message in a channel takes over its toast's place, but only the newest toast
        // keeps its place across a push: anything older is above toasts that arrived after it,
        // and its replacement lands beneath them. Those arrive like any other toast, as does a
        // repeat of a message whose toast is already leaving.
        let takes_its_place = matches!(key, ToastKey::Channel(_))
            && tracked.content != content
            && ctx.state.newest_toast == Some(tracked.id);
        replacing = ctx.toast().dismiss_immediately(tracked.id) && takes_its_place;
    }
    let motion = crate::view::animation::toast_motion(ctx.state.config.animations);
    let motion = if replacing {
        motion.replacing()
    } else {
        motion
    };
    let id = push_animated(ctx, motion.apply(toast));
    ctx.state.replaceable_toasts.insert(
        key,
        TrackedToast {
            id,
            touched_at: std::time::Instant::now(),
            content,
        },
    );
    Notified::Pushed
}

/// Show `toast` with the configured toast motion, for a toast that is never de-duplicated.
pub(crate) fn push_toast(ctx: &mut Context<AppRoot>, toast: Toast) -> OverlayId {
    let motion = crate::view::animation::toast_motion(ctx.state.config.animations);
    push_animated(ctx, motion.apply(toast))
}

fn push_animated(ctx: &mut Context<AppRoot>, toast: Toast) -> OverlayId {
    let id = ctx.toast().push(toast);
    ctx.state.newest_toast = Some(id);
    id
}

/// The text two toasts must share to count as the same message. The separator is a byte that
/// cannot appear in either half, so a title/message split can never be forged by content.
fn toast_content(title: Option<&str>, message: &str) -> std::sync::Arc<str> {
    match title {
        Some(title) => format!("{title}\u{0}{message}").into(),
        None => message.into(),
    }
}

/// Confirm only the destination the host acknowledged. Keep clipboard contents out of the toast.
pub(crate) fn mouse_copy_finished(
    ctx: &mut Context<AppRoot>,
    result: tui_lipan::host::ServiceResult<tui_lipan::host::ClipboardSelection>,
) -> Update {
    use tui_lipan::host::ClipboardSelection;
    let message = match result {
        Err(err) => return notify_error(ctx, "Copy failed", err.to_string()).update(),
        Ok(_) if !ctx.state.config.clipboard.copy_toast => return Update::none(),
        Ok(ClipboardSelection::Clipboard) => "Copied to clipboard",
        Ok(ClipboardSelection::Primary) => "Copied to primary selection",
    };
    let toast = info_toast(
        &ctx.state.theme,
        ctx.state.config.pane.toast_opacity,
        message,
    )
    .duration(1.3)
    .copyable(false);
    notify(
        ctx,
        ToastKey::Content(content_key(message)),
        message.into(),
        toast,
    )
    .update()
}

/// Report app state or a rejection. Identical repeats renew rather than stack.
pub(crate) fn notify_info(ctx: &mut Context<AppRoot>, message: impl Into<ToastBody>) -> Notified {
    let message = message.into();
    let content = toast_content(None, &message.source());
    let toast = info_toast(
        &ctx.state.theme,
        ctx.state.config.pane.toast_opacity,
        message,
    );
    notify(
        ctx,
        ToastKey::Content(content_key(&content)),
        content,
        toast,
    )
}

/// Show a path as the body while copying the exact path (or newline-separated paths) supplied by
/// the producer. The displayed path may shorten the local home directory.
pub(crate) fn notify_path_info(
    ctx: &mut Context<AppRoot>,
    title: impl Into<String>,
    shown_paths: impl Into<String>,
    copy_paths: impl Into<String>,
) -> Notified {
    let (title, shown_paths, copy_paths) = (title.into(), shown_paths.into(), copy_paths.into());
    let content = toast_content(Some(&title), &shown_paths);
    let toast = titled_toast(
        &ctx.state.theme,
        ctx.state.theme.status.info,
        ctx.state.config.pane.toast_opacity,
        title,
        ToastBody::verbatim(shown_paths),
    )
    .copy_text(copy_paths);
    notify(
        ctx,
        ToastKey::Content(content_key(&content)),
        content,
        toast,
    )
}

/// A saved local screenshot opens in the default application when clicked.
pub(crate) fn notify_screenshot_saved(
    ctx: &mut Context<AppRoot>,
    shown_path: String,
    path: std::path::PathBuf,
) -> Notified {
    let title = "Screenshot saved";
    let content = toast_content(Some(title), &shown_path);
    let copied_path = path.to_string_lossy().into_owned();
    let callback = ctx
        .link()
        .callback(move |_| crate::Msg::OpenScreenshot(path.clone()));
    let toast = titled_toast(
        &ctx.state.theme,
        ctx.state.theme.status.info,
        ctx.state.config.pane.toast_opacity,
        title,
        ToastBody::verbatim(shown_path),
    )
    .copy_text(copied_path)
    .on_click(callback);
    notify(
        ctx,
        ToastKey::Content(content_key(&content)),
        content,
        toast,
    )
}

/// Report a failure. Identical repeats renew, which matters most for errors a loop can retry.
pub(crate) fn notify_error(
    ctx: &mut Context<AppRoot>,
    title: impl Into<String>,
    message: impl Into<ToastBody>,
) -> Notified {
    let (title, message) = (title.into(), message.into());
    let content = toast_content(Some(&title), &message.source());
    let toast = error_toast(
        &ctx.state.theme,
        ctx.state.config.pane.toast_opacity,
        title,
        message,
    );
    notify(
        ctx,
        ToastKey::Content(content_key(&content)),
        content,
        toast,
    )
}

/// Report a failure that left files behind, such as a recording that could not be finished,
/// copying their exact paths (newline-separated) rather than the whole message.
pub(crate) fn notify_path_error(
    ctx: &mut Context<AppRoot>,
    title: impl Into<String>,
    message: impl Into<ToastBody>,
    copy_paths: impl Into<String>,
) -> Notified {
    let (title, message, copy_paths) = (title.into(), message.into(), copy_paths.into());
    let content = toast_content(Some(&title), &message.source());
    let toast = error_toast(
        &ctx.state.theme,
        ctx.state.config.pane.toast_opacity,
        title,
        message,
    )
    .copy_text(copy_paths);
    notify(
        ctx,
        ToastKey::Content(content_key(&content)),
        content,
        toast,
    )
}

/// Report a compatibility or other non-fatal risk with warning-colored chrome.
pub(crate) fn notify_warning(
    ctx: &mut Context<AppRoot>,
    title: impl Into<String>,
    message: impl Into<ToastBody>,
) -> Notified {
    let (title, message) = (title.into(), message.into());
    let content = toast_content(Some(&title), &message.source());
    let toast = warning_toast(
        &ctx.state.theme,
        ctx.state.config.pane.toast_opacity,
        title,
        message,
    );
    notify(
        ctx,
        ToastKey::Content(content_key(&content)),
        content,
        toast,
    )
}

/// Announce a newer rozi release: info chrome for news, warning chrome when the release moves a
/// contract the user has to act on. Titled in both cases so the two read as one notice.
pub(crate) fn notify_update(
    ctx: &mut Context<AppRoot>,
    title: impl Into<String>,
    message: impl Into<ToastBody>,
    caution: bool,
) -> Notified {
    let (title, message) = (title.into(), message.into());
    let content = toast_content(Some(&title), &message.source());
    let theme = &ctx.state.theme;
    let accent = if caution {
        theme.status.warning
    } else {
        theme.status.info
    };
    let toast = titled_toast(
        theme,
        accent,
        ctx.state.config.pane.toast_opacity,
        title,
        message,
    )
    .duration(ANNOUNCEMENT_TOAST_SECS);
    notify(
        ctx,
        ToastKey::Channel(crate::state::ToastChannel::UpdateNotice),
        content,
        toast,
    )
}

/// The release an update in the background just installed, in the success colour. A click sends
/// `on_click`, which opens the restart, and dismisses the toast.
///
/// Keyed by what it says rather than taking the update notice's slot: a newer release can be
/// announced while an older one installs, and its notice must not be replaced by the older news.
pub(crate) fn notify_update_installed(
    ctx: &mut Context<AppRoot>,
    title: impl Into<String>,
    message: impl Into<ToastBody>,
    on_click: crate::Msg,
) -> Notified {
    let (title, message) = (title.into(), message.into());
    let content = toast_content(Some(&title), &message.source());
    let callback = ctx.link().callback(move |_| on_click.clone());
    let toast = titled_toast(
        &ctx.state.theme,
        ctx.state.theme.status.success,
        ctx.state.config.pane.toast_opacity,
        title,
        message,
    )
    .duration(ANNOUNCEMENT_TOAST_SECS)
    .on_click(callback);
    notify(
        ctx,
        ToastKey::Content(content_key(&content)),
        content,
        toast,
    )
}

/// Offer something the user can take up now or ignore, such as the part of the tour they left
/// unseen. A click sends `on_click`, which opens it, and dismisses the toast.
pub(crate) fn notify_offer(
    ctx: &mut Context<AppRoot>,
    channel: ToastChannel,
    title: &str,
    message: ToastBody,
    on_click: crate::Msg,
) -> Notified {
    let content = toast_content(Some(title), &message.source());
    let callback = ctx.link().callback(move |_| on_click.clone());
    let toast = titled_toast(
        &ctx.state.theme,
        ctx.state.theme.status.info,
        ctx.state.config.pane.toast_opacity,
        title.to_string(),
        message,
    )
    .duration(ANNOUNCEMENT_TOAST_SECS)
    .max_width(Length::Px(48))
    .on_click(callback);
    notify(ctx, ToastKey::Channel(channel), content, toast)
}

/// Put the tour reminder away: a tour is open.
pub(crate) fn dismiss_tour_reminder(ctx: &mut Context<AppRoot>) {
    dismiss_channel(ctx, ToastChannel::TourReminder);
}

/// Put the newer-release toast away: the update it offered has started, and its card says more.
pub(crate) fn dismiss_update_notice(ctx: &mut Context<AppRoot>) {
    dismiss_channel(ctx, ToastChannel::UpdateNotice);
}

fn dismiss_channel(ctx: &mut Context<AppRoot>, channel: ToastChannel) {
    let key = ToastKey::Channel(channel);
    if let Some(tracked) = ctx.state.replaceable_toasts.remove(&key) {
        ctx.toast().dismiss(tracked.id);
    }
}

/// A once-only info announcement that stays long enough to read: a click dismisses it, and copying
/// takes `copy_text` instead of the shown rows.
pub(crate) fn notify_announcement(
    ctx: &mut Context<AppRoot>,
    title: impl Into<String>,
    message: impl Into<ToastBody>,
    copy_text: impl Into<String>,
) -> Notified {
    let (title, message) = (title.into(), message.into());
    let content = toast_content(Some(&title), &message.source());
    let toast = titled_toast(
        &ctx.state.theme,
        ctx.state.theme.status.info,
        ctx.state.config.pane.toast_opacity,
        title,
        message,
    )
    .duration(ANNOUNCEMENT_TOAST_SECS)
    // Narrow enough that an explanatory sentence wraps into a paragraph instead of one long row.
    .max_width(Length::Px(48))
    .copy_text(copy_text.into());
    notify(
        ctx,
        ToastKey::Content(content_key(&content)),
        content,
        toast,
    )
}

/// Report the newest state of `channel`, superseding whatever that channel last showed.
pub(crate) fn notify_on(
    ctx: &mut Context<AppRoot>,
    channel: ToastChannel,
    title: Option<String>,
    message: impl Into<ToastBody>,
) -> Notified {
    let message = message.into();
    let content = toast_content(title.as_deref(), &message.source());
    let opacity = ctx.state.config.pane.toast_opacity;
    let toast = match title {
        Some(title) => error_toast(&ctx.state.theme, opacity, title, message),
        None => info_toast(&ctx.state.theme, opacity, message),
    };
    notify(ctx, ToastKey::Channel(channel), content, toast)
}

pub(crate) fn info_toast(theme: &Theme, opacity: f32, message: impl Into<ToastBody>) -> Toast {
    Toast::rich(message.into().rich(theme))
        .duration(3.0)
        .wrap(true)
        .min_width(Length::Px(10))
        .max_width(Length::Px(64))
        .frame_style(toast_frame_style(theme, theme.status.info, opacity))
        .title_style(toast_text_style(theme).bold())
        .message_style(toast_text_style(theme))
        .copyable(true)
        .copy_affordance(ToastCopyAffordance::None)
        .padding(TOAST_PADDING)
}

/// Toast for an armed destructive action: error-colored chrome, visible for exactly the confirm
/// window so its dismissal coincides with the pending action expiring.
pub(crate) fn confirm_toast(theme: &Theme, opacity: f32, message: impl Into<ToastBody>) -> Toast {
    Toast::rich(message.into().rich(theme))
        .duration(crate::ops::confirm::CONFIRM_WINDOW.as_secs_f64())
        .wrap(true)
        .min_width(Length::Px(10))
        .max_width(Length::Px(64))
        .frame_style(toast_frame_style(theme, theme.status.error, opacity))
        .message_style(toast_text_style(theme))
        .padding(TOAST_PADDING)
}

pub(crate) fn warning_toast(
    theme: &Theme,
    opacity: f32,
    title: impl Into<String>,
    message: impl Into<ToastBody>,
) -> Toast {
    titled_toast(theme, theme.status.warning, opacity, title, message)
}

pub(crate) fn error_toast(
    theme: &Theme,
    opacity: f32,
    title: impl Into<String>,
    message: impl Into<ToastBody>,
) -> Toast {
    titled_toast(theme, theme.status.error, opacity, title, message)
}

fn titled_toast(
    theme: &Theme,
    accent: Color,
    opacity: f32,
    title: impl Into<String>,
    message: impl Into<ToastBody>,
) -> Toast {
    Toast::rich(message.into().rich(theme))
        .title(Some(title.into()))
        .header_padding(TOAST_PADDING)
        .duration(6.0)
        .wrap(true)
        .min_width(Length::Px(10))
        .max_width(Length::Px(64))
        .border(true)
        .frame_style(toast_frame_style(theme, accent, opacity))
        .title_style(toast_text_style(theme).bold())
        .message_style(toast_text_style(theme))
        .copyable(true)
        .copy_affordance(ToastCopyAffordance::None)
        .padding(TOAST_PADDING)
}

/// Chrome for a toast: `accent` over the theme's own panel color.
///
/// A toast sets no background of its own by default in the widget, so it would inherit whatever
/// pane output is behind it - unreadable over bright content. Painting the theme's panel color
/// makes it read as the same material as the palette and modals.
///
/// Below `1.0` the paint is alpha, which the overlay renderer composites per cell against the
/// content the toast covers - tinted glass rather than a flat wash. The trade is that text
/// contrast then depends on what is behind; see `[pane] toast_opacity` for the measured spread
/// across themes and for raising it on one that reads poorly.
///
/// The panel color is used rather than a fixed dark wash because the message text comes from
/// `theme.primary` - on a light theme that text is dark, and a dark background under it would
/// recreate the very problem this solves.
fn toast_frame_style(theme: &Theme, accent: Color, opacity: f32) -> Style {
    let style = Style::new().fg(accent);
    if opacity >= 1.0 {
        style.bg(theme.surface.panel)
    } else {
        style.bg_alpha(theme.surface.panel, opacity.clamp(0.0, 1.0))
    }
}

fn toast_text_style(theme: &Theme) -> Style {
    foreground(&theme.primary)
}

/// The foreground of a theme style, alone, so it can be laid over a toast's own surface.
fn foreground(style: &Style) -> Style {
    style
        .resolved_fg()
        .filter(|color| !color.is_sentinel())
        .map_or_else(Style::new, |color| Style::new().fg(color))
}

/// One cell between a toast's text and its border, and between its title and the corner.
const TOAST_PADDING: (u16, u16) = (0, 1);

/// What a toast says: a message, and optionally a hint beneath it saying what to do.
///
/// Text between backticks names something the user can type or look for, such as a command, a
/// session or a config key. It shows in the theme's accent color, without the backticks. A hint is
/// set in the theme's muted color, so the message reads first.
///
/// Trailing whitespace is dropped from both. Error text from libraries and processes often ends
/// with a newline, which would otherwise show as an empty last row inside the toast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToastBody {
    message: String,
    hint: Option<String>,
    marked_up: bool,
}

impl ToastBody {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: trimmed(message.into()),
            hint: None,
            marked_up: true,
        }
    }

    /// Text shown exactly as given, such as a path, which may itself contain a backtick.
    pub(crate) fn verbatim(text: impl Into<String>) -> Self {
        Self {
            marked_up: false,
            ..Self::new(text)
        }
    }

    /// What to do about the message. An empty hint is no hint.
    pub(crate) fn hint(mut self, hint: impl Into<String>) -> Self {
        let hint = trimmed(hint.into());
        self.hint = (!hint.is_empty()).then_some(hint);
        self
    }

    /// The text as written, backticks included: what makes two toasts the same message.
    pub(crate) fn source(&self) -> String {
        match &self.hint {
            Some(hint) => format!("{}\n{hint}", self.message),
            None => self.message.clone(),
        }
    }

    fn rich(&self, theme: &Theme) -> RichText {
        let name = foreground(&theme.accent);
        let mut spans = Vec::new();
        self.push_marked(&mut spans, &self.message, Style::new(), name);
        if let Some(hint) = &self.hint {
            let muted = foreground(&theme.muted);
            spans.push(Span::new("\n"));
            self.push_marked(&mut spans, hint, muted, name);
        }
        RichText::from(spans)
    }

    /// Split `text` at its backticks: what they enclose takes `name`, the rest `base`. A backtick
    /// with no partner is ordinary text.
    fn push_marked(&self, spans: &mut Vec<Span>, text: &str, base: Style, name: Style) {
        if !self.marked_up {
            spans.push(Span::new(text.to_string()).style(base));
            return;
        }
        let parts: Vec<&str> = text.split('`').collect();
        let unpaired = parts.len().is_multiple_of(2);
        for (index, part) in parts.iter().enumerate() {
            if unpaired && index == parts.len() - 1 {
                spans.push(Span::new(format!("`{part}")).style(base));
            } else if !part.is_empty() {
                let style = if index % 2 == 1 { name } else { base };
                spans.push(Span::new(part.to_string()).style(style));
            }
        }
    }
}

fn trimmed(mut text: String) -> String {
    text.truncate(text.trim_end().len());
    text
}

impl From<String> for ToastBody {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for ToastBody {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl From<&String> for ToastBody {
    fn from(message: &String) -> Self {
        Self::new(message.as_str())
    }
}

/// Notify the user of `body`. Where the host can tell of clicks, clicking it shows the pane it is
/// about.
fn notify_pane(ctx: &Context<AppRoot>, body: &str, about: Option<PaneId>) {
    let notification = tui_lipan::host::Notification::new("rozi", body);
    let host = ctx.host().for_pane();
    let _ = match about {
        Some(pane) => {
            let session = ctx.state.current().session_instance.clone();
            host.notify_clickable(
                &notification,
                ctx.link()
                    .callback(move |()| crate::Msg::NotificationClicked {
                        session: session.clone(),
                        pane,
                    }),
            )
        }
        None => host.notify(&notification),
    };
}

pub(crate) fn maybe_notify_pane_exit(ctx: &Context<AppRoot>, id: PaneId, code: i32) {
    if !should_notify_pane_exit(&ctx.state.config, code) {
        return;
    }
    notify_pane(ctx, &format!("Pane {id} exited with code {code}"), None);
}

pub(crate) fn should_notify_pane_exit(config: &crate::config::Config, code: i32) -> bool {
    config.notifications.enabled
        && if code == 0 {
            config.notifications.pane_exit
        } else {
            config.notifications.pane_exit_error
        }
}

pub(crate) struct PaneStatusNotification<'a> {
    pub blocked: bool,
    pub done: bool,
    pub reported_status: Option<&'a crate::session::protocol::PaneStatus>,
}

pub(crate) fn maybe_notify_pane_status(
    ctx: &Context<AppRoot>,
    is_controller: bool,
    is_attended: bool,
    id: PaneId,
    title: &str,
    alert: PaneStatusNotification<'_>,
) {
    if !should_notify_pane_status(
        &ctx.state.config,
        is_controller,
        is_attended,
        alert.blocked,
        alert.done,
    ) {
        return;
    }
    let reported = alert.reported_status.filter(|status| {
        (alert.blocked
            && status
                .value
                .trim()
                .eq_ignore_ascii_case(crate::session::protocol::pane_status::BLOCKED))
            || (alert.done
                && status
                    .value
                    .trim()
                    .eq_ignore_ascii_case(crate::session::protocol::pane_status::DONE))
    });
    let body = reported.map_or_else(
        || {
            format!(
                "Pane {id} ({title}) is {}",
                if alert.blocked { "blocked" } else { "done" }
            )
        },
        |status| {
            status.reason.as_deref().map_or_else(
                || format!("Pane {id} ({title}) is {}", status.value),
                |reason| format!("Pane {id} ({title}) is {}: {reason}", status.value),
            )
        },
    );
    notify_pane(ctx, &body, Some(id));
}

/// What to say when rows a publisher is not showing finish a run, or `None` when none of `finished`
/// is such a row.
///
/// A row is named by its own title, which says which conversation or task it is. The sidebar shows
/// that title as the row's detail for a detected agent; a notification has one line, and the title
/// is what tells the rows apart. An untitled row falls back to what the sidebar's name column
/// shows: `<agent> #<n>` behind a detected agent, the pane's own title otherwise. Never the row ID,
/// an opaque handle, and never the pane's title for a titled row, since that belongs to whatever
/// the pane shows, which is exactly not the row that finished.
pub(crate) fn finished_rows_notice(
    pane: &crate::state::Pane,
    finished: &[crate::session::protocol::RowKey],
) -> Option<String> {
    let id = pane.id;
    match background_row_names(pane, finished).as_slice() {
        [] => None,
        [name] => Some(format!("{name} in pane {id} is done")),
        names => Some(format!("{} in pane {id} are done", names.join(", "))),
    }
}

/// What to say when rows a publisher is not showing fail, named as [`finished_rows_notice`] names
/// them, or `None` when none of `failed` is such a row.
pub(crate) fn failed_rows_notice(
    pane: &crate::state::Pane,
    failed: &[crate::session::protocol::RowKey],
) -> Option<String> {
    let names = background_row_names(pane, failed);
    (!names.is_empty()).then(|| format!("{} in pane {} failed", names.join(", "), pane.id))
}

/// The names of the rows among `keys` that their publisher is not showing.
fn background_row_names(
    pane: &crate::state::Pane,
    keys: &[crate::session::protocol::RowKey],
) -> Vec<String> {
    let occupants = pane.occupants();
    let rows = &pane.terminal.published_rows;
    let names: Vec<String> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| !row.active && keys.iter().any(|key| row.has_key(key)))
        .map(|(index, row)| {
            let title = row.title.trim();
            if !title.is_empty() {
                return title.to_string();
            }
            // Only a detected agent's identity is a name, and only an agent row takes it on;
            // without one, a published row's identity is built from the row itself and would be
            // its ID.
            let agent = pane
                .terminal
                .detected_agent
                .is_some()
                .then(|| {
                    occupants
                        .iter()
                        .find(|occupant| occupant.slot.as_ref().is_some_and(|key| row.has_key(key)))
                        .and_then(|occupant| occupant.agent.as_ref())
                })
                .flatten();
            match agent {
                Some(identity) => {
                    let number = rows[..index].iter().filter(|row| row.is_agent()).count() + 1;
                    format!("{} #{number}", identity.label)
                }
                None => pane.display_title(pane.terminal.title()),
            }
        })
        .collect();
    names
}

/// Raise [`finished_rows_notice`]'s text, under the same settings as a pane finishing. The rows
/// were not on screen, so attending the pane does not silence it.
pub(crate) fn maybe_notify_rows_done(
    ctx: &Context<AppRoot>,
    is_controller: bool,
    pane: PaneId,
    notice: &str,
) {
    if should_notify_pane_status(&ctx.state.config, is_controller, false, false, true) {
        notify_pane(ctx, notice, Some(pane));
    }
}

/// Raise [`failed_rows_notice`]'s text, under the same settings as a pane failing. The rows were
/// not on screen, so attending the pane does not silence it.
pub(crate) fn maybe_notify_rows_failed(
    ctx: &Context<AppRoot>,
    is_controller: bool,
    pane: PaneId,
    notice: &str,
) {
    if should_notify_pane_failure(&ctx.state.config, is_controller, false) {
        notify_pane(ctx, notice, Some(pane));
    }
}

/// Announce that something in a pane failed: its agent, the conversation on screen, or its own
/// status, which supplies the reason when it says why.
pub(crate) fn maybe_notify_pane_failure(
    ctx: &Context<AppRoot>,
    is_controller: bool,
    is_attended: bool,
    id: PaneId,
    title: &str,
    reported_status: Option<&crate::session::protocol::PaneStatus>,
) {
    if !should_notify_pane_failure(&ctx.state.config, is_controller, is_attended) {
        return;
    }
    let reason = reported_status
        .filter(|status| {
            status
                .value
                .trim()
                .eq_ignore_ascii_case(crate::session::protocol::pane_status::ERROR)
        })
        .and_then(|status| status.reason.as_deref());
    let body = match reason {
        Some(reason) => format!("Pane {id} ({title}) failed: {reason}"),
        None => format!("Pane {id} ({title}) failed"),
    };
    notify_pane(ctx, &body, Some(id));
}

pub(crate) fn should_notify_pane_failure(
    config: &crate::config::Config,
    is_controller: bool,
    is_attended: bool,
) -> bool {
    config.notifications.enabled && config.notifications.pane_error && is_controller && !is_attended
}

pub(crate) fn should_notify_pane_status(
    config: &crate::config::Config,
    is_controller: bool,
    is_attended: bool,
    blocked: bool,
    done: bool,
) -> bool {
    if !config.notifications.enabled || !is_controller || is_attended {
        return false;
    }
    (config.notifications.pane_blocked && blocked) || (config.notifications.pane_done && done)
}

/// Alert for an agent a metadata monitor reported in an unattached local or remote session.
///
/// Gated on the same `[notifications]` switches a pane's own status alert uses: the user answered
/// "tell me when an agent blocks / finishes" once. The controller and attendance tests those
/// alerts apply have no counterpart here — this client has no attachment to the pane.
pub(crate) fn maybe_notify_session_agent(
    ctx: &Context<AppRoot>,
    host: Option<&str>,
    session: &str,
    label: &str,
    edges: &crate::update::session::status::AgentEdges,
) {
    let Some(state) = host_agent_alert(&ctx.state.config, edges) else {
        return;
    };
    let location = host.map_or_else(|| session.to_string(), |host| format!("{host}/{session}"));
    notify_pane(ctx, &format!("{label} in {location} {state}"), None);
}

/// What a host-monitor alert would announce, or `None` when the user has not asked for one.
///
/// Blocked outranks a failure, and a failure outranks a finish, when a poll caught several edges
/// at once: a prompt waiting for an answer is the most urgent, and a monitor snapshot is coarse
/// enough that a single agent can plausibly show more than one between polls.
pub(crate) fn host_agent_alert(
    config: &crate::config::Config,
    edges: &crate::update::session::status::AgentEdges,
) -> Option<&'static str> {
    let notifications = &config.notifications;
    if !notifications.enabled {
        return None;
    }
    if edges.became_blocked && notifications.pane_blocked {
        Some("is blocked")
    } else if edges.failed && notifications.pane_error {
        Some("failed")
    } else if edges.finished && notifications.pane_done {
        Some("is done")
    } else {
        None
    }
}

pub(crate) fn maybe_notify_program_status(
    ctx: &Context<AppRoot>,
    controller: bool,
    attended: bool,
    id: PaneId,
    title: &str,
    state: tui_lipan::ProgramStatusState,
    message: Option<&str>,
) -> bool {
    let allowed = if state == tui_lipan::ProgramStatusState::Error {
        should_notify_pane_failure(&ctx.state.config, controller, attended)
    } else {
        should_notify_pane_status(
            &ctx.state.config,
            controller,
            attended,
            state == tui_lipan::ProgramStatusState::Blocked,
            false,
        )
    };
    if !allowed {
        return false;
    }
    let detail = message.map(crate::session::protocol::program_status_display);
    let body = format!(
        "Pane {id} ({title}) is {}{}",
        state.as_str(),
        detail.map_or(String::new(), |text| format!(": {text}"))
    );
    notify_pane(ctx, &body, Some(id));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ThemePreset;

    fn theme() -> Theme {
        ThemePreset::LIPAN.theme()
    }

    /// Each span as its text and the foreground it was given.
    fn spans(body: ToastBody) -> Vec<(String, Option<Color>)> {
        body.rich(&theme())
            .spans
            .into_iter()
            .map(|span| (span.content.to_string(), span.style.fg.map(|fg| fg.color())))
            .collect()
    }

    fn fg(style: &Style) -> Option<Color> {
        foreground(style).fg.map(|fg| fg.color())
    }

    #[test]
    fn backticks_mark_a_name_in_the_accent_color() {
        let accent = fg(&theme().accent);
        assert_eq!(
            spans(ToastBody::new("Session `work` is already running")),
            vec![
                ("Session ".to_string(), None),
                ("work".to_string(), accent),
                (" is already running".to_string(), None),
            ]
        );
    }

    #[test]
    fn an_unpaired_backtick_is_ordinary_text() {
        assert_eq!(
            spans(ToastBody::new("`a` and a stray ` here")),
            vec![
                ("a".to_string(), fg(&theme().accent)),
                (" and a stray ".to_string(), None),
                ("` here".to_string(), None),
            ]
        );
    }

    #[test]
    fn a_hint_follows_on_its_own_line_in_the_muted_color() {
        let theme = theme();
        let body = ToastBody::new("`vim` is not available").hint("Set `$EDITOR`");
        assert_eq!(body.source(), "`vim` is not available\nSet `$EDITOR`");
        assert_eq!(
            spans(body),
            vec![
                ("vim".to_string(), fg(&theme.accent)),
                (" is not available".to_string(), None),
                ("\n".to_string(), None),
                ("Set ".to_string(), fg(&theme.muted)),
                ("$EDITOR".to_string(), fg(&theme.accent)),
            ]
        );
    }

    #[test]
    fn trailing_whitespace_is_not_an_empty_last_row() {
        let body = ToastBody::new("Config parse failed\nin `scrollback`\n").hint("Fix it \n");
        assert_eq!(
            body.source(),
            "Config parse failed\nin `scrollback`\nFix it"
        );
        assert_eq!(ToastBody::new("\n").hint(" \n").source(), "");
        assert_eq!(
            ToastBody::new("Service failed").hint("").source(),
            "Service failed"
        );
        assert_eq!(ToastBody::verbatim("~/a.cast\n").source(), "~/a.cast");
    }

    #[test]
    fn verbatim_text_keeps_its_backticks() {
        assert_eq!(
            spans(ToastBody::verbatim("~/odd`name.cast")),
            vec![("~/odd`name.cast".to_string(), None)]
        );
    }
}
