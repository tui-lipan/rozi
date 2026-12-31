use tui_lipan::prelude::*;
use tui_lipan::{
    CapStyle, CellEffect, DecorationGlyph, EdgeDecoration, EffectAmount, EffectCell, EffectContext,
    EffectPrepareContext, FloatRect, FrameLabel, PointerShape, PreparedCellEffect, TerminalColor,
    TerminalDecoration, TerminalPasteShortcutBehavior, TerminalPathFilter, TerminalSelection,
};

use crate::config::{BadgeColor, PaneConfig};
use crate::layout::model::{LayoutKind, TileGap};
use crate::layout::tiling::PanePlacement;
use crate::ops::context_menu::ContextMenuMsg;
use crate::pane::chrome::{PaneBorderMode, PaneTitlebarMode};
use crate::pane::id::PaneId;
use crate::state::{AlertMode, Attachment, ChromeSlot, LinkedWorkspace, Pane, State, Workspace};
use crate::{AppRoot, Msg};

use super::animation;

use super::integrated_scrollbar_config;
use super::pane_reveal::{pane_reveal_scope, terminal_color};
use super::widget_keys::pane_window_key;

/// Caller-decided border-merge posture for one pane (see `view::render`).
#[derive(Clone, Copy, Default)]
pub(crate) struct PaneMerge {
    /// The pane is in the settled merged layer: its border may Exact-merge with neighbors.
    pub enabled: bool,
    /// The pane's left column is a neighbor's right border. A `Padded` title keeps its row off
    /// that column; a capped title instead draws its left cap there so the chip stays aligned
    /// with the border below (see `seam_left_bg`).
    pub left_seam: bool,
    /// Title background of the same-row neighbor sharing the left seam cell, if any. A capped
    /// left cap paints its off (left) half in this color so the shared cell reads as a split
    /// junction between the two titlebars. `None` when the neighbor shows a border there (a
    /// taller pane above the seam) - the cap falls back to the backdrop and sits on the border.
    pub seam_left_bg: Option<Paint>,
    /// Title background of the same-row neighbor sharing the right seam cell, if any. Mirrors
    /// `seam_left_bg` for the right cap so either side of a seam renders the same split.
    pub seam_right_bg: Option<Paint>,
    /// Dividers mode is carrying this pane's border/integrated title on the horizontal divider
    /// above it, so the Frame must not also paint a header row below that divider.
    pub title_on_divider: bool,
    /// The pane's top row is a merged seam shared with the tile above it, so its border/integrated
    /// title is painted by `view::render` as a strip above every tile instead of by the Frame.
    pub title_on_seam: bool,
}

impl PaneMerge {
    /// The pane's border/integrated title is painted outside its own Frame - on a dividers-mode
    /// divider or on a merged seam - so the Frame must not also paint a header row.
    fn title_outside_frame(self) -> bool {
        self.title_on_divider || self.title_on_seam
    }
}

fn pane_icon(ctx: &Context<AppRoot>, pane: &Pane) -> &'static str {
    ctx.state
        .config
        .pane_title_icon(pane.fullscreen, pane.floating, pane.pinned)
}

fn icon_lead(icon: &str) -> String {
    if icon.is_empty() {
        String::new()
    } else {
        format!("{icon}  ")
    }
}

/// A title as spans: `lead` (the icon and its gap), then the title.
fn title_spans(lead: &str, title: &str) -> Vec<Span> {
    let mut spans = Vec::with_capacity(2);
    if !lead.is_empty() {
        spans.push(Span::new(lead.to_owned()));
    }
    spans.push(Span::new(title.to_owned()));
    spans
}

/// The one recording status a title row ends with: a single dot, then a steady label naming what
/// records. `● REC` while the pane records and `● UI REC` while the title carries this UI's
/// recording; a fullscreen pane also counts the pane recordings it covers, `● REC + 1 PANE` or
/// `● UI + 1 PANE REC`, and one covering recordings while it has neither says `● 1 PANE REC`, so
/// it never reads as recording itself. `color` is the marker's colour, from
/// [`crate::ops::theme::recording_marker_color`].
///
/// The dot blinks by giving way to blanks of its own width, so the label never moves, and a mark
/// just made highlights it.
fn title_recording_spans(ctx: &Context<AppRoot>, pane: &Pane, color: Color) -> Option<Vec<Span>> {
    let ui = super::ui_recording_chip(&ctx.state) == Some(super::UiRecordingChip::Title(pane.id));
    let own = usize::from(PaneContent::resolve(&ctx.state, pane).recording());
    let covered = covered_recordings(&ctx.state, pane);
    let panes = |n: usize| {
        if n == 1 {
            "1 PANE".to_string()
        } else {
            format!("{n} PANES")
        }
    };
    let label = match (ui, own + covered, own, covered) {
        (true, 0, _, _) => "UI REC".to_string(),
        (true, others, _, _) => format!("UI + {} REC", panes(others)),
        (false, _, 1, 0) => "REC".to_string(),
        (false, _, 1, covered) => format!("REC + {}", panes(covered)),
        (false, 0, _, _) => return None,
        (false, _, _, covered) => format!("{} REC", panes(covered)),
    };
    let marked = ctx.state.recording_mark_blink.pane == Some(pane.id);
    let dot = if recording_dot_off_phase(&ctx.state) && !marked {
        let icon = ctx.state.config.recording_icon();
        Span::new(" ".repeat(unicode_width::UnicodeWidthStr::width(icon)))
    } else {
        recording_dot_span(ctx, pane, color)
    };
    Some(vec![
        dot,
        Span::new(format!(" {label}")).style(Style::new().fg(color).bold()),
    ])
}

/// Append the recording status to a title row's `spans`, which hold the badge if there is one: set
/// off from the badge by ` · `, or by `lead` when nothing precedes it, as the title mode lays it
/// out.
fn push_title_status(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    color: Color,
    spans: &mut Vec<Span>,
    lead: &'static str,
) {
    push_agent_links(ctx, pane, spans, lead);
    if let Some(status) = title_recording_spans(ctx, pane, color) {
        let gap = if spans.is_empty() { lead } else { " · " };
        if !gap.is_empty() {
            spans.push(Span::new(gap));
        }
        spans.extend(status);
    }
}

/// Role colour a pane breathes with while the pointer hovers a link naming its agent.
pub(crate) const LINK_HOVER_COLOR: BadgeColor = BadgeColor::Accent;

/// The agent's name and the requests between this pane's agents and others: `Codex 2 →2 ←1`,
/// `→2` asked and waiting, `←1` asked of it. The name shows once the session runs more than one
/// agent, the only time it has to tell them apart.
fn agent_links_text(ctx: &Context<AppRoot>, pane: &Pane) -> Option<String> {
    use super::vocabulary::{ANSWERING, ASKING};
    let name = super::agent_requests::title_name(&ctx.state, pane);
    let links = super::agent_requests::pane_links(&ctx.state, pane);
    let marks = name
        .into_iter()
        .chain(
            [(ASKING, links.asking), (ANSWERING, links.answering)]
                .into_iter()
                .filter(|(_, count)| *count > 0)
                .map(|(mark, count)| format!("{mark}{count}")),
        )
        .collect::<Vec<_>>();
    (!marks.is_empty()).then(|| marks.join(" "))
}

/// Append the agent name and request marks to a title row's `spans`.
fn push_agent_links(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    spans: &mut Vec<Span>,
    lead: &'static str,
) {
    let Some(marks) = agent_links_text(ctx, pane) else {
        return;
    };
    let gap = if spans.is_empty() { lead } else { " " };
    if !gap.is_empty() {
        spans.push(Span::new(gap));
    }
    spans.push(Span::new(marks));
}

/// What ends a title row: the pane's badge, preformatted by the layout, agent handle/request marks,
/// then the recording marker.
///
/// Kept apart from the title so the title alone truncates: the marker always shows whole at the end
/// of the row, since a recording must never be invisible. When the pane's agents have a request,
/// clicking the handle/marks group opens Agent conversations on its most recent request.
fn title_trailer(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    badge: Option<String>,
    style: Style,
    marker: Color,
) -> Option<Element> {
    let agent_links = agent_links_text(ctx, pane);
    let request_id = agent_links
        .as_ref()
        .and_then(|_| crate::ops::links::most_recent_request_for_pane(&ctx.state, pane));
    if let (Some(marks), Some(request_id)) = (agent_links, request_id) {
        let mut row = HStack::new().width(Length::Auto).height(Length::Px(1));
        if let Some(badge) = badge {
            row = row.child(Text::new(badge).style(style).height(Length::Px(1)));
        }
        row = row.child(Text::new(" ").style(style).height(Length::Px(1)));
        row = row.child(
            MouseRegion::new()
                .disabled(pane.closing)
                .capture_click(true)
                .hover_style(style.underline())
                .on_click(
                    ctx.link()
                        .callback(move |_| Msg::OpenAgentRequest(request_id.clone())),
                )
                .child(Text::new(marks).style(style).height(Length::Px(1))),
        );
        if let Some(status) = title_recording_spans(ctx, pane, marker) {
            let mut rec = Vec::with_capacity(status.len() + 1);
            rec.push(Span::new(" · "));
            rec.extend(status);
            row = row.child(Text::from_spans(rec).style(style).height(Length::Px(1)));
        }
        return Some(row.into());
    }
    let mut spans: Vec<Span> = badge.into_iter().map(Span::new).collect();
    push_title_status(ctx, pane, marker, &mut spans, " ");
    (!spans.is_empty()).then(|| {
        Text::from_spans(spans)
            .style(style)
            .height(Length::Px(1))
            .into()
    })
}

/// Right-hand border label for `PaneTitlebarMode::Border`: badge, clickable agent handle/request
/// marks, and recording status.
fn border_title_right_label(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    badge: Option<&str>,
    marker: Color,
) -> Option<FrameLabel> {
    let mut right = FrameLabel::empty();
    if let Some(badge) = badge {
        right = right.push(badge);
    }
    if let Some(marks) = agent_links_text(ctx, pane) {
        if !right.is_empty() {
            right = right.push(" ");
        }
        let mut marks_label = FrameLabel::new(marks);
        if !pane.closing
            && let Some(request_id) =
                crate::ops::links::most_recent_request_for_pane(&ctx.state, pane)
        {
            marks_label = marks_label.hover_style(Style::new().underline()).on_click(
                ctx.link()
                    .callback(move |_| Msg::OpenAgentRequest(request_id.clone())),
            );
        }
        right = right.push(marks_label);
    }
    if let Some(status) = title_recording_spans(ctx, pane, marker) {
        if !right.is_empty() {
            right = right.push(" · ");
        }
        right = right.push(status);
    }
    (!right.is_empty()).then_some(right)
}

/// A title that sizes to its text, followed by its trailer. Used where the title is drawn over a
/// border line, which it must not paint past; the title truncates before the trailer does.
fn inline_title(title: Text, trailer: Option<Element>) -> Element {
    let title = title.overflow(Overflow::Ellipsis).height(Length::Px(1));
    match trailer {
        None => title.into(),
        Some(trailer) => HStack::new()
            .height(Length::Px(1))
            .child(title)
            .child(trailer)
            .into(),
    }
}

fn rich_title(spans: Vec<Span>) -> RichText {
    spans.into_iter().fold(RichText::new(), RichText::span)
}

/// The dot that marks a recorded pane, or a fullscreen pane covering a recording, in `color`. It
/// blinks on the calm pulse phase while the pulse chain runs, and holds steady whenever motion is
/// off. A mark just made highlights it for a moment.
fn recording_dot(ctx: &Context<AppRoot>, pane: &Pane, color: Color) -> Option<Span> {
    let own = PaneContent::resolve(&ctx.state, pane).recording();
    if !own && !covers_a_recording(&ctx.state, pane) {
        return None;
    }
    Some(recording_dot_span(ctx, pane, color))
}

/// The recording dot in `pane`'s chrome, styled for its blink and for a mark just made.
fn recording_dot_span(ctx: &Context<AppRoot>, pane: &Pane, color: Color) -> Span {
    let style = Style::new().fg(color);
    let style = if ctx.state.recording_mark_blink.pane == Some(pane.id) {
        style.reverse().bold()
    } else if recording_dot_off_phase(&ctx.state) {
        style.dim()
    } else {
        style
    };
    Span::new(ctx.state.config.recording_icon()).style(style)
}

/// Whether the recording dot is in the off half of its blink: the calm pulse phase, while the pulse
/// chain runs with motion on.
pub(crate) fn recording_dot_off_phase(state: &crate::state::State) -> bool {
    let animations = state.config.animations;
    state.alert_pulse_armed
        && state.alert_pulse_calm_phase
        && animations.enabled
        && animations.focus_chrome
}

/// Whether a pane's own chrome can carry its recording dot: in its title, or in the top-right corner
/// of its border when titles are hidden. Without either, only its workspace tab can show it.
pub(crate) fn pane_chrome_shows_recording(config: &PaneConfig) -> bool {
    config.show_titles || config.border_mode.draws_frames()
}

/// Whether `pane` is fullscreen over another pane's recording. A fullscreen pane covers the whole
/// screen, the workbar's tabs included, so its own chrome is the only place left to mark any other
/// recording in the session.
pub(crate) fn covers_a_recording(state: &crate::state::State, pane: &Pane) -> bool {
    covered_recordings(state, pane) > 0
}

/// How many other panes' recordings `pane` covers by being fullscreen.
fn covered_recordings(state: &crate::state::State, pane: &Pane) -> usize {
    if !pane.fullscreen || pane.closing {
        return 0;
    }
    state
        .current()
        .workspaces
        .iter()
        .flat_map(|workspace| &workspace.panes)
        .filter(|other| other.id != pane.id && other.terminal.recording && !other.closing)
        .count()
}

/// The fullscreen pane covering `workspace`, if any.
pub(crate) fn fullscreen_pane(workspace: &Workspace) -> Option<&Pane> {
    workspace
        .panes
        .iter()
        .find(|pane| pane.fullscreen && !pane.closing)
}

pub(crate) fn title_cap_style(ctx: &Context<AppRoot>) -> CapStyle {
    ctx.state
        .config
        .effective_cap_style(ctx.state.config.pane.title_style)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneKind {
    Tiled,
    Spatial,
    Floating,
    Fullscreen,
    Popup,
    Scratch,
}

impl PaneKind {
    pub(crate) fn desktop_effects(self, ctx: &Context<AppRoot>, pane: &Pane) -> bool {
        let floating = match self {
            Self::Floating | Self::Popup | Self::Spatial => true,
            Self::Scratch => pane.floating,
            Self::Tiled | Self::Fullscreen => false,
        };
        animation::desktop_pane_effects(ctx, floating)
    }

    fn is_special(self) -> bool {
        matches!(self, Self::Floating | Self::Popup | Self::Scratch)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PaneFrameChrome {
    pub show_border: bool,
    pub centered_border: bool,
    pub border_style: BorderStyle,
    /// The border glyphs' colour: `frame_fg` with any breathing alert's transform on it. Anything
    /// that draws in the border's colour should use this rather than `frame_fg` alone.
    pub frame_fg_style: Style,
    pub frame_bg: Paint,
    pub frame_style: Style,
    pub border_gradient: Option<tui_lipan::ColorGradient>,
}

pub(super) fn pane_frame_chrome(
    ctx: &Context<AppRoot>,
    content: PaneContent<'_>,
    effective_focus: Option<PaneId>,
    kind: PaneKind,
) -> PaneFrameChrome {
    let pane = content.tile;
    let pane_config = ctx.state.pane_config_for(pane.id);
    let theme = &ctx.state.theme;
    let focused = effective_focus == Some(pane.id);
    let border_mode = pane_config.border_mode;
    let show_border =
        border_mode.draws_frames() || (kind.is_special() && pane_config.keep_special_borders);
    let styles = &ctx.state.config.pane;
    let border = match kind {
        PaneKind::Fullscreen => styles.fullscreen_border_style,
        PaneKind::Scratch => styles.scratch_border_style,
        PaneKind::Floating | PaneKind::Popup => styles.float_border_style,
        PaneKind::Tiled | PaneKind::Spatial => styles.border_style,
    };
    // A standard Frame may replace its glyphs with a pixel outline joined to the heading.
    // Request literal box drawing for terminal-style panes, including the scale overlay.
    let desktop = kind.desktop_effects(ctx, pane);
    let border_style = if !desktop && animation::desktop_effects(ctx) {
        BorderStyle::Custom {
            glyphs: border.cell_glyphs(),
        }
    } else {
        border.to_border_style()
    };
    let mode_color = (focused
        && kind != PaneKind::Popup
        && ctx.state.focused_pane_target() == Some((pane.id, kind == PaneKind::Scratch)))
    .then(|| animation::mode_border_color(ctx))
    .flatten();
    let link_hovered = !matches!(kind, PaneKind::Scratch | PaneKind::Popup)
        && ctx.state.hovered_link_target() == Some(pane.id);
    let alert = (border_mode.draws_frames() && mode_color.is_none())
        .then(|| {
            if link_hovered {
                Some((crate::state::PaneAlert::Working, LINK_HOVER_COLOR))
            } else {
                pane_border_alert(
                    pane,
                    focused,
                    &ctx.state.config.pane,
                    &ctx.state.agent_attention,
                )
            }
        })
        .flatten();
    let alert_pulses = alert.is_some_and(|(state, color)| {
        if link_hovered {
            let animations = ctx.state.config.animations;
            ctx.state.alert_pulse_armed
                && animations.enabled
                && animations.focus_chrome
                && crate::ops::theme::pane_frame_alert_can_pulse(theme, color)
        } else {
            pane_alert_breathes(state, pane, focused)
                && pane_alert_pulses(
                    theme,
                    color,
                    &ctx.state.config.pane,
                    ctx.state.alert_pulse_armed,
                    ctx.state.config.animations,
                )
        }
    });
    let alert_calm = !link_hovered && alert.is_some_and(|(state, _)| state.is_calm());
    // Another client carrying the pane, or a drag from another application over it: either way the
    // border says this pane is where a drag lands.
    let carried_by_other_client = !matches!(kind, PaneKind::Scratch | PaneKind::Popup)
        && ctx
            .state
            .current()
            .remote_drag
            .is_some_and(|drag| drag.pane_id == pane.id)
        || ctx.state.drag_and_drop.hovered.is_some_and(|hovered| {
            hovered.pane_id == pane.id
                && hovered.local == matches!(kind, PaneKind::Scratch | PaneKind::Popup)
        });
    // A breathing border is drawn at its peak colour and moved toward its trough by a pulse
    // anchored where the chain's beat is, so its colour is a function of the clock, as the content
    // tint's is. The chain's turns never retarget it, so it cannot lag them, fall out of step with
    // the tint, or depart from whatever colour it happened to hold when it started alerting.
    let breath = alert.filter(|_| alert_pulses).and_then(|(_, color)| {
        animation::alert_chrome_pulse(ctx, alert_calm).map(|amount| {
            ColorTransform::tint(
                crate::ops::theme::pane_frame_alert_trough(theme, color),
                amount,
            )
        })
    });
    let frame_fg_target = mode_color.unwrap_or_else(|| {
        pane_frame_foreground_target(
            theme,
            alert,
            carried_by_other_client,
            focused,
            ctx.state.config.pane.highlight_focused_border,
        )
    });
    // A breathing border's colour lives entirely in its pulse, over a fixed peak, and its chrome
    // fade is not asked for while it breathes, so the animation registry lets it go. When the alert
    // clears, the fade comes back new at the colour the border has now and the border snaps there,
    // as the content tint does, rather than fading out from a peak that was never on screen.
    let frame_fg_style = match breath {
        Some(breath) => Style::new().fg(frame_fg_target).transform_fg(breath),
        None => Style::new().fg(animation::chrome_color(
            ctx,
            pane,
            ChromeSlot::FrameFg,
            frame_fg_target,
        )),
    };
    let frame_fg_style = if mode_color.is_some() {
        frame_fg_style.transform_fg(animation::mode_border_pulse(ctx))
    } else {
        frame_fg_style
    };
    let frame_bg_target = crate::ops::theme::pane_frame_background(
        theme,
        focused,
        ctx.state.config.pane.highlight_focused_background,
    );
    let frame_bg = animation::chrome_color(ctx, pane, ChromeSlot::FrameBg, frame_bg_target);
    let exited = content.exited();
    let frame_style = if exited {
        frame_fg_style.bg(frame_bg).dim()
    } else {
        frame_fg_style.bg(frame_bg)
    };
    let use_gradient = focused
        && ctx.state.config.pane.highlight_focused_border
        && border_mode == crate::pane::chrome::PaneBorderMode::Separate
        && mode_color.is_none()
        && alert.is_none()
        && !carried_by_other_client
        && !exited;
    let border_gradient = theme
        .extension::<crate::state::RoziChrome>()
        .and_then(|chrome| chrome.pane_focus_gradient)
        .filter(|_| use_gradient && crate::platform::ansi::supports_truecolor());
    PaneFrameChrome {
        centered_border: desktop
            && border_mode == PaneBorderMode::Separate
            && (kind == PaneKind::Tiled || (kind == PaneKind::Scratch && !pane.floating)),
        border_gradient,
        show_border,
        border_style,
        frame_fg_style,
        frame_bg,
        frame_style,
    }
}

/// The screen resolves default cells (and usually ANSI black) to the target immediately.
/// Paint them with the same fade as the border and the gaps left by wrapped wide glyphs.
/// Captures and OSC queries keep the actual palette throughout.
#[derive(Debug)]
struct PaneBackgroundFade {
    target: TerminalColor,
    paint: Paint,
}

impl CellEffect for PaneBackgroundFade {
    fn apply(&self, _: &mut EffectCell, _: &EffectContext) {}

    fn prepare(&self, _: &EffectPrepareContext) -> Option<Box<dyn PreparedCellEffect>> {
        // Resolve the frame's animation handle once per paint, including paint-only ticks.
        let current = terminal_color(self.paint.flatten_over(self.target.into()))?;
        if current == self.target {
            return None;
        }
        Some(Box::new(PreparedPaneBackground {
            target: self.target,
            current,
        }))
    }
}

#[derive(Debug)]
struct PreparedPaneBackground {
    target: TerminalColor,
    current: TerminalColor,
}

impl PreparedCellEffect for PreparedPaneBackground {
    fn apply(&self, cell: &mut EffectCell, _: &EffectContext) {
        if cell.bg() == self.target {
            cell.set_bg(self.current);
        }
    }
}

fn pane_scrollbar_variant(border_mode: PaneBorderMode, kind: PaneKind) -> ScrollbarVariant {
    if border_mode.merges_frames() && kind != PaneKind::Spatial {
        ScrollbarVariant::Standalone
    } else {
        ScrollbarVariant::Integrated
    }
}

/// The configured attention state this pane currently draws. Configured-off states deliberately
/// fall through, so disabling a state can still expose another enabled alert.
/// The alert a pane draws, as the state that raised it plus its configured colour. The state is
/// carried alongside the colour because the colour is user-configurable and so cannot identify it:
/// `finished = "error"` would otherwise be indistinguishable from a blocked pane, and the two
/// breathe at different rates.
pub(crate) fn pane_alert(
    pane: &Pane,
    focused: bool,
    config: &PaneConfig,
    attention: &crate::state::AgentAttention,
) -> Option<(crate::state::PaneAlert, BadgeColor)> {
    if pane.closing
        || matches!(pane.terminal.status, ManagedTerminalStatus::Exited(_))
        || config.alert_border == AlertMode::Off
    {
        return None;
    }
    use crate::state::PaneAlert;
    let colors = config.alert_colors;
    let osc_attention = pane.unseen_program_status();
    // Working/idle are live conditions the focused pane already shows in its own content, so
    // marking its border would only restate what is on screen and would never clear on its own.
    // An agent's blocked state stays lit on the focused pane, since answering the agent clears it;
    // [`pane_alert_breathes`] holds it still there, and anywhere once the user has acted on it.
    // Only what the pane shows marks its border: a conversation its program keeps behind the one
    // on screen can only be reached through its row. A bare `rozi status blocked` names no agent
    // to answer, so it stays a live condition until the producer clears it.
    // Error and finished are latches, raised for news the
    // user has not read yet, and they stay lit on the focused pane until an input answers them
    // (`acknowledge_pane_if_attended`). A failure can last as long as its thread stays loaded, so
    // a live error mark would come back every time focus left the pane.
    [
        (
            PaneAlert::Blocked,
            (pane.awaits_input_on_screen() && (!focused || pane.terminal.has_agent()))
                || osc_attention == Some(tui_lipan::ProgramStatusState::Blocked),
            colors.blocked,
        ),
        (PaneAlert::Error, pane.error_unseen(), colors.error),
        (
            PaneAlert::Finished,
            pane.finished_unseen(attention),
            colors.finished,
        ),
        (
            PaneAlert::Working,
            !focused && pane.terminal.is_working(),
            colors.working,
        ),
        (
            PaneAlert::Idle,
            !focused && pane.reads_idle(attention),
            colors.idle,
        ),
    ]
    .into_iter()
    .find_map(|(alert, active, color)| Some((alert, active.then_some(color).flatten()?)))
}

/// Whether `alert` breathes on `pane`. A blocked pane holds its alert still while it is focused,
/// since the prompt is in front of the user and a pulse beside it would only distract, and once the
/// user has acted on it, since it still waits but is no longer news.
pub(crate) fn pane_alert_breathes(
    alert: crate::state::PaneAlert,
    pane: &Pane,
    focused: bool,
) -> bool {
    !(alert == crate::state::PaneAlert::Blocked && (focused || pane.blocked_seen()))
}

/// The alert a pane draws on its border: [`pane_alert`], unless the configured paint leaves the
/// border out.
pub(crate) fn pane_border_alert(
    pane: &Pane,
    focused: bool,
    config: &PaneConfig,
    attention: &crate::state::AgentAttention,
) -> Option<(crate::state::PaneAlert, BadgeColor)> {
    if !config.alert_paint.paints_border() {
        return None;
    }
    pane_alert(pane, focused, config, attention)
}

/// Whether a visible pane shows an alert that can breathe: on a frame it draws, or as a tint over
/// its content. Other workspaces are represented by tab markers, and divider-only/none modes have
/// no per-pane frame to animate, though the content tint still has the terminal to cover.
pub(crate) fn has_pane_alert(state: &crate::state::State) -> bool {
    let config = &state.active_pane_config();
    let frames = config.border_mode.draws_frames() && config.alert_paint.paints_border();
    if !frames && !config.alert_paint.paints_content() {
        return false;
    }
    let workspace = state.active_workspace_ref();
    let focused = workspace.focused_pane.or(state.current().focused_pane);
    workspace.panes.iter().any(|pane| {
        pane_alert(
            pane,
            focused == Some(pane.id),
            config,
            &state.agent_attention,
        )
        .is_some()
    })
}

/// Whether `color` can wash over pane content. Only truecolor can: a palette colour would have to
/// be blended through a stand-in RGB value, repainting the pane in colours that are not the user's.
pub(crate) fn pane_content_alert_can_tint(theme: &Theme, color: BadgeColor) -> bool {
    crate::ops::theme::chrome_color_animates(crate::ops::theme::pane_frame_alert_foreground(
        theme, color,
    ))
}

/// The tint this pane's alert lays over its content: the colour, and how strongly it covers the
/// text and background. `None` when the configured paint leaves the content out.
///
/// A breathing alert reads the shared registry pulse for its rate, which fades between
/// [`ALERT_CONTENT_TINT`] and nothing on the border's beat. A static alert, a pulse that cannot run,
/// and the stretch before the chain's first turn all hold at the peak, as the border does.
///
/// [`ALERT_CONTENT_TINT`]: crate::layout::anim::ALERT_CONTENT_TINT
fn pane_content_alert_tint(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    focused: bool,
) -> Option<(Color, EffectAmount)> {
    let link_hovered = ctx.state.hovered_link_target() == Some(pane.id);
    let config = &ctx.state.config.pane;
    let animations = ctx.state.config.animations;
    let (color, pulses, calm) = if link_hovered {
        (
            LINK_HOVER_COLOR,
            animations.enabled && animations.focus_chrome,
            false,
        )
    } else {
        if !config.alert_paint.paints_content() {
            return None;
        }
        let (alert, color) = pane_alert(pane, focused, config, &ctx.state.agent_attention)?;
        let pulses = config.alert_border == AlertMode::Pulse
            && animations.enabled
            && animations.focus_chrome
            && pane_alert_breathes(alert, pane, focused);
        (color, pulses, alert.is_calm())
    };
    let theme = &ctx.state.theme;
    if !pane_content_alert_can_tint(theme, color) {
        return None;
    }
    let target = crate::ops::theme::pane_frame_alert_foreground(theme, color);
    let amount = pulses
        .then(|| animation::alert_tint_pulse(ctx, calm))
        .flatten()
        .unwrap_or(EffectAmount::from(crate::layout::anim::ALERT_CONTENT_TINT));
    Some((target, amount))
}

/// The opacity an unfocused pane's content fades to, as an amount that eases when focus moves.
/// `None` while `unfocused_dim` is off. Text eases; a picture takes the end value at once, since
/// following the amount would re-encode it on every frame.
///
/// A pane with an alert keeps its full strength, since it is asking to be looked at. So does any
/// pane under a dialog's or the scratchpad's backdrop, because the dims never compound.
fn pane_unfocused_dim(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    focused: bool,
    kind: PaneKind,
) -> Option<EffectAmount> {
    let config = &ctx.state.config.pane;
    let dim = ctx
        .state
        .unfocused_dim_preview()
        .unwrap_or(config.unfocused_dim);
    if dim <= 0.0 {
        return None;
    }
    let (workspace_dimmed, dialog_open) = ctx.state.dim_targets.get();
    let under_backdrop = ctx.state.dialog_owns_backdrop()
        || match kind {
            PaneKind::Scratch => dialog_open,
            _ => workspace_dimmed,
        };
    let dimmed = !focused
        && !under_backdrop
        && ctx.state.hovered_link_target() != Some(pane.id)
        && pane_alert(pane, focused, config, &ctx.state.agent_attention).is_none();
    Some(ctx.animated_amount(
        pane.keys.content_dim.clone(),
        if dimmed { 1.0 - dim } else { 1.0 },
        animation::focus_chrome_transition_config(ctx),
    ))
}

fn pane_alert_pulses(
    theme: &Theme,
    color: BadgeColor,
    config: &PaneConfig,
    armed: bool,
    animations: crate::layout::anim::WindowAnimationConfig,
) -> bool {
    config.alert_border == AlertMode::Pulse
        && armed
        && animations.enabled
        && animations.focus_chrome
        && crate::ops::theme::pane_frame_alert_can_pulse(theme, color)
}

fn pane_frame_foreground_target(
    theme: &Theme,
    alert: Option<(crate::state::PaneAlert, BadgeColor)>,
    carried_by_other_client: bool,
    focused: bool,
    highlight_focused_border: bool,
) -> Color {
    match alert {
        Some((_, color)) => crate::ops::theme::pane_frame_alert_foreground(theme, color),
        None if carried_by_other_client => theme.status.info,
        None => crate::ops::theme::pane_frame_foreground(theme, focused, highlight_focused_border),
    }
}

fn pane_title_fill(theme: &Theme, focused: bool) -> Color {
    if focused {
        crate::ops::theme::pane_focus_color(theme)
    } else {
        theme.surface.element
    }
}

/// Animate toward the same fill used to choose the label's contrast.
pub(crate) fn pane_title_bg(ctx: &Context<AppRoot>, pane: &Pane, focused: bool) -> Paint {
    let target = pane_title_fill(&ctx.state.theme, focused);
    animation::chrome_color(ctx, pane, ChromeSlot::TitleBg, target)
}

/// Whether `pane` has another tile immediately above it across the vertical tile gap, so its
/// border/integrated title has to leave the Frame: onto the divider in dividers mode (gap `1`), or
/// onto the shared seam row in merged mode (gap `-1`, where the tiles overlap by a row).
pub(crate) fn pane_has_tile_above(placements: &[PanePlacement], pane: PaneId, gap: f32) -> bool {
    let Some(rect) = placements
        .iter()
        .find(|placement| placement.id == pane)
        .map(|placement| placement.rect)
    else {
        return false;
    };
    let eps = 1.5;
    placements.iter().any(|other| {
        if other.id == pane {
            return false;
        }
        let other_bottom = other.rect.y + other.rect.h;
        (rect.y - (other_bottom + gap)).abs() < eps
            && other.rect.x < rect.x + rect.w - eps
            && rect.x < other.rect.x + other.rect.w - eps
    })
}

/// Only the screen and its metadata come from the linked session. The tile owns layout,
/// widget keys, focus, selection and every callback ID, even when its source is disconnected.
#[derive(Clone, Copy)]
pub(super) struct PaneContent<'a> {
    tile: &'a Pane,
    pub pane: &'a Pane,
    pub session: &'a Attachment,
    pub unavailable: Option<&'static str>,
}

impl<'a> PaneContent<'a> {
    pub fn resolve(state: &'a State, tile: &'a Pane) -> Self {
        let source = tile.linked.as_ref().map(|link| state.linked_screen(link));
        let (session, pane, unavailable) = match source {
            None => (state.current(), tile, None),
            Some(Ok((_, session, pane))) => (session, pane, None),
            Some(Err(reason)) => (state.current(), tile, Some(reason)),
        };
        Self {
            tile,
            pane,
            session,
            unavailable,
        }
    }

    fn recording(self) -> bool {
        !self.tile.closing && self.pane.terminal.recording
    }

    fn exited(self) -> bool {
        matches!(self.pane.terminal.status, ManagedTerminalStatus::Exited(_))
    }

    pub fn linked_badge(self, state: &State) -> Option<String> {
        self.tile.linked.as_ref()?;
        let session = if self.unavailable.is_some() {
            self.tile.titlebar_title(false)
        } else {
            state.linked_session_label(self.session)
        };
        let origin = format!("from {session}");
        if self.unavailable.is_none()
            && self.pane.terminal.is_running()
            && !LinkedWorkspace::can_type(self.session, self.pane)
        {
            return Some(format!("Read-only · {origin}"));
        }
        Some(origin)
    }

    /// Only panes held open after exit need an exit code in the title.
    fn status_title(self) -> String {
        if self.unavailable.is_some()
            && let Some(link) = &self.tile.linked
        {
            return format!("Pane {}", link.pane_id);
        }
        self.pane.status_title(self.session.remote_target.is_some())
    }
}

/// The tile's source, placement or the client borrowing its size.
fn pane_badge(ctx: &Context<AppRoot>, content: PaneContent<'_>) -> Option<String> {
    let pane = content.tile;
    let tearing_off = ctx.state.moving_pane.is_some_and(|session| {
        session.id == pane.id
            && session.outside_window
            && !ctx.state.scratch_visible
            && ctx.host().supports_windows()
            && crate::ops::window::can_tear_off_pane(&ctx.state, pane.id)
    });
    let place = if tearing_off {
        Some("↗ new window")
    } else if pane.fullscreen {
        Some("fullscreen")
    } else if pane.pinned {
        Some("pinned")
    } else if pane.floating {
        Some("floating")
    } else {
        None
    };
    if let Some(origin) = content.linked_badge(&ctx.state) {
        return Some(match place {
            Some(place) => format!("{origin} · {place}"),
            None => origin,
        });
    }
    let borrowed = pane
        .terminal
        .borrowed
        .as_ref()
        .filter(|_| !pane.closing)
        .map(|borrowed| format!("{} · {}×{}", borrowed.by, borrowed.cols, borrowed.rows));
    match (place, borrowed) {
        (Some(place), Some(borrowed)) => Some(format!("{place} · {borrowed}")),
        (place, borrowed) => borrowed.or(place.map(str::to_owned)),
    }
}

/// Text and colors for a pane titlebar that is drawn outside the pane's own Frame - on a
/// dividers-mode divider or on a merged seam. Derived exactly like the in-frame header in
/// `pane_element`, so a title looks the same wherever it ends up being painted.
struct TitleParts {
    icon: &'static str,
    badge: Option<String>,
    title: String,
    title_bg: Paint,
    frame_bg: Paint,
    fill_style: Style,
    text_style: Style,
    marker: Color,
}

fn title_parts(ctx: &Context<AppRoot>, pane: &Pane, focused_pane: Option<PaneId>) -> TitleParts {
    let pane_config = ctx.state.pane_config_for(pane.id);
    let theme = &ctx.state.theme;
    let id = pane.id;
    let titlebar = pane_config.titlebar;
    let focused = focused_pane == Some(id);
    let titlebar_focused = focused && ctx.state.config.pane.highlight_focused_titlebar;
    let icon = pane_icon(ctx, pane);
    let content = PaneContent::resolve(&ctx.state, pane);
    let badge = pane_badge(ctx, content);
    let title = content.status_title();

    let title_bar_bg_target = pane_title_fill(theme, titlebar_focused);
    let frame_bg_target = crate::ops::theme::pane_frame_background(
        theme,
        focused,
        ctx.state.config.pane.highlight_focused_background,
    );
    let title_fg_background = if titlebar.fills_strip() {
        title_bar_bg_target
    } else {
        frame_bg_target
    };
    let title_fg_default = if titlebar.fills_strip() {
        crate::ops::theme::pane_title_foreground(theme, titlebar_focused, title_fg_background)
    } else {
        crate::ops::theme::pane_border_title_foreground(
            theme,
            titlebar_focused,
            title_fg_background,
        )
    };
    let title_bar_fg = animation::chrome_color(ctx, pane, ChromeSlot::TitleFg, title_fg_default);
    let title_bg = pane_title_bg(ctx, pane, titlebar_focused);
    let text_style = if titlebar_focused {
        Style::new()
            .fg(title_bar_fg)
            .bold()
            .contrast_policy(ContrastPolicy::Off)
    } else {
        Style::new()
            .fg(title_bar_fg)
            .contrast_policy(ContrastPolicy::Off)
    };
    TitleParts {
        icon,
        badge,
        title,
        title_bg,
        frame_bg: animation::chrome_color(ctx, pane, ChromeSlot::FrameBg, frame_bg_target),
        fill_style: Style::new()
            .bg(title_bg)
            .contrast_policy(ContrastPolicy::Off),
        text_style,
        marker: crate::ops::theme::recording_marker_color(
            theme,
            title_fg_background,
            title_fg_default,
        ),
    }
}

/// Cap glyphs paint the titlebar surface, so terminal text attributes beneath a floating pane
/// must not change their color or shape.
fn title_cap_glyph_style(title_bg: Paint, cap_bg: Paint) -> Style {
    Style {
        bold: Some(false),
        dim: Some(false),
        italic: Some(false),
        underline: Some(false),
        reverse: Some(false),
        strikethrough: Some(false),
        ..Style::new()
    }
    .fg(title_bg)
    .bg(cap_bg)
    .contrast_policy(ContrastPolicy::Off)
}

/// The filled title strip shared by the integrated, inset, and divider layouts: `Padded` is a flush
/// band with blank side padding, while the cap styles paint the titlebar color as end caps over
/// `cap_bg` so the row reads as a pill.
fn filled_title_row(
    fill_style: Style,
    caps: Option<(char, char)>,
    title_bg: Paint,
    cap_bg: Paint,
    title_text: Element,
    badge_text: Option<Element>,
) -> Element {
    match caps {
        None => {
            let mut row = HStack::new()
                .style(fill_style)
                .padding((0, 1))
                .width(Length::Flex(1))
                .height(Length::Px(1))
                .child(title_text);
            if let Some(badge_text) = badge_text {
                row = row.child(badge_text);
            }
            row.into()
        }
        Some((left, right)) => {
            let cap_style = title_cap_glyph_style(title_bg, cap_bg);
            let cap = |glyph: char| {
                Text::new(String::from(glyph))
                    .style(cap_style)
                    .width(Length::Px(1))
                    .height(Length::Px(1))
            };
            // No horizontal padding here: the caps themselves stand in for the side padding.
            let mut middle = HStack::new()
                .style(fill_style)
                .width(Length::Flex(1))
                .height(Length::Px(1))
                .child(title_text);
            if let Some(badge_text) = badge_text {
                middle = middle.child(badge_text);
            }
            HStack::new()
                .width(Length::Flex(1))
                .height(Length::Px(1))
                .child(cap(left))
                .child(middle)
                .child(cap(right))
                .into()
        }
    }
}

/// Title content drawn into a horizontal divider above `pane` in dividers mode.
///
/// `border` embeds the icon and title in the line (like a Frame border header). `integrated`
/// fills the whole divider row with the titlebar strip, replacing the line.
pub(crate) fn divider_title_element(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    focused_pane: Option<PaneId>,
) -> Option<Element> {
    let pane_config = ctx.state.pane_config_for(pane.id);
    if !pane_config.show_titles {
        return None;
    }
    let titlebar = pane_config.titlebar;
    if !matches!(
        titlebar,
        PaneTitlebarMode::Border | PaneTitlebarMode::Integrated
    ) {
        return None;
    }

    let TitleParts {
        icon,
        badge,
        title,
        title_bg: title_bar_bg,
        frame_bg,
        fill_style: title_bar_fill_style,
        text_style,
        marker,
    } = title_parts(ctx, pane, focused_pane);

    match titlebar {
        PaneTitlebarMode::Border => {
            let label = title_spans(&icon_lead(icon), &title);
            let formatted_badge = badge.map(|badge| format!("  · {badge}"));
            Some(
                title_region(ctx, pane)
                    .child(inline_title(
                        Text::from_spans(label).style(text_style),
                        title_trailer(ctx, pane, formatted_badge, text_style, marker),
                    ))
                    .into(),
            )
        }
        PaneTitlebarMode::Integrated => {
            let title_text: Element = Text::from_spans(title_spans(&icon_lead(icon), &title))
                .style(text_style)
                .overflow(Overflow::Ellipsis)
                .width(Length::Flex(1))
                .height(Length::Px(1))
                .into();
            let badge_text = title_trailer(
                ctx,
                pane,
                badge.as_ref().map(|badge| format!(" {badge}")),
                text_style,
                marker,
            );
            let title_row = filled_title_row(
                title_bar_fill_style,
                title_cap_style(ctx).chars(),
                title_bar_bg,
                frame_bg,
                title_text,
                badge_text,
            );
            Some(title_region(ctx, pane).child(title_row).into())
        }
        // Both keep their title inside the pane's own Frame, so a divider carries no label for them.
        PaneTitlebarMode::Bar | PaneTitlebarMode::Inset => None,
    }
}

/// A titlebar lifted onto a merged-border seam, and how far it is inset from each side of the
/// pane's rect.
pub(crate) struct SeamTitle {
    pub inset: f32,
    pub element: Element,
}

/// The titlebar for a pane whose top row is a merged seam shared with the tile above it.
///
/// Merged tiles overlap by a row, so the pane's Frame cannot keep that row: the tile above paints
/// its bottom border over it whenever it draws later, and `ordered_panes` draws the focused pane
/// last. `view::render` therefore drops the in-frame header for these panes and paints this strip
/// above every tile instead. The layouts mirror `pane_element`'s header (and the top-edge
/// decoration that completes it) cell for cell, so a title looks the same on or off a seam.
///
/// Only plain tiles reach a seam. The badge can name a linked session, a client borrowing
/// the pane's size or a tile being dragged out to its own window.
pub(crate) fn seam_title_element(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    focused_pane: Option<PaneId>,
) -> Option<SeamTitle> {
    let pane_config = ctx.state.pane_config_for(pane.id);
    if !pane_config.show_titles {
        return None;
    }
    let title_style = title_cap_style(ctx);
    let parts = title_parts(ctx, pane, focused_pane);
    let label = title_spans(&icon_lead(parts.icon), &parts.title);

    match pane_config.titlebar {
        // The neighbour above redraws the border line itself, so only the label is missing. Place
        // it where `BorderLabels::padding(1)` puts it: past the corner and its one `─` of padding.
        PaneTitlebarMode::Border => {
            let style = parts.text_style.bg(parts.frame_bg);
            let badge = parts.badge.map(|badge| format!("  · {badge}"));
            Some(SeamTitle {
                inset: 2.0,
                element: title_region(ctx, pane)
                    .child(inline_title(
                        Text::from_spans(label).style(style),
                        title_trailer(ctx, pane, badge, style, parts.marker),
                    ))
                    .into(),
            })
        }
        PaneTitlebarMode::Integrated => {
            let title_text: Element = Text::from_spans(label)
                .style(parts.text_style)
                .overflow(Overflow::Ellipsis)
                .width(Length::Flex(1))
                .height(Length::Px(1))
                .into();
            let badge = parts.badge.map(|badge| format!(" {badge}"));
            let title_text: Element =
                match title_trailer(ctx, pane, badge, parts.text_style, parts.marker) {
                    None => title_text,
                    Some(trailer) => HStack::new()
                        .width(Length::Flex(1))
                        .height(Length::Px(1))
                        .child(title_text)
                        .child(trailer)
                        .into(),
                };
            let cap_style = title_cap_glyph_style(parts.title_bg, parts.frame_bg);
            let cap = |glyph: char| -> Element {
                Text::new(String::from(glyph))
                    .style(cap_style)
                    .width(Length::Px(1))
                    .height(Length::Px(1))
                    .into()
            };
            let (inset, row): (f32, Element) = match title_style.chars() {
                // `integrated_titlebar_top_edge` paints the corner cells in the title color too, so
                // the strip owns the whole row. Padding 2 lands the text exactly where the frame's
                // header (inset 1 past the corner, padded 1) would have put it.
                None => (
                    0.0,
                    HStack::new()
                        .style(parts.fill_style)
                        .padding((0, 2))
                        .width(Length::Flex(1))
                        .height(Length::Px(1))
                        .child(title_text)
                        .into(),
                ),
                // `integrated_half_titlebar_top_edge` turns the corner cells into half-block caps.
                Some((left, right)) if title_style == CapStyle::Half => (
                    0.0,
                    HStack::new()
                        .width(Length::Flex(1))
                        .height(Length::Px(1))
                        .child(cap(left))
                        .child(
                            HStack::new()
                                .style(parts.fill_style)
                                .padding((0, 0, 0, 1))
                                .width(Length::Flex(1))
                                .height(Length::Px(1))
                                .child(title_text),
                        )
                        .child(cap(right))
                        .into(),
                ),
                // Round and arrow caps sit inside the frame's corner glyphs, which stay on the seam
                // and keep fusing with the neighbours' borders - so inset past them.
                Some((left, right)) => (
                    1.0,
                    HStack::new()
                        .width(Length::Flex(1))
                        .height(Length::Px(1))
                        .child(cap(left))
                        .child(
                            HStack::new()
                                .style(parts.fill_style)
                                .width(Length::Flex(1))
                                .height(Length::Px(1))
                                .child(title_text),
                        )
                        .child(cap(right))
                        .into(),
                ),
            };
            Some(SeamTitle {
                inset,
                element: title_region(ctx, pane).child(row).into(),
            })
        }
        PaneTitlebarMode::Bar | PaneTitlebarMode::Inset => None,
    }
}

/// A padded integrated titlebar owns the frame's top border row: the decoration paints the
/// corners and slack cells, while the header paints the title text across the inner span.
fn integrated_titlebar_top_edge(bg: Paint) -> EdgeDecoration {
    EdgeDecoration::new(Edge::Top)
        .glyph(DecorationGlyph::Custom(' '))
        .cap_start(DecorationGlyph::Custom(' '))
        .cap_end(DecorationGlyph::Custom(' '))
        .style(
            Style::new()
                .fg(bg)
                .bg(bg)
                .contrast_policy(ContrastPolicy::Off),
        )
}

/// Half-block integrated titles use their caps as the frame's corner cells rather than placing
/// them inside rounded/plain corners. The header paints the colored span between these caps.
fn integrated_half_titlebar_top_edge(title_bg: Paint, frame_bg: Paint) -> EdgeDecoration {
    EdgeDecoration::new(Edge::Top)
        .glyph(DecorationGlyph::Custom(' '))
        .cap_start(DecorationGlyph::Custom('▐'))
        .cap_end(DecorationGlyph::Custom('▌'))
        .style(title_cap_glyph_style(title_bg, frame_bg))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pane_element(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    animated_rect: FloatRect,
    effective_focus: Option<PaneId>,
    title_marker: Option<&str>,
    kind: PaneKind,
    merge: PaneMerge,
    hide_frame_border: bool,
    fade: animation::Fade,
) -> Element {
    let pane_config = ctx.state.pane_config_for(pane.id);
    pane.live_title.bound.set(false);
    let theme = &ctx.state.theme;
    let id = pane.id;
    let focused = effective_focus == Some(id);
    let icon = pane_icon(ctx, pane);
    let content = PaneContent::resolve(&ctx.state, pane);
    let badge = pane_badge(ctx, content);
    let border_mode = pane_config.border_mode;
    let chrome = pane_frame_chrome(ctx, content, effective_focus, kind);
    let PaneFrameChrome {
        centered_border,
        border_gradient,
        show_border,
        border_style,
        frame_fg_style,
        frame_bg,
        frame_style,
    } = chrome;
    // Scale keeps the frame's geometry (and therefore the terminal's settled allocation) but paints
    // its own border glyphs with the frame background; the centred overlay owns the visible border.
    // The breath goes with the colour, or it would tint the background toward the alert's trough.
    let frame_style = if hide_frame_border {
        Style {
            fg_transform: None,
            ..frame_style.fg(frame_bg)
        }
    } else {
        frame_style
    };
    let exited = content.exited();
    let frame_bg_target = crate::ops::theme::pane_frame_background(
        theme,
        focused,
        ctx.state.config.pane.highlight_focused_background,
    );
    let titlebar = pane_config.titlebar;
    let show_titles = pane_config.show_titles;
    // The inset title is the frame's first interior row, so the frame gives up its own padding to
    // it and the configured padding is re-applied to the terminal below. That keeps the title
    // locked under the top border, at the column `border` would have put it in.
    let inset_title = show_titles && titlebar == PaneTitlebarMode::Inset;
    let titlebar_focused = focused && ctx.state.config.pane.highlight_focused_titlebar;
    let title_bar_bg_target = pane_title_fill(theme, titlebar_focused);
    let title_bar_bg = pane_title_bg(ctx, pane, titlebar_focused);
    // The *target* background, not the one mid-fade: this picks a contrasting foreground, and
    // deriving it from a moving colour would make the foreground wobble through the fade.
    let title_fg_background = if titlebar.fills_strip() {
        title_bar_bg_target
    } else {
        frame_bg_target
    };
    let title_fg_default = if titlebar.fills_strip() {
        crate::ops::theme::pane_title_foreground(theme, titlebar_focused, title_fg_background)
    } else {
        crate::ops::theme::pane_border_title_foreground(
            theme,
            titlebar_focused,
            title_fg_background,
        )
    };
    let title_bar_fg = animation::chrome_color(ctx, pane, ChromeSlot::TitleFg, title_fg_default);
    let marker =
        crate::ops::theme::recording_marker_color(theme, title_fg_background, title_fg_default);
    let title_bar_fill_style = Style::new()
        .bg(title_bar_bg)
        .contrast_policy(ContrastPolicy::Off);
    let title_bar_text_style = if titlebar_focused {
        Style::new()
            .fg(title_bar_fg)
            .bold()
            .contrast_policy(ContrastPolicy::Off)
    } else {
        Style::new()
            .fg(title_bar_fg)
            .contrast_policy(ContrastPolicy::Off)
    };
    let border_title_text_style = if titlebar_focused {
        Style::new()
            .fg(title_bar_fg)
            .bold()
            .contrast_policy(ContrastPolicy::Off)
    } else {
        Style::new()
            .fg(title_bar_fg)
            .contrast_policy(ContrastPolicy::Off)
    };
    let title = show_titles.then(|| {
        let title = content.status_title();
        match title_marker {
            Some(marker) => format!("{marker} · {title}"),
            None => title,
        }
    });

    // The wrapper stack must stay unstyled: a styled stack fills its whole rect with its
    // background, and merged panes overlap neighbors by a cell, so that fill would wipe the
    // neighbor's border glyph before this pane's border draws and fuses with it. The bar title
    // row and the body frame each paint their own background, covering the full rect anyway.
    let mut window_stack = VStack::new().align(Align::Stretch);
    let show_bar = show_titles && titlebar == PaneTitlebarMode::Bar;
    if show_bar {
        let title_text: Element = pane
            .live_title
            .bind(
                &icon_lead(icon),
                title.as_ref().expect("visible titlebar has a title"),
                title_marker,
            )
            .style(title_bar_text_style)
            .overflow(Overflow::Ellipsis)
            .width(Length::Flex(1))
            .height(Length::Px(1))
            .into();
        let badge_text = title_trailer(
            ctx,
            pane,
            badge.as_ref().map(|badge| format!(" {badge}")),
            title_bar_text_style,
            marker,
        );

        // `Padded` keeps the title flush with the frame below, with blank side padding. The cap
        // styles instead draw the titlebar color as end caps over the backdrop, so the row reads
        // as a rounded/pointed pill: the fill (and text) live in a Flex middle between the caps.
        let title_row: Element = match title_cap_style(ctx).chars() {
            None => {
                let mut row = HStack::new()
                    .style(title_bar_fill_style)
                    .padding((0, 1))
                    .width(Length::Flex(1))
                    .height(Length::Px(1))
                    .child(title_text);
                if let Some(badge_text) = badge_text {
                    row = row.child(badge_text);
                }
                row.into()
            }
            Some((left, right)) => {
                // A cap paints its filled half in the titlebar color and its off half in `bg`. On
                // a merged seam the off half takes the neighbor's title color, so the shared cell
                // reads as a split junction (the caller hands whichever pane draws last the same
                // left/right colors, so the seam looks the same regardless of draw order). Off a
                // seam the off half is the backdrop, giving the usual pill edge.
                let backdrop = Paint::Solid(theme.surface.backdrop);
                let left_cap_bg = if merge.left_seam {
                    merge.seam_left_bg.unwrap_or(backdrop)
                } else {
                    backdrop
                };
                let right_cap_bg = merge.seam_right_bg.unwrap_or(backdrop);
                // No horizontal padding here: the caps themselves stand in for the side padding.
                let mut middle = HStack::new()
                    .style(title_bar_fill_style)
                    .width(Length::Flex(1))
                    .height(Length::Px(1))
                    .child(title_text);
                if let Some(badge_text) = badge_text {
                    middle = middle.child(badge_text);
                }
                HStack::new()
                    .width(Length::Flex(1))
                    .height(Length::Px(1))
                    .child(
                        Text::new(String::from(left))
                            .style(title_cap_glyph_style(title_bar_bg, left_cap_bg))
                            .width(Length::Px(1))
                            .height(Length::Px(1)),
                    )
                    .child(middle)
                    .child(
                        Text::new(String::from(right))
                            .style(title_cap_glyph_style(title_bar_bg, right_cap_bg))
                            .width(Length::Px(1))
                            .height(Length::Px(1)),
                    )
                    .into()
            }
        };

        let mut title_bar = Element::from(title_region(ctx, pane).child(title_row))
            .semantic_role(tui_lipan::automation::SemanticRole::Heading);
        if merge.left_seam && title_cap_style(ctx).chars().is_none() {
            // A `Padded` title has no cap to sit on the seam, so keep its row off the shared
            // border column: the spacer is an empty Text that leaves the seam cell untouched for
            // the neighbor's border glyph. (Capped titles instead draw their left cap there, so
            // the chip lands flush on the seam - no spacer.)
            title_bar = HStack::new()
                .height(Length::Px(1))
                .child(Text::new("").width(Length::Px(1)).height(Length::Px(1)))
                .child(title_bar)
                .into();
        }
        window_stack = window_stack.child(title_bar);
    }

    let terminal_ready = pane.terminal_active && !pane.opening && !pane.closing;
    // Hint mode owns the pointer as well as the keyboard, and both halves of that are load-bearing.
    // Leaving mouse reporting attached would let a child running mouse tracking swallow the click
    // in the framework, so it would never reach the `MouseRegion` below that dismisses the mode;
    // without the callback every pane answers a click the same way. The wheel goes with it, since
    // scrolling would move the rows the labels are pinned to. Every pane but the labelled one also
    // stops taking focus on click: the framework hands the caret to whatever the pointer lands on,
    // and a caret blinking in a pane the app does not consider focused is the visible half of that
    // split. The labelled pane stays focusable because it is the one holding the keyboard.
    // Copy mode pins the keyboard to its pane the same way, so a click elsewhere neither takes
    // focus nor reaches the program in that other pane.
    let hinting = ctx.state.hint_mode.is_some();
    let pinned_target = ctx
        .state
        .hint_mode
        .as_ref()
        .map(|hints| hints.target)
        .or_else(|| ctx.state.copy_mode.as_ref().map(|copy| copy.target));
    let takes_pointer_focus = pinned_target.is_none_or(|target| target == id);
    // The widget reads the screen itself rather than being handed a snapshot, which keeps this
    // element identical from one chunk of output to the next - that is what lets `session::output`
    // ask for a repaint instead of a rebuild of every pane in the window. Decorations ride along
    // separately so search hits and hint labels survive a paint-only frame.
    let copy_cursor = copy_mode_cursor(ctx, id);
    let mut cursor_override = copy_cursor;
    // Spatial tiles have independent edges. Keep scrollbars on their frame so
    // the first line of scrollback never takes a column from the shared grid.
    let scrollbar = !pane.closing && (kind != PaneKind::Spatial || show_border);
    let terminal_widget = match content.unavailable {
        Some(reason) => Terminal::new().content(reason),
        None => {
            let mut decorations = terminal_decorations_for_pane(ctx, content);
            if !matches!(kind, PaneKind::Popup | PaneKind::Scratch)
                && pane.linked.is_none()
                && copy_cursor.is_none()
                && decorations.is_empty()
                && let Some((decoration, cursor)) = ctx.state.predictive_echo.overlay_for(
                    crate::pane::predictive_echo::EchoTarget {
                        epoch: ctx.state.runtime_epoch,
                        pane_id: id,
                        generation: pane.pty_generation,
                    },
                )
            {
                cursor_override = Some(cursor);
                decorations.push(decoration);
            }
            Terminal::new()
                .screen(content.pane.terminal.screen_handle())
                .decorations(decorations)
        }
    };
    let mut terminal_widget = terminal_widget
        .paste_shortcut_behavior(
            if ctx.state.config.input.frontend == crate::config::InputFrontend::MacosDesktop {
                TerminalPasteShortcutBehavior::Forward
            } else {
                TerminalPasteShortcutBehavior::Performable
            },
        )
        // A mask over what the child program asks for: a pane wearing hint labels, one whose
        // command has exited, or any pane while a prefix chord is pending shows no caret regardless.
        // Copy mode's own caret is Rozi's, so it still shows on an exited pane.
        .show_cursor(app_allows_cursor(
            ctx.state.hint_mode.as_ref().map(|hints| hints.target),
            id,
            content.unavailable.is_some() || (exited && copy_cursor.is_none()),
            ctx.command_chord_pending(),
        ))
        // Copy mode's cursor is the caret while it lasts, so it blinks in the user's shape and the
        // cursor trail follows it. Predictive echo advances the caret provisionally on remote panes.
        .cursor_override(cursor_override)
        // Clear gaps in the terminal grid with the same color as palette-backed cells.
        // The cell effect below fades both together after unfocused dimming.
        .style(theme.primary.patch(Style::new().bg(frame_bg_target)))
        .selection_style(theme.text_selection)
        .focus_style(Style::default())
        .focusable(terminal_ready && takes_pointer_focus)
        .width(Length::Flex(1))
        .height(Length::Flex(1))
        .scrollbar_config({
            integrated_scrollbar_config()
                .variant(pane_scrollbar_variant(border_mode, kind))
                .thumb_style(frame_fg_style)
                .thumb_focus_style(frame_fg_style)
                // The integrated track paints on the border, outside the terminal cells.
                .track_style(frame_fg_style.bg(frame_bg))
        })
        .scrollbar(scrollbar)
        .h_scrollbar(scrollbar)
        .scroll_wheel(terminal_ready && !hinting)
        .on_resize(ctx.link().callback(move |viewport: TerminalViewport| {
            Msg::PaneResize(id, viewport.cols, viewport.rows)
        }));
    // Keep Rozi's input handlers and the live screen for selection, search and fallback.
    #[cfg(all(unix, feature = "native-pane"))]
    if terminal_ready
        && pane.linked.is_none()
        && !matches!(kind, PaneKind::Popup | PaneKind::Scratch)
        && pinned_target.is_none()
        && ctx.state.mode == crate::state::Mode::Normal
        && !ctx.state.consumed_pointer_click
        && ctx.state.pane_input_block_reason().is_none()
        && !crate::ops::spatial::is_preview(&ctx.state, id)
        && !ctx.state.drag_and_drop.is_away(id)
        && ctx
            .state
            .search
            .as_ref()
            .is_none_or(|search| search.target != id)
        && pane.terminal.is_alternate_screen()
        && let Some(frame) = crate::ops::native_panes::NativePanes::frame(ctx, pane)
    {
        terminal_widget = terminal_widget.pane_frame(frame);
    }
    // A scroll callback alone makes the terminal a hit target, even without focus or input.
    // Retained closing panes must be paint-only all the way down to their terminal.
    if !pane.closing {
        terminal_widget = terminal_widget.on_scroll_to(
            ctx.link()
                .callback(move |offset| Msg::PaneScroll(id, offset)),
        );
    }
    // The attachment bridge addresses the session on screen. Linked text pastes use the
    // displayed terminal's paste modes and follow the same input route as typed bytes.
    if terminal_ready
        && pane.linked.is_none()
        && crate::ops::attachments::bridge_enabled(&ctx.state, id)
    {
        terminal_widget =
            terminal_widget.on_paste(ctx.link().callback(move |event| Msg::PanePaste(id, event)));
    }
    if let Some(blinking) = ctx.state.config.cursor.blink.override_blinking() {
        terminal_widget = terminal_widget.cursor_blinking(blinking);
    }
    let caret_color = copy_cursor
        .is_some()
        .then_some(theme.status.info)
        .or(theme.caret.color);
    if let Some(caret_color) = caret_color {
        terminal_widget = terminal_widget.caret_color(caret_color);
    }
    if terminal_ready {
        let link = ctx.link().clone();
        terminal_widget = terminal_widget
            .encode_keys(false)
            .on_input(ctx.link().callback(move |input| Msg::PaneInput(id, input)))
            .on_key(KeyHandler::every_key_event(move |key| {
                link.send(Msg::PaneKey(id, key));
                true
            }));
        let copying = ctx
            .state
            .copy_mode
            .as_ref()
            .is_some_and(|copy| copy.target == id);
        let generation = pane.pty_generation;
        if !copying {
            terminal_widget = terminal_widget.on_selection(ctx.link().callback(
                move |event: TerminalSelectionEvent| {
                    Msg::ContextMenu(ContextMenuMsg::PaneSelection(
                        id,
                        generation,
                        event.selection,
                    ))
                },
            ));
        }
        if !copying && pinned_target.is_none() {
            terminal_widget = terminal_widget
                .on_mouse_forward_event(ctx.link().callback(move |event| Msg::PaneMouse(id, event)))
                // A respawned pane runs a different child, so a right gesture the old one began
                // must not reach it.
                .mouse_input_target(format!("pane-{id}-{}", pane.pty_generation));
            if ctx.state.config.mouse.context_menus {
                terminal_widget = with_pane_context_menu(ctx, terminal_widget, id);
            }
            // Path and agent handlers resolve against the active session and its host.
            if pane.linked.is_none() {
                terminal_widget = terminal_widget
                    .link_patterns(ctx.state.pane_link_patterns.clone())
                    .on_link_hover(
                        ctx.link()
                            .callback(move |event: Option<TerminalLinkEvent>| {
                                Msg::PaneLinkHover(id, event.map(|link| (link.kind, link.uri)))
                            }),
                    )
                    .on_link_activate(ctx.link().callback(move |event: TerminalLinkEvent| {
                        Msg::PaneLinkActivate(id, event.kind, event.uri)
                    }));
                let links = crate::ops::links::PathLinks::for_pane(&ctx.state, id);
                let cache = ctx.state.path_links.clone();
                terminal_widget =
                    terminal_widget.link_paths(TerminalPathFilter::new(move |path| {
                        links.accepts(path, &cache)
                    }));
            }
        }
    }
    if copy_cursor.is_some() {
        // Copy mode controls the selection: its anchored range, or none while only the cursor
        // moves, since the caret already marks that cell.
        terminal_widget = terminal_widget.selection(copy_mode_selection(ctx, content));
        if terminal_ready || ctx.cell_size().is_some() {
            // Mouse selection uses the live terminal. A host can also select retained text in
            // an inactive pane while copy mode owns its caret.
            terminal_widget = terminal_widget.on_selection(ctx.link().callback_opt(
                move |event: TerminalSelectionEvent| {
                    (terminal_ready || event.host_focus.is_some())
                        .then_some(Msg::PaneSelection(id, event))
                },
            ));
        }
    }
    let remote = content.session.remote_target.is_some();
    let mut name = format!("Pane {id}: {}", content.pane.titlebar_title(remote));
    if let Some(reason) = content.unavailable {
        name.push_str(", ");
        name.push_str(reason);
    } else if let Some(origin) = content.linked_badge(&ctx.state) {
        name.push_str(", ");
        name.push_str(&origin);
    }
    for (enabled, status) in [
        (pane.floating, "floating"),
        (pane.pinned, "pinned"),
        (pane.fullscreen, "zoomed"),
        (content.recording(), "recording"),
        (exited, "exited"),
        (copy_cursor.is_some(), "copy mode"),
    ] {
        if enabled {
            name.push_str(", ");
            name.push_str(status);
        }
    }
    let prefix_active = ctx.command_chord_pending();
    let gesture_pointer = pane_gesture_pointer(&ctx.state, id, prefix_active);
    let mut terminal = Element::from(terminal_widget)
        .key(pane.keys.terminal.clone())
        .semantic_name(name.clone());
    if ctx.state.shift_select
        && terminal_ready
        && takes_pointer_focus
        && !hinting
        && gesture_pointer.is_none()
    {
        terminal = terminal.pointer_shape(PointerShape::Text);
    }
    // Keep both scopes in the tree so starting a fade or an alert never remounts the terminal.
    // Dim toward the destination first so the default background stays untouched. Dimming
    // after the fade would pull an unfocused pane ahead of its border on every frame.
    let mut dim = EffectScope::new();
    if let Some(opacity) = pane_unfocused_dim(ctx, pane, focused, kind) {
        let fade = ColorTransform::opacity_toward(opacity, frame_bg_target);
        dim = dim.effect(VisualEffect::ColorTransform {
            fg: Some(fade),
            bg: Some(fade),
        });
    }
    // The background and alert affect cells only. Unfocused dimming also affects pictures.
    let mut cells = EffectScope::new().cells_only();
    if frame_bg.color() != frame_bg_target
        && let Some(target) = terminal_color(frame_bg_target)
    {
        cells = cells.custom_effect(PaneBackgroundFade {
            target,
            paint: frame_bg,
        });
    }
    if let Some((color, amount)) = pane_content_alert_tint(ctx, pane, focused) {
        cells = cells.tint_by(color, amount);
    }
    let terminal: Element = cells.child(dim.child(terminal)).into();

    // Border fusing is buffer-level: any two box-drawing glyphs sharing a cell merge unless the
    // later frame draws in Replace mode, so only panes in the settled merged layer may merge
    // (the caller decides - floating, fullscreen, mid-drag, and mid-animation panes must
    // occlude whatever is beneath them, not grow junctions into it). The scratchpad is its own
    // merged layer: `scratch_panes` wipes the dropdown rect first, then its settled tiles Fuzzy-
    // merge with each other. Fuzzy rather than Exact: rounded corners have no arc junction
    // glyphs, so Exact refuses to fuse them, while Fuzzy merges exactly when possible and falls
    // back to plain junctions for arcs.
    let mut body = Frame::new()
        .border(show_border)
        .centered_border(centered_border)
        .detached_heading(
            pane_config.detached_titlebar
                && kind.desktop_effects(ctx, pane)
                && show_bar
                && show_border
                && !hide_frame_border
                && border_mode == PaneBorderMode::Separate,
        )
        .border_style(border_style)
        .border_gradient(border_gradient.filter(|_| !hide_frame_border))
        .border_merge_mode(if border_mode.merges_frames() && merge.enabled {
            BorderMergeMode::Fuzzy
        } else {
            BorderMergeMode::Replace
        })
        .padding(if inset_title {
            (0, 0, 0, 0)
        } else {
            pane_config.padding
        })
        .style(frame_style);
    // An explicit focus style makes frame borders hit-testable, even when not focusable.
    if !pane.closing {
        body = body.focus_style(Style::default());
    }
    let mut inset_title_row: Option<Element> = None;
    if show_titles {
        match titlebar {
            PaneTitlebarMode::Border if !merge.title_outside_frame() => {
                let title = title.as_ref().expect("visible titlebar has a title");
                let border_title = rich_title(title_spans(&icon_lead(icon), title));
                let mut labels = BorderLabels::new()
                    .left(border_title)
                    .style(border_title_text_style)
                    .padding(1);
                // The badge, agent marks, and recording marker share the right label, which keeps
                // its width while the title truncates.
                if let Some(right) = border_title_right_label(ctx, pane, badge.as_deref(), marker) {
                    labels = labels.right(right);
                }
                body = body.titles(labels);
            }
            PaneTitlebarMode::Integrated if !merge.title_outside_frame() => {
                let title_text: Element = pane
                    .live_title
                    .bind(
                        &format!("{icon}  "),
                        title.as_ref().expect("visible titlebar has a title"),
                        title_marker,
                    )
                    .style(title_bar_text_style)
                    .overflow(Overflow::Ellipsis)
                    .width(Length::Flex(1))
                    .height(Length::Px(1))
                    .into();
                let badge_text = title_trailer(
                    ctx,
                    pane,
                    badge.as_ref().map(|badge| format!(" {badge}")),
                    title_bar_text_style,
                    marker,
                );
                let title_style = title_cap_style(ctx);
                let title_row: Element = match title_style.chars() {
                    // The frame's own top-edge decoration draws the half-block caps as its corner
                    // cells, so the header only pads past the left one.
                    Some(_) if title_style == CapStyle::Half && show_border => {
                        let mut row = HStack::new()
                            .style(title_bar_fill_style)
                            .padding((0, 0, 0, 1))
                            .width(Length::Flex(1))
                            .height(Length::Px(1))
                            .child(title_text);
                        if let Some(badge_text) = badge_text {
                            row = row.child(badge_text);
                        }
                        row.into()
                    }
                    // With a frame, keep its corner glyphs visible by placing caps immediately
                    // inside them. Without one, the caps become the header's own outer cells.
                    caps => filled_title_row(
                        title_bar_fill_style,
                        caps,
                        title_bar_bg,
                        frame_bg,
                        title_text,
                        badge_text,
                    ),
                };
                let header: Element = title_region(ctx, pane).child(title_row).into();
                body = body.title_content(header);
                if show_border {
                    body = match title_style {
                        CapStyle::Padded => {
                            body.decoration(integrated_titlebar_top_edge(title_bar_bg))
                        }
                        CapStyle::Half => body
                            .decoration(integrated_half_titlebar_top_edge(title_bar_bg, frame_bg)),
                        _ => body,
                    };
                }
            }
            // A row of the frame's interior rather than a header, so the title is never on the
            // border row and never shares one with a neighbour: no merge, divider, or seam case.
            // The row paints no background of its own - the frame's shows through, which is what
            // makes this the quiet layout - so the one cell of left padding is what lines the icon
            // up with where `border` puts it, just a row lower.
            PaneTitlebarMode::Inset => {
                let title_text: Element = pane
                    .live_title
                    .bind(
                        &icon_lead(icon),
                        title.as_ref().expect("visible titlebar has a title"),
                        title_marker,
                    )
                    .style(border_title_text_style)
                    .overflow(Overflow::Ellipsis)
                    .width(Length::Flex(1))
                    .height(Length::Px(1))
                    .into();
                let mut title_row = HStack::new()
                    .padding((0, 1))
                    .width(Length::Flex(1))
                    .height(Length::Px(1))
                    .child(title_text);
                if let Some(trailer) =
                    title_trailer(ctx, pane, badge, border_title_text_style, marker)
                {
                    title_row = title_row.child(trailer);
                }
                inset_title_row = Some(title_region(ctx, pane).child(title_row).into());
            }
            PaneTitlebarMode::Bar => {}
            // Title rides the divider above this pane - see `view::divider_title_element`.
            PaneTitlebarMode::Border | PaneTitlebarMode::Integrated => {}
        }
    } else if show_border
        && let Some(dot) = recording_dot(
            ctx,
            pane,
            crate::ops::theme::recording_marker_color(
                theme,
                frame_bg_target,
                crate::ops::theme::pane_border_title_foreground(theme, false, frame_bg_target),
            ),
        )
    {
        body = body.titles(BorderLabels::new().right(dot).padding(1));
    }
    let content: Element = match inset_title_row {
        Some(title_row) => VStack::new()
            .align(Align::Stretch)
            .width(Length::Flex(1))
            .height(Length::Flex(1))
            .child(title_row)
            .child(
                // Unstyled, so the frame's own background shows through the padding it gave up.
                VStack::new()
                    .align(Align::Stretch)
                    .padding(pane_config.padding)
                    .width(Length::Flex(1))
                    .height(Length::Flex(1))
                    .child(terminal),
            )
            .into(),
        None => terminal,
    };
    let body: Element = body.child(content).into();
    let body = body.key(pane.keys.body.clone()).semantic_name(name);
    window_stack = window_stack.child(body);

    // A pending prefix chord temporarily takes the same ownership of mouse gestures as the held
    // WM modifier. The framework clears the pending chord on button release, so a re-render after
    // the gesture restores ordinary terminal mouse handling.
    let mouse_gesture_mods = if prefix_active {
        KeyMods::NONE
    } else {
        ctx.state.config.input.modifier.key_mods()
    };
    let mut window_region = MouseRegion::new()
        .disabled(pane.closing)
        .capture_requires_mods(mouse_gesture_mods)
        .drag_requires_mods(mouse_gesture_mods)
        .right_drag_requires_mods(mouse_gesture_mods)
        .on_drag_start(ctx.link().callback(move |event: MouseDragEvent| {
            Msg::BeginMove(
                id,
                animated_rect,
                event.from_local_x,
                event.from_local_y,
                event.target_w,
                event.target_h,
                prefix_active || event.mods.alt || event.mods.super_key,
            )
        }))
        .on_drag(ctx.link().callback(move |event: MouseDragEvent| {
            Msg::MovePane(
                id,
                event.exact_delta_x(),
                event.exact_delta_y(),
                event.outside,
            )
        }))
        .on_drag_end(ctx.link().callback(move |event: MouseDragEvent| {
            Msg::EndMove(id, event.x, event.y, event.outside)
        }))
        .on_right_drag_start(ctx.link().callback(move |event: MouseDragEvent| {
            Msg::BeginResize(
                id,
                crate::layout::geometry::nearest_resize_corner(event),
                event.from_x,
                event.from_y,
                prefix_active || event.mods.alt || event.mods.super_key,
            )
        }))
        .on_right_drag(ctx.link().callback(move |event: MouseDragEvent| {
            Msg::ResizePane(
                id,
                crate::layout::geometry::nearest_resize_corner(event),
                event.from_x,
                event.from_y,
                f32::from(event.from_x) + event.total_delta_x(),
                f32::from(event.from_y) + event.total_delta_y(),
            )
        }))
        .on_right_drag_end(ctx.link().callback(move |_| Msg::EndResize(id)));

    let moved = crate::ops::presence::on_mouse_move(ctx);
    let hover = ctx
        .state
        .config
        .pane
        .focus_on_hover
        .then(|| ctx.link().clone());
    window_region = window_region.on_mouse_move(Callback::new(move |event: MouseMoveEvent| {
        moved();
        if let Some(link) = &hover {
            link.send(Msg::HoverPane(id, event.mods));
        }
    }));

    window_region = window_region
        .bubble_mouse_down(true)
        .on_mouse_down(ctx.link().callback(move |_| Msg::FocusPane(id)));

    // Clips and cell masks own visibility and keep revealed content opaque by default. An optional
    // whole-pane fade follows the lifecycle; animation gates choose timed or instant transitions.
    let animations = ctx.state.config.animations;
    let opacity = crate::layout::anim::pane_opacity_target(animations, pane);
    let bar_rows = u16::from(show_bar);
    let window_stack =
        border_menu_region(ctx, pane, animated_rect, show_border, bar_rows).child(window_stack);
    let window_region = window_region.child(window_stack);
    let window_region = match gesture_pointer {
        Some(shape) => window_region.pointer_shape(shape),
        None => window_region.into(),
    };
    let pane_tree: Element = ThemeProvider::new(ctx.state.theme.clone().focus(Style::default()))
        .child(window_region)
        .into();
    let pane_tree = pane_reveal_scope(
        pane_tree,
        pane.keys.effect_scope.clone(),
        crate::layout::anim::pane_animation_for_pane(animations, pane),
        animation::pane_paint_motion(ctx, pane),
        u64::from(id),
        pane.closing,
    );
    // A screenshot flash rides the pane's own fade, handed over once like a backdrop dim (see
    // `animation::LayerFade`), so the images in the pane encode once rather than every frame.
    let flash = pane_screenshot_flash(&ctx.state, id, kind)
        .filter(|_| pane_lifecycle_settled(pane, opacity));
    let animated = match flash {
        Some(strength) => animation::LayerFade::new(
            animation::Fade::flash(strength, ctx.state.screenshot.flash_stage.get()),
            animation::screenshot_flash_color(theme),
        )
        .apply(Animated::new(pane_tree)),
        None => animation::crossfade(fade, Animated::new(pane_tree)),
    }
    .height(Length::Flex(1));
    // No `Animated::auto_exit` here. Framework retention freezes the already reconciled subtree
    // and can only clip it, while Scale's surrounding PanView supplies the centred clip window.
    // `prune_closed_pane` drops the state once a closing pane's clip finishes.
    let element: Element = animated.into();

    let element = element.key(pane_window_key(id, pane.pty_generation));
    if pane.closing {
        element.semantic_hidden()
    } else {
        element
    }
}

/// Opens the pane menu from a right click on the pane's border, never from inside it: a right
/// click over terminal content is the terminal's to route, to its program or to
/// `[clipboard] right_click`. Always present, so turning menus on or off keeps the tree's shape.
fn border_menu_region(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    rect: tui_lipan::FloatRect,
    show_border: bool,
    bar_rows: u16,
) -> MouseRegion {
    let id = pane.id;
    let region = MouseRegion::new();
    if !show_border || pane.closing || !ctx.state.config.mouse.context_menus {
        return region;
    }
    let rect = rect.to_rect();
    let (w, h) = (rect.w, rect.h);
    region
        .hit_test(move |x, y| {
            let frame_y = y.saturating_sub(bar_rows);
            y >= bar_rows && (x == 0 || frame_y == 0 || x + 1 >= w || y + 1 >= h)
        })
        .on_context_menu(ctx.link().callback(move |event: MouseRegionEvent| {
            Msg::ContextMenu(ContextMenuMsg::Pane {
                id,
                anchor: (event.x, event.y),
            })
        }))
}

/// Right clicks over terminal content: a program tracking the mouse gets them, and otherwise the
/// pane menu opens when `[clipboard] right_click` asks for it. The override modifier opens the menu
/// either way.
fn with_pane_context_menu(ctx: &Context<AppRoot>, terminal: Terminal, id: PaneId) -> Terminal {
    let mouse = ctx.state.config.mouse;
    terminal
        .context_menu_policy(TerminalContextMenuPolicy::ApplicationFirst {
            override_mods: mouse.context_menu_modifier,
            open_when_untracked: ctx.state.config.clipboard.right_click
                == crate::config::RightClickClipboardAction::ContextMenu,
        })
        .on_context_menu(ctx.link().callback(move |event: MouseEvent| {
            Msg::ContextMenu(ContextMenuMsg::Pane {
                id,
                anchor: (event.x, event.y),
            })
        }))
}

/// A pane title's pointer target: a press focuses the pane, and a right click opens its menu
/// without focusing it.
fn title_region(ctx: &Context<AppRoot>, pane: &Pane) -> MouseRegion {
    let id = pane.id;
    let region = MouseRegion::new()
        .disabled(pane.closing)
        .capture_click(true)
        .on_mouse_down(ctx.link().callback(move |_| Msg::FocusPane(id)));
    if ctx.state.config.mouse.context_menus {
        region.on_context_menu(ctx.link().callback(move |event: MouseRegionEvent| {
            Msg::ContextMenu(ContextMenuMsg::Pane {
                id,
                anchor: (event.x, event.y),
            })
        }))
    } else {
        region
    }
}

/// Pointer feedback for the pane gesture Rozi currently owns.
fn pane_gesture_pointer(
    state: &crate::state::State,
    id: PaneId,
    prefix_active: bool,
) -> Option<PointerShape> {
    if let Some(session) = state.moving_pane.filter(|session| session.id == id) {
        if session.outside_window
            && !state.scratch_visible
            && crate::ops::window::can_tear_off_pane(state, id)
        {
            return Some(PointerShape::Copy);
        }
        return Some(PointerShape::Grabbing);
    }
    if let Some(session) = state
        .resizing_pane
        .as_ref()
        .filter(|session| session.id == id)
    {
        return Some(match session.corner {
            crate::layout::model::ResizeCorner::UpperLeft => PointerShape::NwResize,
            crate::layout::model::ResizeCorner::UpperRight => PointerShape::NeResize,
            crate::layout::model::ResizeCorner::LowerLeft => PointerShape::SwResize,
            crate::layout::model::ResizeCorner::LowerRight => PointerShape::SeResize,
        });
    }
    prefix_active.then_some(PointerShape::Grab)
}

/// Whether the pane's open or close animation is over, so a screenshot flash may take its
/// `Animated`. Conservative for styles that do not fade, such as Slide: the flash waits for them too.
///
/// `opacity` is only where the pane's fade is heading: an opening pane heads for 1.0 as soon as
/// `opening` clears, while its opening animation is still running.
fn pane_lifecycle_settled(pane: &Pane, opacity: f32) -> bool {
    opacity >= 1.0 && !crate::layout::anim::pane_opening_transition(pane) && !pane.closing
}

/// How strongly this frame's screenshot flash tints pane `id`, drawn as `kind`.
///
/// Popup and scratch panes share numeric ids with the attachment's panes, and a session switch
/// brings in another attachment's, so the flash matches the pane's namespace as well as its id.
fn pane_screenshot_flash(state: &crate::state::State, id: PaneId, kind: PaneKind) -> Option<f32> {
    let namespace =
        (!matches!(kind, PaneKind::Popup | PaneKind::Scratch)).then_some(state.runtime_epoch);
    match state.screenshot.flash_frame.get()? {
        (
            crate::state::ScreenshotTarget::Pane {
                id: target,
                attachment,
            },
            strength,
        ) if target == id && attachment == namespace => Some(strength),
        _ => None,
    }
}

/// Overlays this pane's screen wears this frame: hint labels, or search-match highlights.
///
/// Returned separately from the screen so the widget can re-apply them to whatever the screen
/// reports at paint time. Both sources depend only on hint/search state, and a change in either
/// already warrants a full frame of its own.
fn terminal_decorations_for_pane(
    ctx: &Context<AppRoot>,
    content: PaneContent<'_>,
) -> Vec<TerminalDecoration> {
    if let Some(hints) = ctx
        .state
        .hint_mode
        .as_ref()
        .filter(|hints| hints.target == content.tile.id)
    {
        return terminal_hint_decorations(ctx, content.pane, hints);
    }
    terminal_search_decorations(ctx, content)
}

fn terminal_hint_decorations(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    hints: &crate::state::HintModeState,
) -> Vec<TerminalDecoration> {
    let snapshot = pane.terminal.snapshot();
    let mut decorations = Vec::new();
    for (index, matched) in hints.matches.iter().enumerate() {
        let Some(label) = hints
            .labels
            .get(index)
            .and_then(|label| hint_label_remainder(label, &hints.input))
        else {
            continue;
        };
        // One highlight per row: a match long enough to have been wrapped covers several.
        for span in &matched.spans {
            decorations.push(TerminalDecoration::highlight(
                span.row,
                span.start_col..span.end_col,
                ctx.state.theme.text_selection,
            ));
        }
        let (row, col) = hint_label_placement(&snapshot, matched, label);
        decorations.push(TerminalDecoration::overlay(
            row,
            col,
            Span::new(label).style(hint_label_style()),
        ));
    }
    decorations
}

fn terminal_search_decorations(
    ctx: &Context<AppRoot>,
    content: PaneContent<'_>,
) -> Vec<TerminalDecoration> {
    let Some(query) = search_highlight_query(ctx, content.tile.id) else {
        return Vec::new();
    };
    let needle = query.to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }

    // Matching runs over the plain snapshot text; only the highlights it produces are handed on.
    let snapshot = content.pane.terminal.snapshot();
    let active = active_search_highlight(ctx, content);
    let mut decorations = Vec::new();
    for (row, line) in snapshot.text.lines().enumerate() {
        let haystack = line.to_ascii_lowercase();
        let mut search_from = 0usize;
        while search_from < haystack.len() {
            let Some(relative_start) = haystack[search_from..].find(&needle) else {
                break;
            };
            let start = search_from + relative_start;
            let end = start + needle.len();
            let line_spans = [Span::new(line)];
            let start_col = tui_lipan::utils::spans::char_col_to_display_col(
                &line_spans,
                line[..start].chars().count(),
            );
            let end_col = tui_lipan::utils::spans::char_col_to_display_col(
                &line_spans,
                line[..end].chars().count(),
            );
            if start_col < end_col {
                let style = if active.is_some_and(|active| {
                    active.line == row && active.start_col == start_col && active.end_col == end_col
                }) {
                    active_search_match_style()
                } else {
                    search_match_style()
                };
                decorations.push(TerminalDecoration::highlight(
                    row,
                    start_col..end_col,
                    style,
                ));
            }
            search_from = end;
        }
    }
    append_multiline_active_search_decorations(&mut decorations, &snapshot, active);
    decorations
}

fn append_multiline_active_search_decorations(
    decorations: &mut Vec<TerminalDecoration>,
    snapshot: &TerminalRenderSnapshot,
    active: Option<crate::pane::TerminalSearchHighlight>,
) {
    let Some(active) = active.filter(|active| active.end_line > active.line) else {
        return;
    };
    for row in active.line..=active.end_line {
        let row_width = snapshot
            .color_lines
            .get(row)
            .map_or(0, |line| tui_lipan::utils::spans::line_width(line));
        let start_col = if row == active.line {
            active.start_col
        } else {
            0
        };
        let end_col = if row == active.end_line {
            active.end_col
        } else {
            row_width
        };
        if start_col < end_col {
            decorations.push(TerminalDecoration::highlight(
                row,
                start_col..end_col,
                active_search_match_style(),
            ));
        }
    }
}

fn search_highlight_query(ctx: &Context<AppRoot>, id: PaneId) -> Option<&str> {
    let search = ctx.state.search.as_ref()?;
    let query = search.input.text().trim();
    if query.is_empty() || search.matches.is_empty() {
        return None;
    }
    search
        .matches
        .iter()
        .any(|matched| matched.pane == id)
        .then_some(query)
}

fn active_search_highlight(
    ctx: &Context<AppRoot>,
    content: PaneContent<'_>,
) -> Option<crate::pane::TerminalSearchHighlight> {
    let search = ctx.state.search.as_ref()?;
    let matched = search.matches.get(search.current)?;
    // `scrollback_offset()` reads the screen directly; going through `snapshot()` here would clone
    // a whole snapshot just to compare one integer.
    if matched.pane != content.tile.id
        || matched.offset != content.pane.terminal.scrollback_offset()
    {
        return None;
    }
    Some(crate::pane::TerminalSearchHighlight {
        line: matched.line,
        end_line: matched.end_line,
        start_col: matched.start_col,
        end_col: matched.end_col,
    })
}

fn search_match_style() -> Style {
    Style::new()
        .fg(Color::White)
        .bg(Color::rgb(92, 64, 8))
        .contrast_policy(ContrastPolicy::BlackOrWhite)
}

/// The part of a hint label still to be typed, or `None` once the input rules the hint out.
///
/// Typed keys drop off the front of every label they match, so each one shows exactly the keys
/// that select it from here: after `s`, `sg` reads `g`.
fn hint_label_remainder<'a>(label: &'a str, input: &str) -> Option<&'a str> {
    label.strip_prefix(input)
}

/// Where a hint's label is painted: the row the match ends on, in the columns just past its last
/// character, or over that character when the row has no room left.
///
/// The label is painted over the row rather than inserted into it. A row is exactly as wide as the
/// terminal, so an insert past the end of a match that fills it has nowhere to go and is clipped
/// away - which is every wrapped URL, the case labels matter most for. Overlaying keeps the label
/// on screen; sliding it left onto the match's own tail is what it costs when the row is full.
fn hint_label_placement(
    snapshot: &TerminalRenderSnapshot,
    matched: &crate::ops::hints::HintMatch,
    label: &str,
) -> (usize, usize) {
    let row = matched.end_row();
    let width = tui_lipan::utils::spans::line_width(&[Span::new(label)]);
    let row_width = snapshot
        .color_lines
        .get(row)
        .map_or(0, |line| tui_lipan::utils::spans::line_width(line));
    (row, matched.end_col().min(row_width.saturating_sub(width)))
}

/// Home-row hint label, painted beside the match it names.
fn hint_label_style() -> Style {
    Style::new()
        .fg(Color::Black)
        .bg(Color::Yellow)
        .bold()
        .contrast_policy(ContrastPolicy::BlackOrWhite)
}

fn active_search_match_style() -> Style {
    Style::new()
        .fg(Color::Black)
        .bg(Color::Yellow)
        .bold()
        .contrast_policy(ContrastPolicy::BlackOrWhite)
}

/// Draggable strips on the boundary between adjacent tiled panes. Each strip resizes the split
/// on that boundary. Only dwindle (both axes) and master (the master/stack divider) have
/// adjustable ratios, so grid/columns/rows/scrollable/monocle get no strips. With border merging on
/// the gap is zero, so the strip straddles the shared seam column/row (one cell thick) instead of
/// filling a gap.
pub(crate) fn tiled_resize_strips(
    ctx: &Context<AppRoot>,
    placements: &[PanePlacement],
    workspace: &Workspace,
) -> Vec<(Rect, Element)> {
    let master = matches!(workspace.layout_kind, LayoutKind::Master);
    if !master && workspace.layout_kind != LayoutKind::Dwindle {
        return Vec::new();
    }

    let tiled_ids = workspace.tiled_ids();
    let tiled: Vec<(PaneId, FloatRect)> = placements
        .iter()
        .filter(|placement| tiled_ids.contains(&placement.id))
        .map(|placement| (placement.id, placement.rect))
        .collect();

    let gap = ctx.state.tile_gap();
    let pane_config = workspace
        .panes
        .first()
        .map_or(ctx.state.config.pane, |pane| {
            ctx.state.pane_config_for(pane.id)
        });
    let title_row = pane_config.show_titles && pane_config.titlebar.takes_outer_row();
    // `allocate_master` places the master first.
    let master = master.then(|| tiled.first().map(|(id, _)| *id)).flatten();
    let (vertical_strips, horizontal_strips) =
        resize_strip_hitboxes(&tiled, gap, master, title_row);
    // Junction segment lookup compares the drag origin against canvas-space starts, so shift by
    // the chrome offsets the same way event coordinates are rooted.
    let top_offset = ctx.state.content_top_offset();
    let left_offset = f32::from(ctx.state.terminal_content_left_offset(ctx.viewport()));
    let positioned = |rect| super::canvas_rect_to_root(rect, top_offset).to_rect();

    // Aligning or separating dividers changes the hitbox list mid-drag. Key the handles so
    // the captured mouse region keeps its identity when its position in the list changes.
    let mut strips = Vec::new();
    for (horizontal_split, axis_strips) in [(true, &vertical_strips), (false, &horizontal_strips)] {
        for strip in axis_strips {
            let rect = positioned(strip.rect);
            strips.push((rect, resize_strip_element(ctx, strip, horizontal_split)));
        }
    }
    for junction in resize_junction_hitboxes(&vertical_strips, &horizontal_strips) {
        let rect = positioned(junction.rect);
        strips.push((
            rect,
            resize_junction_element(ctx, junction, left_offset, f32::from(top_offset)),
        ));
    }
    strips
}

fn resize_strip_hitboxes(
    tiled: &[(PaneId, FloatRect)],
    gap: TileGap,
    // The master pane in the master layout, whose right edge is the only adjustable boundary there.
    master: Option<PaneId>,
    // Whether a stacked pane leads with a titlebar row of its own (`[pane] titlebar = "bar"`),
    // which is then the only handle a horizontal boundary offers.
    title_row: bool,
) -> (Vec<ResizeStripHitbox>, Vec<ResizeStripHitbox>) {
    let h_gap = gap.horizontal;
    let v_gap = gap.vertical;
    let eps = 1.5;
    let mut vertical_strips = Vec::new();
    let mut horizontal_strips = Vec::new();
    for (a_id, a) in tiled {
        for (b_id, b) in tiled {
            // Vertical boundary → horizontal (left|right) split. `a` is the left pane. In master,
            // only the master's edge moves; the gutters between stack columns are fixed.
            let a_right = a.x + a.w;
            let adjustable = master.is_none_or(|master| master == *a_id);
            if adjustable && (b.x - (a_right + h_gap)).abs() < eps {
                let y0 = a.y.max(b.y);
                let y1 = (a.y + a.h).min(b.y + b.h);
                if y1 - y0 > eps {
                    // Span only what lies *between* the two panes, so the strip never covers a
                    // vertical border: in the separate border mode that column carries the
                    // terminal's integrated scrollbar, and a strip over it would swallow every
                    // scrollbar press. Merged borders overlap by a column, which leaves nothing
                    // in between - `max(1)` puts the strip back on the shared seam.
                    vertical_strips.push(ResizeStripHitbox {
                        rect: FloatRect {
                            x: a_right.min(b.x),
                            y: y0,
                            w: (b.x - a_right).max(1.0),
                            h: y1 - y0,
                        },
                        pane_id: *a_id,
                        far_pane_id: *b_id,
                    });
                }
            }
            // Horizontal boundary → vertical (top|bottom) split. Not adjustable in master.
            if master.is_none() {
                let a_bottom = a.y + a.h;
                if (b.y - (a_bottom + v_gap)).abs() < eps {
                    let x0 = a.x.max(b.x);
                    let x1 = (a.x + a.w).min(b.x + b.w);
                    if x1 - x0 > eps {
                        // Three shapes, depending on what sits between the panes:
                        // - `titlebar = "bar"`: the lower pane's bar is the handle. When dividers
                        //   mode leaves a gap above it, include that gap so the drawn divider is
                        //   grabable with the bar rather than a dead cell.
                        // - A positive gap with no bar (dividers + border/integrated/no titles):
                        //   the gap itself is the handle - never the panes' content rows.
                        // - Touching/overlapping borders: straddle both chrome rows.
                        let gap_rows = (b.y - a_bottom).max(0.0);
                        let (y, h) = if title_row {
                            (a_bottom, gap_rows + 1.0)
                        } else if gap_rows > 0.0 {
                            (a_bottom, gap_rows)
                        } else {
                            (a_bottom - 1.0, (b.y - a_bottom + 2.0).max(1.0))
                        };
                        horizontal_strips.push(ResizeStripHitbox {
                            rect: FloatRect {
                                x: x0,
                                y,
                                w: x1 - x0,
                                h,
                            },
                            pane_id: *a_id,
                            far_pane_id: *b_id,
                        });
                    }
                }
            }
        }
    }
    (vertical_strips, horizontal_strips)
}

#[derive(Clone, Copy)]
struct ResizeStripHitbox {
    rect: FloatRect,
    /// The pane on the near side of the boundary (left or above); its trailing edge identifies the
    /// tree split that a drag on this strip resizes.
    pane_id: PaneId,
    far_pane_id: PaneId,
}

#[derive(Clone)]
struct ResizeJunctionHitbox {
    rect: FloatRect,
    key: String,
    /// Segments on vertical boundaries, for resizing along the horizontal axis.
    horizontal_targets: Vec<ResizeJunctionTarget>,
    /// Segments on horizontal boundaries, for resizing along the vertical axis.
    vertical_targets: Vec<ResizeJunctionTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ResizeJunctionTarget {
    pane_id: PaneId,
    start: f32,
    boundary: f32,
}

impl ResizeStripHitbox {
    fn junction_probe_rect(self, vertical: bool) -> FloatRect {
        if vertical {
            FloatRect {
                x: self.rect.x,
                y: self.rect.y - 1.0,
                w: self.rect.w,
                h: self.rect.h + 2.0,
            }
        } else {
            FloatRect {
                x: self.rect.x - 1.0,
                y: self.rect.y,
                w: self.rect.w + 2.0,
                h: self.rect.h,
            }
        }
    }
}

fn intersect_rect(a: FloatRect, b: FloatRect) -> Option<FloatRect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    (x1 > x0 && y1 > y0).then_some(FloatRect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

fn resize_junction_hitboxes(
    vertical_strips: &[ResizeStripHitbox],
    horizontal_strips: &[ResizeStripHitbox],
) -> Vec<ResizeJunctionHitbox> {
    let mut junctions: Vec<ResizeJunctionHitbox> = Vec::new();
    for vertical in vertical_strips {
        for horizontal in horizontal_strips {
            let Some(rect) = intersect_rect(
                vertical.junction_probe_rect(true),
                horizontal.junction_probe_rect(false),
            ) else {
                continue;
            };
            let horizontal_target = ResizeJunctionTarget {
                pane_id: vertical.pane_id,
                start: vertical.rect.y,
                boundary: vertical.rect.x.round(),
            };
            let vertical_target = ResizeJunctionTarget {
                pane_id: horizontal.pane_id,
                start: horizontal.rect.x,
                boundary: horizontal.rect.y.round(),
            };
            let junction = junctions
                .iter_mut()
                .find(|junction| intersect_rect(junction.rect, rect).is_some());
            if let Some(junction) = junction {
                let x0 = junction.rect.x.min(rect.x);
                let y0 = junction.rect.y.min(rect.y);
                let x1 = (junction.rect.x + junction.rect.w).max(rect.x + rect.w);
                let y1 = (junction.rect.y + junction.rect.h).max(rect.y + rect.h);
                junction.rect = FloatRect {
                    x: x0,
                    y: y0,
                    w: x1 - x0,
                    h: y1 - y0,
                };
                if !junction.horizontal_targets.contains(&horizontal_target) {
                    junction.horizontal_targets.push(horizontal_target);
                }
                if !junction.vertical_targets.contains(&vertical_target) {
                    junction.vertical_targets.push(vertical_target);
                }
            } else {
                junctions.push(ResizeJunctionHitbox {
                    rect,
                    // Each intersecting pair seeds at most one junction. Its pane IDs stay
                    // fixed as the junction moves.
                    key: format!(
                        "resize-junction-{}-{}-{}-{}",
                        vertical.pane_id,
                        vertical.far_pane_id,
                        horizontal.pane_id,
                        horizontal.far_pane_id,
                    ),
                    horizontal_targets: vec![horizontal_target],
                    vertical_targets: vec![vertical_target],
                });
            }
        }
    }
    junctions
}

fn resize_strip_element(
    ctx: &Context<AppRoot>,
    strip: &ResizeStripHitbox,
    horizontal_split: bool,
) -> Element {
    let pane_id = strip.pane_id;

    MouseRegion::new()
        // Track from the first cell so the divider moves without a dead zone, while letting
        // non-drag clicks and right-clicks pass through to the pane titles underneath.
        .drag_threshold(1, 1)
        .click_through(true)
        .on_drag_start(ctx.link().callback(move |event: MouseDragEvent| {
            Msg::BeginResizeSplit(pane_id, horizontal_split, event.from_x, event.from_y)
        }))
        .on_drag(ctx.link().callback(move |event: MouseDragEvent| {
            Msg::ResizeSplit(
                pane_id,
                horizontal_split,
                event.from_x,
                event.from_y,
                f32::from(event.from_x) + event.total_delta_x(),
                f32::from(event.from_y) + event.total_delta_y(),
            )
        }))
        .on_drag_end(ctx.link().callback(move |_| Msg::EndResizeSplit))
        .child(Spacer::new().width(Length::Flex(1)).height(Length::Flex(1)))
        .pointer_shape(if horizontal_split {
            PointerShape::EwResize
        } else {
            PointerShape::NsResize
        })
        .key(format!(
            "resize-strip-{horizontal_split}-{pane_id}-{}",
            strip.far_pane_id,
        ))
}

fn resize_junction_element(
    ctx: &Context<AppRoot>,
    junction: ResizeJunctionHitbox,
    left_offset: f32,
    top_offset: f32,
) -> Element {
    let horizontal_targets = junction.horizontal_targets;
    let vertical_targets = junction.vertical_targets;
    // The drag session keeps the segments grabbed at the origin even when the junction's
    // segments change as dividers align.
    MouseRegion::new()
        .drag_threshold(1, 1)
        .click_through(true)
        .on_drag_start(ctx.link().callback(move |event: MouseDragEvent| {
            Msg::BeginResizeSplitJunction(
                aligned_junction_targets(&horizontal_targets, f32::from(event.from_y) - top_offset),
                aligned_junction_targets(&vertical_targets, f32::from(event.from_x) - left_offset),
                event.from_x,
                event.from_y,
            )
        }))
        .on_drag(ctx.link().callback(move |event: MouseDragEvent| {
            Msg::ResizeSplitJunction(
                event.from_x,
                event.from_y,
                f32::from(event.from_x) + event.total_delta_x(),
                f32::from(event.from_y) + event.total_delta_y(),
            )
        }))
        .on_drag_end(ctx.link().callback(move |_| Msg::EndResizeSplit))
        .child(Spacer::new().width(Length::Flex(1)).height(Length::Flex(1)))
        .pointer_shape(PointerShape::AllScroll)
        .key(junction.key)
}

/// Select the divider under the drag origin and its aligned segments. Hitboxes of nearby
/// dividers can overlap, so group them by the actual boundary cell.
fn aligned_junction_targets(targets: &[ResizeJunctionTarget], along: f32) -> Vec<PaneId> {
    let Some(grabbed) = targets
        .iter()
        .filter(|target| target.start <= along)
        .max_by(|a, b| a.start.total_cmp(&b.start))
        .or_else(|| targets.iter().min_by(|a, b| a.start.total_cmp(&b.start)))
    else {
        return Vec::new();
    };
    targets
        .iter()
        .filter(|target| target.boundary == grabbed.boundary)
        .map(|target| target.pane_id)
        .collect()
}

/// Controlled selection for the copy-mode target pane: anchor→cursor inclusive (matching copy
/// extraction), or none before an anchor is set.
fn copy_mode_selection(
    ctx: &Context<AppRoot>,
    content: PaneContent<'_>,
) -> Option<TerminalSelection> {
    let id = content.tile.id;
    let copy = ctx
        .state
        .copy_mode
        .as_ref()
        .filter(|copy| copy.target == id)?;
    let total = content.pane.terminal.total_scrollback_rows();
    let selection = copy.navigation.selection(total)?;
    Some(selection_for_render(&selection))
}

/// The copy-mode cursor of this pane as a viewport `(row, col)`, when copy mode targets it.
fn copy_mode_cursor(ctx: &Context<AppRoot>, id: PaneId) -> Option<(u16, u16)> {
    let copy = ctx
        .state
        .copy_mode
        .as_ref()
        .filter(|copy| copy.target == id)?;
    let (row, col) = copy.navigation.cursor();
    Some((u16::try_from(row).ok()?, u16::try_from(col).ok()?))
}

pub(crate) fn selection_for_render(selection: &TerminalSelection) -> TerminalSelection {
    let mut selection = *selection;
    let end = if selection.normalized().0 == selection.anchor {
        &mut selection.cursor
    } else {
        &mut selection.anchor
    };
    // Extend the larger endpoint to include both copy-mode cells while keeping the direction.
    end.col = end.col.saturating_add(1);
    selection
}

/// Whether the app permits this pane a caret at all; the child program still decides whether it
/// wants one, and the widget ANDs the two.
///
/// A pending prefix chord withholds the caret from *every* pane, not just the focused one: the next
/// keystroke belongs to rozi rather than to the shell, and a blinking caret in the pane says the
/// opposite. It is the same reasoning as hint mode, applied window-wide because the chord is.
fn app_allows_cursor(
    hint_target: Option<PaneId>,
    id: PaneId,
    exited: bool,
    chord_pending: bool,
) -> bool {
    hint_target != Some(id) && !exited && !chord_pending
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::state::PaneAlert;
    use tui_lipan::TestBackend;

    fn alert_test_pane() -> Pane {
        Pane::new(
            1,
            100,
            FloatRect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 24.0,
            },
        )
    }

    #[test]
    fn a_screenshot_flash_waits_for_the_pane_lifecycle_to_settle() {
        let mut pane = Pane::new(1, 100, FloatRect::default());
        pane.opening = false;
        pane.opening_animation = None;
        assert!(pane_lifecycle_settled(&pane, 1.0));
        assert!(!pane_lifecycle_settled(&pane, 0.0), "a hidden pane");

        pane.opening_animation = Some(crate::layout::anim::PaneAnimationSnapshot {
            spec: crate::layout::anim::builtin_animation(
                crate::layout::anim::PaneAnimationStyle::Scale,
            ),
            active: true,
            open_delay: std::time::Duration::ZERO,
        });
        assert!(
            !pane_lifecycle_settled(&pane, 1.0),
            "an opening pane heads for 1.0 while it still fades in"
        );

        pane.opening_animation = None;
        pane.closing = true;
        assert!(!pane_lifecycle_settled(&pane, 1.0), "a closing pane");
    }

    #[test]
    fn a_pane_screenshot_flash_covers_only_the_pane_in_its_namespace() {
        use crate::state::ScreenshotTarget;
        let mut state =
            crate::state::State::new(crate::config::Config::default(), Theme::default());
        state.runtime_epoch = 3;
        let flash = |state: &crate::state::State, kind| pane_screenshot_flash(state, 4, kind);

        let shared = ScreenshotTarget::Pane {
            id: 4,
            attachment: Some(3),
        };
        state.screenshot.flash_frame.set(Some((shared, 0.5)));
        assert_eq!(flash(&state, PaneKind::Tiled), Some(0.5));
        assert_eq!(flash(&state, PaneKind::Floating), Some(0.5));
        assert_eq!(flash(&state, PaneKind::Scratch), None);
        assert_eq!(flash(&state, PaneKind::Popup), None);
        assert_eq!(pane_screenshot_flash(&state, 5, PaneKind::Tiled), None);

        // Another attachment's pane 4, once the session has switched away from it.
        state.runtime_epoch = 4;
        assert_eq!(flash(&state, PaneKind::Tiled), None);

        let local = ScreenshotTarget::Pane {
            id: 4,
            attachment: None,
        };
        state.screenshot.flash_frame.set(Some((local, 0.5)));
        assert_eq!(flash(&state, PaneKind::Scratch), Some(0.5));
        assert_eq!(flash(&state, PaneKind::Popup), Some(0.5));
        assert_eq!(flash(&state, PaneKind::Tiled), None);

        state
            .screenshot
            .flash_frame
            .set(Some((ScreenshotTarget::Ui, 0.5)));
        assert_eq!(flash(&state, PaneKind::Tiled), None);
    }

    #[test]
    fn pane_alert_obeys_precedence_and_all_gates() {
        let mut config = PaneConfig::default();
        let mut pane = alert_test_pane();
        pane.terminal.reported_status = Some(crate::session::protocol::PaneStatus {
            value: "blocked".into(),
            reason: None,
            set_at: 0,
        });
        pane.terminal.finished_unseen = true;
        assert_eq!(
            pane_alert(&pane, false, &config, &Default::default()),
            Some((PaneAlert::Blocked, BadgeColor::Warning))
        );

        config.alert_colors.blocked = None;
        assert_eq!(
            pane_alert(&pane, false, &config, &Default::default()),
            Some((PaneAlert::Finished, BadgeColor::Success))
        );
        pane.terminal.finished_unseen = false;
        pane.terminal
            .reported_status
            .as_mut()
            .expect("status")
            .value = "working".into();
        config.alert_colors.working = Some(BadgeColor::Info);
        assert_eq!(
            pane_alert(&pane, false, &config, &Default::default()),
            Some((PaneAlert::Working, BadgeColor::Info))
        );

        pane.terminal
            .reported_status
            .as_mut()
            .expect("status")
            .value = "idle".into();
        pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("opencode", "OpenCode").into(),
            state: crate::session::protocol::DetectedAgentState::Blocked,
        });
        config.alert_colors.blocked = Some(BadgeColor::Error);
        assert_eq!(
            pane_alert(&pane, false, &config, &Default::default()),
            Some((PaneAlert::Blocked, BadgeColor::Error))
        );
        assert_eq!(
            pane_alert(&pane, true, &config, &Default::default()),
            Some((PaneAlert::Blocked, BadgeColor::Error)),
            "blocked stays lit on the focused pane until the agent is answered"
        );
        assert!(!pane_alert_breathes(PaneAlert::Blocked, &pane, true));
        assert!(pane_alert_breathes(PaneAlert::Blocked, &pane, false));
        assert!(pane_alert_breathes(PaneAlert::Finished, &pane, true));
        pane.see_blockers();
        assert!(!pane_alert_breathes(PaneAlert::Blocked, &pane, false));
        let mut screen = tui_lipan::TerminalScreen::new(24, 80, 100);
        screen.set_program_status_enabled(true);
        screen.process_bytes(b"\x1b]7501;state=blocked\x07");
        pane.terminal.program_status = screen.program_status_snapshot();
        pane.terminal.program_status_attention = true;
        assert!(
            pane_alert_breathes(PaneAlert::Blocked, &pane, false),
            "a program's unseen blocked report is news beside a seen agent"
        );
        pane.terminal.program_status_attention = false;
        pane.closing = true;
        assert_eq!(pane_alert(&pane, false, &config, &Default::default()), None);
        pane.closing = false;
        pane.terminal.status = ManagedTerminalStatus::Exited(0);
        assert_eq!(pane_alert(&pane, false, &config, &Default::default()), None);
        config.alert_border = AlertMode::Off;
        assert_eq!(pane_alert(&pane, false, &config, &Default::default()), None);
    }

    #[test]
    fn failed_generic_run_cannot_show_a_focused_success_border() {
        let mut pane = alert_test_pane();
        pane.terminal.reported_status = Some(crate::session::protocol::PaneStatus {
            value: "error".into(),
            reason: None,
            set_at: 0,
        });
        pane.terminal.finished_unseen = true;
        let edges = crate::update::session::status::update_agent_status_edge(
            &mut pane.terminal,
            Some("working"),
            Some(std::time::Duration::from_secs(12)),
            false,
            false,
        );
        pane.note_failures(&[]);
        assert!(!edges.finished);
        for focused in [true, false] {
            assert_eq!(
                pane_alert(&pane, focused, &PaneConfig::default(), &Default::default()),
                Some((PaneAlert::Error, BadgeColor::Error)),
                "the failure, never a success border"
            );
        }
    }

    #[test]
    fn a_failed_activity_or_agent_has_an_independent_urgent_alert() {
        let mut pane = alert_test_pane();
        let mut config = PaneConfig::default();
        pane.terminal.reported_status = Some(crate::session::protocol::PaneStatus {
            value: "error".into(),
            reason: None,
            set_at: 0,
        });
        pane.note_failures(&[]);
        assert_eq!(
            pane_alert(&pane, false, &config, &Default::default()),
            Some((PaneAlert::Error, BadgeColor::Error))
        );
        assert!(!PaneAlert::Error.is_calm());
        // A latch: it stays lit on the focused pane until the pane is used.
        assert_eq!(
            pane_alert(&pane, true, &config, &Default::default()),
            Some((PaneAlert::Error, BadgeColor::Error))
        );
        config.alert_colors.error = Some(BadgeColor::Info);
        assert_eq!(
            pane_alert(&pane, false, &config, &Default::default()),
            Some((PaneAlert::Error, BadgeColor::Info))
        );
        config.alert_colors.error = None;
        assert_eq!(pane_alert(&pane, false, &config, &Default::default()), None);
        config.alert_colors.error = Some(BadgeColor::Error);
        pane.terminal.detected_agent = Some(crate::session::protocol::DetectedAgent {
            blocker: None,
            agent: crate::session::protocol::AgentIdentity::new("codex", "Codex").into(),
            state: crate::session::protocol::DetectedAgentState::Working,
        });
        // The pane's agent reported the failure itself: the same alert.
        assert_eq!(
            pane_alert(&pane, false, &config, &Default::default()),
            Some((PaneAlert::Error, BadgeColor::Error))
        );
        let before = pane.failures();
        pane.terminal.reported_status = None;
        pane.note_failures(&before);
        assert_eq!(pane_alert(&pane, false, &config, &Default::default()), None);
        let row = serde_json::from_value(serde_json::json!({
            "id": "build", "title": "Build", "status": "error", "kind": "activity"
        }))
        .unwrap();
        pane.terminal.published_rows.push(row);
        pane.note_failures(&[]);
        assert_eq!(
            pane_alert(&pane, false, &config, &Default::default()),
            Some((PaneAlert::Error, BadgeColor::Error))
        );
    }

    #[test]
    fn osc_error_attention_is_red_and_independent_of_blocked_and_agent_attention() {
        let mut pane = alert_test_pane();
        let mut screen = tui_lipan::TerminalScreen::new(24, 80, 100);
        screen.set_program_status_enabled(true);
        screen.process_bytes(b"\x1b]7501;state=blocked\x07");
        pane.terminal.program_status = screen.program_status_snapshot();
        pane.terminal.program_status_attention = true;
        pane.terminal.finished_unseen = true;
        let mut config = PaneConfig::default();
        assert_eq!(
            pane_alert(&pane, true, &config, &Default::default()),
            Some((PaneAlert::Blocked, BadgeColor::Warning))
        );
        screen.process_bytes(b"\x1b]7501;state=error\x07");
        pane.terminal.program_status = screen.program_status_snapshot();
        config.alert_colors.blocked = None;
        assert_eq!(
            pane_alert(&pane, true, &config, &Default::default()),
            Some((PaneAlert::Error, BadgeColor::Error))
        );
        config.alert_colors.error = Some(BadgeColor::Info);
        assert_eq!(
            pane_alert(&pane, true, &config, &Default::default()),
            Some((PaneAlert::Error, BadgeColor::Info))
        );
        config.alert_colors.error = None;
        assert_eq!(
            pane_alert(&pane, true, &config, &Default::default()),
            Some((PaneAlert::Finished, BadgeColor::Success))
        );
        config.alert_colors.error = Some(BadgeColor::Error);
        pane.terminal.program_status_attention = false;
        assert_eq!(
            pane_alert(&pane, true, &config, &Default::default()),
            Some((PaneAlert::Finished, BadgeColor::Success))
        );
        pane.terminal.finished_unseen = false;
        assert_eq!(pane_alert(&pane, false, &config, &Default::default()), None);
    }

    #[test]
    fn alert_borders_pulse_only_in_pulse_mode_with_motion_on() {
        let theme = crate::state::ThemePreset::parse("one-dark")
            .unwrap()
            .theme();
        let mut config = PaneConfig {
            alert_border: AlertMode::Static,
            ..PaneConfig::default()
        };
        assert!(!pane_alert_pulses(
            &theme,
            BadgeColor::Error,
            &config,
            true,
            crate::layout::anim::WindowAnimationConfig::default(),
        ));
        config.alert_border = AlertMode::Pulse;
        let mut animations = crate::layout::anim::WindowAnimationConfig::default();
        assert!(pane_alert_pulses(
            &theme,
            BadgeColor::Error,
            &config,
            true,
            animations,
        ));
        animations.enabled = false;
        assert!(!pane_alert_pulses(
            &theme,
            BadgeColor::Error,
            &config,
            true,
            animations,
        ));
    }

    #[test]
    fn pane_frame_precedence_is_alert_then_remote_then_focus() {
        let theme = crate::state::ThemePreset::parse("one-dark")
            .unwrap()
            .theme();
        let alert = Some((PaneAlert::Blocked, BadgeColor::Error));
        assert_eq!(
            pane_frame_foreground_target(&theme, alert, true, true, true),
            crate::ops::theme::pane_frame_alert_foreground(&theme, BadgeColor::Error)
        );
        assert_eq!(
            pane_frame_foreground_target(&theme, None, true, true, true),
            theme.status.info
        );
        assert_eq!(
            pane_frame_foreground_target(&theme, None, false, true, true),
            crate::ops::theme::pane_frame_foreground(&theme, true, true)
        );
    }

    #[test]
    fn merged_frames_use_a_standalone_terminal_scrollbar() {
        assert!(matches!(
            pane_scrollbar_variant(PaneBorderMode::Merged, PaneKind::Tiled),
            ScrollbarVariant::Standalone
        ));
        assert!(matches!(
            pane_scrollbar_variant(PaneBorderMode::Separate, PaneKind::Tiled),
            ScrollbarVariant::Integrated
        ));
    }

    #[test]
    fn pane_has_tile_above_requires_the_gap_and_a_horizontal_overlap() {
        // Dividers mode: a `1` gap row between the tiles.
        let placements = vec![
            PanePlacement {
                id: 1,
                rect: rect(0.0, 0.0, 10.0, 10.0),
            },
            PanePlacement {
                id: 2,
                rect: rect(0.0, 11.0, 10.0, 10.0),
            },
            PanePlacement {
                id: 3,
                rect: rect(12.0, 11.0, 8.0, 10.0),
            },
        ];
        assert!(pane_has_tile_above(&placements, 2, 1.0));
        assert!(!pane_has_tile_above(&placements, 1, 1.0));
        // Pane 3 sits beside pane 1, not below it: no shared row.
        assert!(!pane_has_tile_above(&placements, 3, 1.0));
    }

    #[test]
    fn pane_has_tile_above_follows_the_merged_overlap_row() {
        // Merged mode: a `-1` gap, so the lower tile's top row is the upper tile's bottom row.
        let placements = vec![
            PanePlacement {
                id: 1,
                rect: rect(0.0, 0.0, 10.0, 10.0),
            },
            PanePlacement {
                id: 2,
                rect: rect(0.0, 9.0, 10.0, 10.0),
            },
            PanePlacement {
                id: 3,
                rect: rect(12.0, 9.0, 8.0, 10.0),
            },
        ];
        assert!(pane_has_tile_above(&placements, 2, -1.0));
        assert!(!pane_has_tile_above(&placements, 1, -1.0));
        assert!(!pane_has_tile_above(&placements, 3, -1.0));
    }

    #[test]
    fn hint_mode_and_exit_state_withhold_the_cursor() {
        // The pane wearing the hint labels loses its caret; its neighbors keep theirs.
        assert!(!app_allows_cursor(Some(7), 7, false, false));
        assert!(app_allows_cursor(Some(7), 8, false, false));
        assert!(app_allows_cursor(None, 7, false, false));
        assert!(!app_allows_cursor(None, 7, true, false));
        assert!(!app_allows_cursor(Some(7), 7, true, false));
    }

    #[test]
    fn hint_labels_show_only_the_keys_left_to_type() {
        assert_eq!(hint_label_remainder("sg", ""), Some("sg"));
        assert_eq!(hint_label_remainder("sg", "s"), Some("g"));
        assert_eq!(hint_label_remainder("ag", "s"), None);
    }

    #[test]
    fn hint_labels_follow_the_end_of_the_match_and_never_past_the_row() {
        let row = || vec![Span::new("x".repeat(20))];
        let snapshot = TerminalRenderSnapshot {
            color_lines: std::sync::Arc::new([row(), row()]),
            ..Default::default()
        };
        let hint = |spans: Vec<(usize, usize, usize)>| crate::ops::hints::HintMatch {
            spans: spans
                .into_iter()
                .map(
                    |(row, start_col, end_col)| tui_lipan::utils::hints::HintSpan {
                        row,
                        start_col,
                        end_col,
                    },
                )
                .collect(),
            text: String::new(),
            kind: crate::ops::hints::HintKind::Url,
        };

        // Room after the match: the label sits in the columns right after it.
        assert_eq!(
            hint_label_placement(&snapshot, &hint(vec![(0, 3, 9)]), "as"),
            (0, 9)
        );
        // A match filling the row to its edge gives up its last columns instead of the label.
        assert_eq!(
            hint_label_placement(&snapshot, &hint(vec![(0, 0, 20)]), "as"),
            (0, 18)
        );
        // A wrapped match is labelled where it ends, not where it starts.
        assert_eq!(
            hint_label_placement(&snapshot, &hint(vec![(0, 4, 20), (1, 0, 6)]), "a"),
            (1, 6)
        );
    }

    #[test]
    fn a_pending_chord_withholds_the_cursor_from_every_pane() {
        // Unlike hint mode, this is not scoped to one pane: the chord owns the whole window.
        assert!(!app_allows_cursor(None, 7, false, true));
        assert!(!app_allows_cursor(Some(7), 8, false, true));
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> FloatRect {
        FloatRect { x, y, w, h }
    }

    /// A vertical strip covers only what lies between the panes, never their side borders. With
    /// separate borders the terminal draws its scrollbar into that border column, and a strip on
    /// top of it swallows every scrollbar press.
    #[test]
    fn a_vertical_strip_stays_off_the_panes_side_borders() {
        let tiled = vec![
            (1, rect(0.0, 0.0, 10.0, 10.0)),
            (2, rect(11.0, 0.0, 10.0, 10.0)),
        ];
        let (vertical, horizontal) = resize_strip_hitboxes(&tiled, TileGap::DEFAULT, None, false);

        assert!(horizontal.is_empty());
        assert_eq!(vertical.len(), 1);
        // Pane 1 ends on column 9 and pane 2 starts on 11, so only column 10 is up for grabs.
        assert_eq!(vertical[0].rect, rect(10.0, 0.0, 1.0, 10.0));
    }

    /// A master stack that spills into a second column still offers one draggable boundary: the
    /// master's edge. The gutter between stack columns has no ratio behind it, so it gets no strip.
    #[test]
    fn master_stack_columns_offer_only_the_master_divider() {
        let mut placements = Vec::new();
        crate::layout::tiling::allocate_master(
            &[1, 2, 3, 4, 5, 6, 7],
            rect(0.0, 0.0, 200.0, 50.0),
            TileGap::DEFAULT,
            0.5,
            &mut placements,
        );
        let tiled: Vec<_> = placements.iter().map(|p| (p.id, p.rect)).collect();
        let stack_columns = tiled[1..]
            .iter()
            .map(|(_, r)| r.x.to_bits())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(stack_columns.len(), 2, "precondition: {tiled:?}");

        let (vertical, horizontal) =
            resize_strip_hitboxes(&tiled, TileGap::DEFAULT, Some(1), false);

        assert!(horizontal.is_empty());
        assert!(!vertical.is_empty());
        assert!(
            vertical.iter().all(|strip| strip.pane_id == 1),
            "a stack column gutter got a strip: {:?}",
            vertical
                .iter()
                .map(|s| (s.pane_id, s.rect))
                .collect::<Vec<_>>()
        );
    }

    /// Merged borders overlap by a column, leaving nothing between the panes: the strip falls
    /// back to the shared seam rather than to zero width.
    #[test]
    fn a_merged_vertical_strip_falls_back_to_the_shared_seam() {
        let gap = TileGap {
            horizontal: -1.0,
            vertical: -1.0,
        };
        let tiled = vec![
            (1, rect(0.0, 0.0, 10.0, 10.0)),
            (2, rect(9.0, 0.0, 10.0, 10.0)),
        ];
        let (vertical, _) = resize_strip_hitboxes(&tiled, gap, None, false);

        assert_eq!(vertical.len(), 1);
        assert_eq!(vertical[0].rect, rect(9.0, 0.0, 1.0, 10.0));
    }

    /// With no titlebar row there is nothing between the panes to grab - a stacked gap is zero
    /// even with separate borders - so the strip straddles the two touching border rows.
    #[test]
    fn stacked_resize_strips_cover_both_touching_borders() {
        let tiled = vec![
            (1, rect(0.0, 0.0, 10.0, 10.0)),
            (2, rect(0.0, 10.0, 10.0, 10.0)),
        ];
        let (vertical, horizontal) = resize_strip_hitboxes(&tiled, TileGap::DEFAULT, None, false);

        assert!(vertical.is_empty());
        assert_eq!(horizontal.len(), 1);
        assert_eq!(horizontal[0].rect, rect(0.0, 9.0, 10.0, 2.0));
    }

    #[test]
    fn resize_strip_junction_is_the_overlap_of_perpendicular_strips() {
        let mut tiled = vec![
            (1, rect(0.0, 0.0, 10.0, 10.0)),
            (2, rect(11.0, 0.0, 10.0, 10.0)),
            (3, rect(0.0, 10.0, 10.0, 10.0)),
            (4, rect(11.0, 10.0, 10.0, 10.0)),
        ];
        let (vertical, horizontal) = resize_strip_hitboxes(&tiled, TileGap::DEFAULT, None, false);
        let junctions = resize_junction_hitboxes(&vertical, &horizontal);

        assert_eq!(junctions.len(), 1, "coincident intersections must merge");
        assert_eq!(junctions[0].rect, rect(10.0, 9.0, 1.0, 2.0));

        // Offsetting the right divider by one row makes its handle overlap the left handle.
        // Grabbing that shared row should still select the divider on the grabbed side.
        tiled[1].1.h += 1.0;
        tiled[3].1.y += 1.0;
        let (vertical, horizontal) = resize_strip_hitboxes(&tiled, TileGap::DEFAULT, None, false);
        let junctions = resize_junction_hitboxes(&vertical, &horizontal);
        assert_eq!(junctions.len(), 1);
        assert_eq!(junctions[0].rect, rect(10.0, 9.0, 1.0, 3.0));
        assert_eq!(
            aligned_junction_targets(&junctions[0].vertical_targets, 10.0),
            vec![1]
        );
        assert_eq!(
            aligned_junction_targets(&junctions[0].vertical_targets, 11.0),
            vec![2]
        );
    }

    /// `titlebar = "bar"` with no gap (separate/merged): the lower pane's bar is the whole handle.
    #[test]
    fn a_titlebar_row_is_the_only_handle_on_a_stacked_boundary() {
        let gap = TileGap {
            horizontal: -1.0,
            vertical: 0.0,
        };
        let tiled = vec![
            (1, rect(0.0, 0.0, 10.0, 10.0)),
            (2, rect(0.0, 10.0, 10.0, 10.0)),
        ];
        let (_, horizontal) = resize_strip_hitboxes(&tiled, gap, None, true);

        assert_eq!(horizontal.len(), 1);
        let strip = horizontal[0];
        assert_eq!(strip.rect, rect(0.0, 10.0, 10.0, 1.0));
        assert_eq!(strip.pane_id, 1);
    }

    /// Dividers mode leaves a gap row above a bar titlebar for the drawn divider. Both that gap
    /// and the bar must be grabable - otherwise the visible divider is a dead cell.
    #[test]
    fn a_divider_above_a_titlebar_is_grabable_with_it() {
        let gap = TileGap {
            horizontal: 1.0,
            vertical: 1.0,
        };
        let tiled = vec![
            (1, rect(0.0, 0.0, 10.0, 10.0)),
            (2, rect(0.0, 11.0, 10.0, 10.0)),
        ];
        let (_, horizontal) = resize_strip_hitboxes(&tiled, gap, None, true);

        assert_eq!(horizontal.len(), 1);
        let strip = horizontal[0];
        assert_eq!(strip.rect, rect(0.0, 10.0, 10.0, 2.0));
        assert_eq!(strip.pane_id, 1);
    }

    /// Dividers without a bar: only the gap is the handle - never a content row of either pane.
    #[test]
    fn a_divider_gap_without_a_bar_is_the_only_handle() {
        let gap = TileGap {
            horizontal: 1.0,
            vertical: 1.0,
        };
        let tiled = vec![
            (1, rect(0.0, 0.0, 10.0, 10.0)),
            (2, rect(0.0, 11.0, 10.0, 10.0)),
        ];
        let (_, horizontal) = resize_strip_hitboxes(&tiled, gap, None, false);

        assert_eq!(horizontal.len(), 1);
        assert_eq!(horizontal[0].rect, rect(0.0, 10.0, 10.0, 1.0));
        assert_eq!(horizontal[0].pane_id, 1);
    }

    #[test]
    fn side_by_side_strip_covers_the_shared_seam_column() {
        let gap = TileGap {
            horizontal: -1.0,
            vertical: 0.0,
        };
        let tiled = vec![
            (1, rect(0.0, 0.0, 10.0, 10.0)),
            (2, rect(9.0, 0.0, 10.0, 10.0)),
        ];
        let (vertical, _) = resize_strip_hitboxes(&tiled, gap, None, true);

        assert_eq!(vertical.len(), 1);
        assert_eq!(vertical[0].pane_id, 1);
        assert_eq!(vertical[0].rect, rect(9.0, 0.0, 1.0, 10.0));
    }

    fn recording_backend() -> tui_lipan::TestBackend<AppRoot> {
        crate::test_support::isolate_user_dirs();
        let mut backend = tui_lipan::TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 80,
            h: 24,
        });
        let state = backend.state_mut();
        state.config.nerd_icons = false;
        let id = state.focused_pane().expect("a pane");
        let pane = crate::pane::lifecycle::find_pane_mut(state, id).expect("the focused pane");
        pane.opening = false;
        pane.terminal_active = true;
        pane.terminal.recording = true;
        backend
    }

    /// Two tiled panes showing `probe<id>`, the first focused, `unfocused_dim` at `dim`, and the
    /// canvas at `backdrop` with the palette to match, so panes draw it as their default background.
    fn dim_backend(dim: f32, backdrop: Color) -> TestBackend<AppRoot> {
        crate::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 80,
            h: 24,
        });
        backend.render();
        {
            let state = backend.state_mut();
            state.config.pane.unfocused_dim = dim;
            state.config.animations.session = crate::layout::anim::SessionAnimationStyle::Off;
            state.theme.surface.backdrop = backdrop;
            let workspace = &mut state.current_mut().workspaces[0];
            workspace.panes.clear();
            for id in [1, 2] {
                let mut pane = Pane::new(id, 100, FloatRect::default());
                pane.opening = false;
                pane.terminal_active = true;
                // Low enough to stay clear of a centered dialog.
                pane.terminal.with_screen_mut(|screen| {
                    screen.process_bytes(format!("\x1b[18;1Hprobe{id}").as_bytes());
                });
                workspace.panes.push(pane);
                crate::layout::tiling::append_tiled_window(workspace, id);
            }
            workspace.focused_pane = Some(1);
            state.current_mut().focused_pane = Some(1);
            crate::ops::theme::apply_terminal_palette_to_state(state);
        }
        backend.render();
        backend.advance(Duration::from_secs(1));
        backend
    }

    /// What a pane's `probe` text and the blank cell after it are drawn in.
    fn probe_colors(backend: &TestBackend<AppRoot>, id: PaneId) -> (Color, Color) {
        let frame = backend.capture_frame();
        let (row, column, text) = cell_at(&frame, &format!("probe{id}"))
            .unwrap_or_else(|| panic!("no probe{id}\n{}", frame.plain_text()));
        let blank = &frame.cells[row * usize::from(frame.width) + column + 8];
        assert_eq!(blank.symbol, " ", "{}", frame.plain_text());
        (text.fg, blank.bg)
    }

    #[test]
    fn theme_preview_fades_terminal_backgrounds_with_the_frame() {
        crate::test_support::on_large_stack(|| {
            let mut backend = dim_backend(0.0, Color::Rgb(6, 7, 15));
            let pane = crate::pane::lifecycle::find_pane_mut(backend.state_mut(), 1).unwrap();
            pane.terminal.with_screen_mut(|screen| {
                screen.process_bytes(b"\x1b[18;1Habc\x1b[40md\x1b[48;2;80;60;110me\x1b[0m ");
            });
            backend
                .dispatch(Msg::RunAction(crate::input::Action::OpenThemePicker))
                .unwrap();
            backend.advance(Duration::from_secs(1));
            let sample = |backend: &TestBackend<AppRoot>| {
                let frame = backend.capture_frame();
                let (row, col, _) = cell_at(&frame, "abcde").unwrap();
                let start = row * usize::from(frame.width) + col;
                let border = frame.cells[start - 1].bg;
                for offset in [0, 3, 5] {
                    assert_eq!(frame.cells[start + offset].bg, border, "column {offset}");
                }
                (border, frame.cells[start + 4].bg)
            };
            let before = sample(&backend).0;
            let index = crate::config::theme_choices()
                .iter()
                .position(|choice| choice.id() == "rozi-light")
                .unwrap();
            backend.dispatch(Msg::PreviewTheme(Some(index))).unwrap();
            let duration = backend.state().config.animations.focus_chrome_duration;
            backend.advance_frame(duration / 2);
            let (middle, explicit) = sample(&backend);
            backend.advance(duration);
            let (after, fixed) = sample(&backend);
            assert_ne!(before, middle);
            assert_ne!(middle, after);
            assert_eq!(explicit, fixed);
            assert_ne!(fixed, after);
            // Reverse direction mid-fade, as when moving quickly through the picker.
            backend.dispatch(Msg::PreviewTheme(None)).unwrap();
            backend.advance_frame(duration / 3);
            sample(&backend);
            backend.dispatch(Msg::PreviewTheme(Some(index))).unwrap();
            backend.advance_frame(duration / 3);
            sample(&backend);
            backend.dispatch(Msg::CloseThemePicker).unwrap();
            backend.advance_frame(duration / 2);
            sample(&backend);
            backend.advance(Duration::from_secs(1));
            assert_eq!(sample(&backend).0, before);
        });
    }

    #[test]
    fn reloading_a_theme_keeps_dimmed_and_highlighted_panes_on_their_own_frame_color() {
        crate::test_support::on_large_stack(|| {
            let mut backend = dim_backend(0.25, Color::Rgb(6, 7, 15));
            let state = backend.state_mut();
            state.config.pane.highlight_focused_background = true;
            state.theme.surface.backdrop = Color::Rgb(200, 201, 202);
            state.theme.surface.panel = Color::Rgb(230, 231, 232);
            crate::ops::theme::apply_terminal_palette_to_state(state);
            let duration = state.config.animations.focus_chrome_duration;
            backend.render();
            backend.advance_frame(duration / 2);
            let frame = backend.capture_frame();
            for label in ["probe1", "probe2"] {
                let (row, column, text) = cell_at(&frame, label).unwrap();
                let border = &frame.cells[row * usize::from(frame.width) + column - 1];
                assert_eq!(text.bg, border.bg, "{label}");
            }
        });
    }

    #[test]
    fn an_unfocused_pane_fades_toward_the_canvas_and_leaves_its_background_alone() {
        crate::test_support::on_large_stack(|| {
            // Toward the canvas on either theme polarity: darkening a light theme would not fade.
            for backdrop in [Color::Rgb(6, 7, 15), Color::Rgb(250, 250, 245)] {
                let off = dim_backend(0.0, backdrop);
                let (text, background) = probe_colors(&off, 1);
                assert_eq!(
                    probe_colors(&off, 2),
                    (text, background),
                    "off dims nothing"
                );

                let dimmed = dim_backend(0.25, backdrop);
                assert_eq!(
                    probe_colors(&dimmed, 1),
                    (text, background),
                    "the focused pane"
                );
                assert_eq!(
                    probe_colors(&dimmed, 2),
                    (text.blend_toward(backdrop, 0.25), background),
                    "the unfocused pane on {backdrop:?}"
                );
            }
        });
    }

    #[test]
    fn settings_previews_unfocused_dim_until_cancelled() {
        crate::test_support::on_large_stack(|| {
            use crate::state::SettingsAction;

            let backdrop = Color::Rgb(6, 7, 15);
            let mut backend = dim_backend(0.25, backdrop);
            let (focused, _) = probe_colors(&backend, 1);
            let (saved_dim, _) = probe_colors(&backend, 2);
            backend.state_mut().show_settings = true;
            backend
                .dispatch(Msg::SettingsActivate(SettingsAction::EditUnfocusedDim))
                .unwrap();
            backend.dispatch(Msg::SettingsPercentChanged(65)).unwrap();
            backend.advance(Duration::from_secs(1));
            assert_eq!(probe_colors(&backend, 1).0, focused);
            assert_eq!(
                probe_colors(&backend, 2).0,
                focused.blend_toward(backdrop, 0.65)
            );
            assert_eq!(backend.state().config.pane.unfocused_dim, 0.25);

            backend.dispatch(Msg::CloseSettingsNumberEditor).unwrap();
            backend.dispatch(Msg::CloseSettings).unwrap();
            backend.advance(Duration::from_secs(1));
            assert_eq!(probe_colors(&backend, 2).0, saved_dim);
        });
    }

    #[test]
    fn the_dim_follows_focus_and_eases_between_panes() {
        crate::test_support::on_large_stack(|| {
            let backdrop = Color::Rgb(6, 7, 15);
            let mut backend = dim_backend(0.25, backdrop);
            let (full, _) = probe_colors(&backend, 1);
            let (faded, _) = probe_colors(&backend, 2);
            assert_ne!(full, faded);

            let state = backend.state_mut();
            state.current_mut().workspaces[0].focused_pane = Some(2);
            state.current_mut().focused_pane = Some(2);
            let duration = state.config.animations.focus_chrome_duration;
            backend.render();
            backend.advance(duration / 2);
            let (easing, _) = probe_colors(&backend, 1);
            assert!(easing != full && easing != faded, "mid-fade: {easing:?}");

            backend.advance(Duration::from_secs(1));
            assert_eq!(probe_colors(&backend, 1).0, faded);
            assert_eq!(probe_colors(&backend, 2).0, full);
        });
    }

    #[test]
    fn a_pane_with_an_alert_keeps_its_full_strength() {
        crate::test_support::on_large_stack(|| {
            let mut backend = dim_backend(0.25, Color::Rgb(6, 7, 15));
            let (full, _) = probe_colors(&backend, 1);
            {
                let state = backend.state_mut();
                // Border only, so a content tint cannot account for the colour either way.
                state.config.pane.alert_paint = crate::state::PaneAlertPaint::Border;
                crate::pane::lifecycle::find_pane_mut(state, 2)
                    .unwrap()
                    .terminal
                    .error_unseen = true;
            }
            backend.render();
            backend.advance(Duration::from_secs(1));
            assert_eq!(probe_colors(&backend, 2).0, full);
        });
    }

    /// Shows a red picture in pane `id` and lets the frame settle.
    fn show_red_picture(backend: &mut TestBackend<AppRoot>, id: PaneId) {
        let command = format!(
            "\x1b_Ga=T,f=24,s=20,v=20,t=d,i=1;{}\x1b\\",
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                [255u8, 0, 0].repeat(20 * 20)
            )
        );
        crate::pane::lifecycle::find_pane_mut(backend.state_mut(), id)
            .unwrap()
            .terminal
            .with_screen_mut(|screen| {
                screen.set_cell_size(tui_lipan::TerminalCellSize {
                    width: 10,
                    height: 20,
                });
                screen.process_bytes(command.as_bytes());
            });
        backend.render();
        backend.advance(Duration::from_secs(1));
    }

    fn first_picture_pixel(backend: &TestBackend<AppRoot>) -> Vec<u8> {
        let frame = backend.capture_frame();
        let image = frame.images.first().expect("the picture is captured");
        image.rgba[..3].to_vec()
    }

    /// Following the fade would re-encode the picture on every frame of it, so a picture takes the
    /// strength the fade ends at while the text around it eases there.
    #[test]
    fn a_picture_switches_at_once_while_the_text_around_it_eases() {
        crate::test_support::on_large_stack(|| {
            let mut backend = dim_backend(0.25, Color::Rgb(6, 7, 15));
            let (full_text, _) = probe_colors(&backend, 1);
            let (faded_text, _) = probe_colors(&backend, 2);
            show_red_picture(&mut backend, 2);
            let faded_picture = first_picture_pixel(&backend);
            assert_ne!(faded_picture, [255, 0, 0]);
            let duration = backend.state().config.animations.focus_chrome_duration;
            let focus = |backend: &mut TestBackend<AppRoot>, id: PaneId| {
                let state = backend.state_mut();
                state.current_mut().workspaces[0].focused_pane = Some(id);
                state.current_mut().focused_pane = Some(id);
                backend.render();
                backend.advance(duration / 2);
            };

            focus(&mut backend, 2);
            let (easing, _) = probe_colors(&backend, 2);
            assert!(easing != full_text && easing != faded_text, "{easing:?}");
            assert_eq!(first_picture_pixel(&backend), [255, 0, 0], "gaining focus");

            backend.advance(Duration::from_secs(1));
            focus(&mut backend, 1);
            let (easing, _) = probe_colors(&backend, 2);
            assert!(easing != full_text && easing != faded_text, "{easing:?}");
            assert_eq!(first_picture_pixel(&backend), faded_picture, "losing focus");
        });
    }

    #[test]
    fn a_dimmed_pane_dims_its_pictures_too() {
        crate::test_support::on_large_stack(|| {
            let picture = |dim: f32| {
                let mut backend = dim_backend(dim, Color::Rgb(6, 7, 15));
                show_red_picture(&mut backend, 2);
                first_picture_pixel(&backend)
            };
            assert_eq!(picture(0.0), [255, 0, 0]);
            let dimmed = picture(0.25);
            assert!(
                dimmed[0] < 255,
                "the picture stayed at full strength: {dimmed:?}"
            );
        });
    }

    #[test]
    fn the_dim_does_not_compound_with_a_dialog_backdrop() {
        crate::test_support::on_large_stack(|| {
            let mut backend = dim_backend(0.25, Color::Rgb(6, 7, 15));
            backend
                .dispatch(Msg::RunAction(crate::input::Action::TogglePalette))
                .unwrap();
            backend.advance(Duration::from_secs(1));
            assert!(backend.state().show_palette);
            assert_eq!(
                probe_colors(&backend, 1).0,
                probe_colors(&backend, 2).0,
                "both panes sit under the one backdrop dim"
            );
        });
    }

    /// The cell holding the first `needle` on screen, and its row and column.
    fn cell_at<'a>(
        frame: &'a tui_lipan::capture::CapturedFrame,
        needle: &str,
    ) -> Option<(usize, usize, &'a tui_lipan::capture::CapturedCell)> {
        frame
            .to_fixed_grid_lines()
            .iter()
            .enumerate()
            .find_map(|(row, line)| {
                let column = line[..line.find(needle)?].chars().count();
                Some((row, column))
            })
            .map(|(row, column)| {
                let cell = &frame.cells[row * usize::from(frame.width) + column];
                (row, column, cell)
            })
    }

    #[test]
    fn a_recording_pane_ends_its_title_row_with_a_red_dot_in_every_titlebar_layout() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            a_recording_pane_ends_its_title_row_with_a_red_dot_in_every_titlebar_layout_body,
        );
    }

    fn a_recording_pane_ends_its_title_row_with_a_red_dot_in_every_titlebar_layout_body() {
        for &titlebar in PaneTitlebarMode::all() {
            let mut backend = recording_backend();
            backend.state_mut().config.pane.titlebar = titlebar;
            let id = backend.state().focused_pane().unwrap();
            crate::pane::lifecycle::find_pane_mut(backend.state_mut(), id)
                .unwrap()
                .identity
                .custom_title = Some("short title".into());
            backend.render();
            let frame = backend.capture_frame();
            let lines = frame.to_fixed_grid_lines();
            let error = backend.state().theme.status.error;
            let (row, column, dot) = cell_at(&frame, "● REC")
                .unwrap_or_else(|| panic!("{titlebar:?} draws no marker\n{}", lines.join("\n")));
            let title_at = lines[row].find("short title").unwrap_or_else(|| {
                panic!(
                    "{titlebar:?}: the marker is not on the title row\n{}",
                    lines.join("\n")
                )
            });
            assert!(
                lines[row][..title_at].chars().count() < column,
                "{titlebar:?}: the marker leads the title\n{}",
                lines[row]
            );
            let at = |offset: usize| &frame.cells[row * usize::from(frame.width) + column + offset];
            let rec = at(2);
            assert_eq!(rec.symbol, "R");
            // Red where red reads; a focused strip is often too close to it for that.
            let title = &frame.cells
                [row * usize::from(frame.width) + lines[row][..title_at].chars().count()];
            let expected =
                crate::ops::theme::recording_marker_color(&backend.state().theme, dot.bg, title.fg);
            assert_eq!(dot.fg, expected, "{titlebar:?}: the dot");
            assert_eq!(rec.fg, expected, "{titlebar:?}: `REC`");
            if !titlebar.fills_strip() {
                assert_eq!(
                    dot.fg, error,
                    "{titlebar:?}: the dot is not the error colour"
                );
            }
            assert!(
                !dot.modifiers.dim,
                "{titlebar:?}: the dot is dimmed at rest"
            );

            // A title too long for the row truncates before the marker, never over it.
            crate::pane::lifecycle::find_pane_mut(backend.state_mut(), id)
                .unwrap()
                .identity
                .custom_title = Some("a very long title ".repeat(12));
            backend.render();
            let text = backend.capture_frame().plain_text();
            assert!(
                text.contains("● REC"),
                "{titlebar:?}: a long title hides the marker\n{text}"
            );

            crate::pane::lifecycle::find_pane_mut(backend.state_mut(), id)
                .unwrap()
                .terminal
                .recording = false;
            backend.render();
            assert!(
                !backend.capture_frame().plain_text().contains("● REC"),
                "{titlebar:?} keeps the marker after the recording ended"
            );
        }
    }

    #[test]
    fn with_titles_hidden_the_dot_moves_to_the_border_corner_or_else_the_tab() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            with_titles_hidden_the_dot_moves_to_the_border_corner_or_else_the_tab_body,
        );
    }

    fn with_titles_hidden_the_dot_moves_to_the_border_corner_or_else_the_tab_body() {
        let mut backend = recording_backend();
        backend.state_mut().config.pane.show_titles = false;
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(
            text.contains("●─╮") || text.contains("●─┐"),
            "no dot in the border's top-right corner\n{text}"
        );
        assert!(
            !text.contains("● 1"),
            "the tab repeats a dot on screen\n{text}"
        );

        // No border and no title: the pane has nowhere to put it, so its tab does.
        backend.state_mut().config.pane.border_mode = PaneBorderMode::Dividers;
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(!text.contains("●─"), "{text}");
        assert!(text.contains("● 1"), "the recording is invisible\n{text}");
    }

    #[test]
    fn a_recording_on_another_workspace_marks_that_workspace_tab() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            a_recording_on_another_workspace_marks_that_workspace_tab_body,
        );
    }

    fn a_recording_on_another_workspace_marks_that_workspace_tab_body() {
        let mut backend = recording_backend();
        {
            let state = backend.state_mut();
            let mut pane = Pane::new(9, 100, FloatRect::default());
            pane.terminal.recording = true;
            state.current_mut().workspaces[1].panes.push(pane);
        }
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(text.contains("● 2"), "{text}");
        assert!(
            !text.contains("● 1"),
            "the workspace in view marks its pane's title instead\n{text}"
        );
    }

    #[test]
    fn a_fullscreen_pane_marks_the_recordings_it_covers() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(a_fullscreen_pane_marks_the_recordings_it_covers_body);
    }

    fn a_fullscreen_pane_marks_the_recordings_it_covers_body() {
        let mut backend = recording_backend();
        {
            let state = backend.state_mut();
            let mut pane = Pane::new(9, 100, FloatRect::default());
            pane.opening = false;
            pane.terminal_active = true;
            pane.fullscreen = true;
            state.current_mut().workspaces[0].panes.push(pane);
        }
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(
            text.contains("● 1 PANE REC"),
            "the fullscreen pane hides the recording\n{text}"
        );

        // It covers the workbar too, so a recording on another workspace needs the same marker.
        {
            let state = backend.state_mut();
            let recorded = state.current_mut().workspaces[0].panes.remove(0);
            state.current_mut().workspaces[1].panes.push(recorded);
        }
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(text.contains("● 1 PANE REC"), "{text}");

        // More than one counts them, still with one dot.
        {
            let state = backend.state_mut();
            let mut another = Pane::new(11, 100, FloatRect::default());
            another.terminal.recording = true;
            state.current_mut().workspaces[1].panes.push(another);
        }
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(
            text.contains("● 2 PANES REC") && text.matches('●').count() == 1,
            "{text}"
        );
        backend.state_mut().current_mut().workspaces[1].panes.pop();

        backend.state_mut().current_mut().workspaces[0].panes[0]
            .terminal
            .recording = true;
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(
            text.contains("● REC + 1 PANE") && text.matches('●').count() == 1,
            "one dot, then what else records\n{text}"
        );

        // Its own recording alone reads as usual.
        backend.state_mut().current_mut().workspaces[1]
            .panes
            .clear();
        backend.render();
        let text = backend.capture_frame().plain_text();
        assert!(text.contains("● REC") && !text.contains("pane"), "{text}");
    }

    #[test]
    fn a_workspace_tab_dot_blinks_without_the_tab_changing_width() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            a_workspace_tab_dot_blinks_without_the_tab_changing_width_body,
        );
    }

    fn a_workspace_tab_dot_blinks_without_the_tab_changing_width_body() {
        let mut backend = recording_backend();
        {
            let state = backend.state_mut();
            let mut pane = Pane::new(9, 100, FloatRect::default());
            pane.terminal.recording = true;
            state.current_mut().workspaces[1].panes.push(pane);
            state.config.animations.enabled = true;
            state.config.animations.focus_chrome = true;
            state.alert_pulse_armed = true;
        }
        let bar = |backend: &mut tui_lipan::TestBackend<AppRoot>, off: bool| {
            backend.state_mut().alert_pulse_calm_phase = off;
            backend.render();
            backend.capture_frame().to_fixed_grid_lines()[0].clone()
        };
        let lit = bar(&mut backend, false);
        let dark = bar(&mut backend, true);
        assert!(lit.contains("● 2"), "{lit}");
        assert!(!dark.contains('●') && dark.contains("  2"), "{dark}");
        let column = |line: &str| line[..line.find(" 3").unwrap()].chars().count();
        assert_eq!(
            column(&lit),
            column(&dark),
            "the tabs beside it move\n{lit}\n{dark}"
        );

        backend.state_mut().config.animations.enabled = false;
        assert!(
            bar(&mut backend, true).contains("● 2"),
            "it blinks with motion off"
        );
    }

    #[test]
    fn the_title_dot_vanishes_on_the_calm_phase_and_holds_steady_without_motion() {
        // Renders the whole app, a view tree deeper than the default test stack holds.
        crate::test_support::on_large_stack(
            the_title_dot_vanishes_on_the_calm_phase_and_holds_steady_without_motion_body,
        );
    }

    fn the_title_dot_vanishes_on_the_calm_phase_and_holds_steady_without_motion_body() {
        let mut backend = recording_backend();
        // Whether the dot is gone, with `REC` where it always is and never dimmed.
        let gone = |backend: &mut tui_lipan::TestBackend<AppRoot>| {
            backend.render();
            let frame = backend.capture_frame();
            let lines = frame.to_fixed_grid_lines();
            let (row, line) = lines
                .iter()
                .enumerate()
                .find(|(_, line)| line.contains(" REC"))
                .expect("a marker");
            let column = line[..line.find(" REC").unwrap()].chars().count();
            let label = &frame.cells[row * usize::from(frame.width) + column + 1];
            assert!(!label.modifiers.dim, "only the dot blinks, not `REC`");
            let dot = &frame.cells[row * usize::from(frame.width) + column - 1];
            (dot.symbol == " ", column)
        };
        {
            let state = backend.state_mut();
            state.config.animations.enabled = true;
            state.config.animations.focus_chrome = true;
            state.alert_pulse_armed = true;
            state.alert_pulse_calm_phase = true;
        }
        let (vanished, dark) = gone(&mut backend);
        assert!(vanished, "the dot only changes style instead of vanishing");
        backend.state_mut().alert_pulse_calm_phase = false;
        let (vanished, lit) = gone(&mut backend);
        assert!(!vanished);
        assert_eq!(dark, lit, "`REC` moves as the dot blinks");
        backend.state_mut().alert_pulse_calm_phase = true;
        backend.state_mut().config.animations.enabled = false;
        assert!(!gone(&mut backend).0, "the dot blinks with motion off");
    }
}
