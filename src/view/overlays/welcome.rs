use super::*;
use std::time::Duration;
use tui_lipan::animation::Easing;
use tui_lipan::{
    DocumentStyles, DocumentTableWidthMode, FloatRect, PointerShape, SearchEntry,
    TableRowSeparators, TransitionConfig,
};

use crate::ops::welcome::{TutorialMsg, titlebar_choice_index, workbar_choice_index};
use crate::state::{
    TutorialCorner, TutorialSetupRow, TutorialStage, TutorialState, TutorialTask,
    TutorialTaskStatus, TutorialTrack, WORKBAR_HEIGHT,
};

/// The rozi mark, sampled from `assets/logo.png`: two pixel rows per text row, drawn with half
/// blocks. `#` is the mark, `.` the background.
const LOGO: [&str; 24] = [
    "........##..##........",
    "......####..####......",
    "....######..######....",
    "..########..########..",
    ".#########..#########.",
    "##########..##########",
    "##########..##########",
    "##########..##########",
    "##########..##########",
    "########......########",
    "######..........######",
    "####....##........####",
    "###......##........###",
    "..........##..........",
    "..........##..........",
    "##.......##.........##",
    "####....##.####...####",
    "######..........######",
    ".######........######.",
    "...######....######...",
    ".....############.....",
    "......##########......",
    "........######........",
    "..........##..........",
];
/// The mark's own gradient, top to bottom: brand colours, the same in every theme.
pub(super) const LOGO_TOP: (u8, u8, u8) = (0xFD, 0x4A, 0x80);
pub(super) const LOGO_BOTTOM: (u8, u8, u8) = (0x98, 0x2B, 0xF2);
const LOGO_WIDTH: u16 = 22;
/// The logo column: the mark with breathing room on both sides.
const LOGO_COLUMN: u16 = LOGO_WIDTH + 6;

const WELCOME_WIDTH: u16 = 76;
/// Rows the welcome card takes beside its logo, and the smallest screen that shows it so.
const WELCOME_ROWS: u16 = 23;
const LOGO_MIN_VIEWPORT: (u16, u16) = (WELCOME_WIDTH + 2, WELCOME_ROWS);
/// Without the logo, the rows the whole invitation needs. A shorter screen gets the question alone.
const INVITATION_ROWS: u16 = 21;

const REFERENCE_WIDTH: u16 = 72;
/// Rows the words and keys take at their natural height, and the rows around the document: modal
/// border, top padding, and the hint row.
const REFERENCE_ROWS: u16 = 26;
const REFERENCE_CHROME: u16 = 6;

const SETUP_WIDTH: u16 = 56;
const COMPLETE_WIDTH: u16 = 78;
const COACH_WIDTH: u16 = 50;

/// Modal stages of the welcome / interactive tutorial (all but `Practice`).
/// The live `Practice` stage is non-modal and rendered via [`tutorial_coach_layer`].
pub(crate) fn welcome_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(tutorial) = ctx.state.tutorial.as_ref() else {
        return Spacer::new().into();
    };
    match tutorial.stage {
        TutorialStage::Welcome => welcome_stage_modal(ctx),
        TutorialStage::Reference => reference_stage_modal(ctx),
        TutorialStage::Setup => setup_stage_modal(ctx, tutorial),
        TutorialStage::Complete => complete_stage_modal(ctx, tutorial),
        TutorialStage::Practice => Spacer::new().into(),
    }
}

/// Stacked sub-dialogs above Quick setup: the shared choice sub-picker (`Borders…`, `Titlebar…`,
/// `Position…`) or the `Leave quick setup?` confirmation dialog.
pub(crate) fn tutorial_setup_sub_overlay(ctx: &Context<AppRoot>) -> Option<Element> {
    let tutorial = ctx.state.tutorial.as_ref()?;
    if tutorial.stage != TutorialStage::Setup || ctx.state.show_theme_picker {
        return None;
    }
    if let Some(choice) = tutorial.setup_choice.as_ref() {
        return Some(setup_choice_overlay(ctx, choice));
    }
    if tutorial.confirm_close {
        return Some(setup_confirm_close_overlay(ctx, tutorial));
    }
    None
}

fn setup_choice_overlay(
    ctx: &Context<AppRoot>,
    choice: &crate::state::TutorialSetupChoice,
) -> Element {
    let entries: Vec<SearchEntry<usize>> = choice
        .options
        .iter()
        .enumerate()
        .map(|(index, label)| {
            let mut entry = SearchEntry::item((*label).to_string(), index);
            if index == choice.original_index {
                entry = entry.description(picker_description("current"));
            }
            entry
        })
        .collect();
    let actions = vec![
        OverlayAction::new(
            "esc",
            "cancel",
            Msg::Tutorial(TutorialMsg::SetupChoiceCancel),
            true,
        )
        .hide_hint(),
    ];
    let palette = shared_search_palette::<usize>(ctx, Length::Auto, false)
        .entries(entries)
        .placeholder("Search…")
        .initial_selected_item_index(Some(choice.index))
        .sync_selection(true)
        .input_key_interceptor(overlay_interceptor(ctx, &actions))
        .on_select(ctx.link().callback(|event: SearchEvent<usize>| {
            Msg::Tutorial(TutorialMsg::SetupChoicePreview(event.item.value))
        }))
        .on_activate(ctx.link().callback(|event: SearchEvent<usize>| {
            Msg::Tutorial(TutorialMsg::SetupChoiceCommit(event.item.value))
        }));
    // Matches `nested_action_palette_modal` placement, but the three-pane preview behind shows the
    // choice live, so it must not dim.
    let modal = Modal::new()
        .title(choice.title)
        .title_style(modal_title_style(rozi_chrome(&ctx.state.theme)))
        .width(Length::Px(40))
        .height(Length::Auto)
        .max_height(Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT))
        .border_style(overlay_border_style(ctx))
        .frame_style(Style::new().bg(ctx.state.theme.surface.element))
        .padding(0)
        .animation(crate::view::animation::picker_animation_for_ctx(ctx))
        .dismiss_on_escape(false)
        .on_close(
            ctx.link()
                .callback(|_| Msg::Tutorial(TutorialMsg::SetupChoiceCancel)),
        )
        .child(palette);
    crate::view::stack_preview_modal(ctx, modal, ACTION_PALETTE_MAX_HEIGHT_PERCENT, 1)
        .key(settings_choice_key())
}

fn setup_confirm_close_overlay(ctx: &Context<AppRoot>, tutorial: &TutorialState) -> Element {
    let prefix = ctx.state.config.input.prefix.label();
    let palette_hint = match preferred_shortcut(ctx, "command-palette", &prefix) {
        Some(key) => format!("Commands ({key})"),
        None => "Commands".to_string(),
    };
    let detail = if tutorial.setup_modified(&ctx.state.config) {
        format!("Your changes are already saved. Reopen the tutorial anytime from {palette_hint}.")
    } else {
        format!("You can reopen the tutorial anytime from {palette_hint}.")
    };
    let buttons = [
        DialogButton::new(
            "Keep going",
            Msg::Tutorial(TutorialMsg::SetupCancelClose),
            Msg::Tutorial(TutorialMsg::FocusAnswer(DIALOG_REFUSE)),
        ),
        DialogButton::new(
            "Leave tour",
            Msg::CloseWelcome,
            Msg::Tutorial(TutorialMsg::FocusAnswer(DIALOG_AFFIRM)),
        ),
    ];
    dialog_overlay(
        ctx,
        DialogChrome {
            title: "Leave quick setup?",
            detail: Some(&detail),
            facts: &[],
            rows: None,
            highlight: None,
            caption: None,
            dim_behind: false,
            parent_reserve_percent: Some(ACTION_PALETTE_MAX_HEIGHT_PERCENT),
            layers: 1,
            key: Some("rozi-tutorial-confirm-close"),
            tone: None,
            light: None,
        },
        Msg::Tutorial(TutorialMsg::SetupCancelClose),
        &buttons,
    )
}

/// Non-modal floating coach HUD shown in a corner during `TutorialStage::Practice` while the user
/// creates, focuses, drags, and closes real panes.
///
/// While the centered `Welcome` or `Setup` modal is visible, this seeds the coach rect transition
/// at the modal's exact frame so entering `Practice` smoothly morphs and glides the card from the
/// center of the viewport down into its corner.
pub(crate) fn tutorial_coach_layer(
    ctx: &Context<AppRoot>,
    content: Rect,
) -> Option<(Rect, Element)> {
    let tutorial = ctx.state.tutorial.as_ref()?;
    let animate = ctx.state.config.animations.enabled;
    if tutorial.stage != TutorialStage::Practice {
        // When entering `Complete`, preserve the live coach rect & glow transitions so
        // `complete_stage_modal` can hero-morph smoothly from the corner HUD back to center.
        if animate && tutorial.stage != TutorialStage::Complete {
            let instant = crate::layout::anim::instant_transition();
            let total = tutorial.track_tasks().len().max(1) as f32;
            ctx.transition::<FloatRect>(
                "rozi-tutorial-coach-rect",
                modal_origin_rect(ctx, tutorial.stage),
                instant,
            );
            ctx.transition::<f32>("rozi-tutorial-coach-dock", 0.0, instant);
            ctx.transition::<f32>(
                "rozi-tutorial-coach-progress",
                tutorial.finished_count() as f32 / total,
                instant,
            );
            ctx.transition::<f32>("rozi-tutorial-coach-glow", 0.0, instant);
        }
        return None;
    }
    if content.w < 28 || content.h < 9 {
        return None;
    }

    let theme = &ctx.state.theme;
    let bar = if ctx.state.config.pane.show_workbar {
        WORKBAR_HEIGHT
    } else {
        0
    };
    let avail_h = content.h.saturating_sub(bar);
    if avail_h < 8 {
        return None;
    }

    let card_w = COACH_WIDTH.min(content.w.saturating_sub(2)).max(26);
    let compact = avail_h < 20;
    let inner_w = card_w.saturating_sub(4);

    let track_tasks = tutorial.track_tasks();
    let total_tasks = track_tasks.len().max(1);
    let active_task = tutorial.current_task();
    let celebrating = tutorial.celebrating_step == Some(tutorial.active_task);
    let live_panes = ctx
        .state
        .active_workspace_ref()
        .panes
        .iter()
        .filter(|pane| !pane.closing)
        .count();

    let (raw_tip_line, hint_rows) = practice_task_copy(ctx, tutorial, active_task, live_panes);
    let tip_line = if celebrating && tutorial.pending_complete {
        "All set — press Esc to go on.".to_string()
    } else if celebrating {
        active_task.feedback().to_string()
    } else {
        raw_tip_line
    };
    let tip_lines = wrapped_lines(&tip_line, inner_w.saturating_sub(2));
    let hint_lines: u16 = hint_rows
        .iter()
        .map(|row| {
            let prefix = if row.done.is_some() { "○ " } else { "" };
            wrapped_lines(
                &format!("{prefix}{}{}", row.label, row.hint),
                inner_w.saturating_sub(2),
            )
        })
        .sum();
    let active_expanded = tutorial.tasks.get(tutorial.active_task)
        == Some(&TutorialTaskStatus::Pending)
        || celebrating;

    let show_modifier_tip = ctx.state.config.input.modifier_shortcuts && !compact;

    // Calculate exact card height so the floating frame fits snugly with zero clipping.
    let mut body_rows: u16 = 0;
    body_rows += 1; // header row
    body_rows += 1; // progress bar
    if show_modifier_tip {
        body_rows += 1; // modifier equivalence tip
    }
    body_rows += 1; // blank separator
    if compact {
        body_rows += 1; // active title
        body_rows += tip_lines;
        body_rows += hint_lines;
    } else if active_expanded {
        // Inactive task lines + active task (title + tip + hint/sub-check rows)
        body_rows += (total_tasks.saturating_sub(1)) as u16;
        body_rows += 1; // active title
        body_rows += tip_lines;
        body_rows += hint_lines;
    } else {
        body_rows += total_tasks as u16;
    }
    body_rows += 2; // separator + footer row

    let card_h = (body_rows + 2).min(avail_h);

    let dock_transition = if animate {
        TransitionConfig {
            duration: Duration::from_millis(340),
            easing: Easing::EaseInOutCubic,
        }
    } else {
        crate::layout::anim::instant_transition()
    };
    let dock = ctx.transition::<f32>("rozi-tutorial-coach-dock", 1.0, dock_transition);
    let rect_transition = if !animate {
        crate::layout::anim::instant_transition()
    } else if dock < 0.99 {
        // Initial hero morph gliding from the centered Welcome / Quick setup modal into the corner.
        dock_transition
    } else {
        TransitionConfig {
            duration: Duration::from_millis(220),
            easing: Easing::EaseInOutCubic,
        }
    };
    let progress_transition = if animate {
        TransitionConfig {
            duration: Duration::from_millis(280),
            easing: Easing::EaseOutQuad,
        }
    } else {
        crate::layout::anim::instant_transition()
    };
    let glow_transition = if animate {
        TransitionConfig {
            duration: Duration::from_millis(200),
            easing: Easing::EaseOutQuad,
        }
    } else {
        crate::layout::anim::instant_transition()
    };

    let target_rect = coach_rect(
        content,
        tutorial.corner,
        ctx.state.config.pane.show_workbar,
        ctx.state.config.pane.workbar_at_bottom,
        ctx.state.config.pane.workbar_gap,
        card_w,
        card_h,
    );
    let animated_rect = ctx.transition::<FloatRect>(
        "rozi-tutorial-coach-rect",
        FloatRect {
            x: f32::from(target_rect.x),
            y: f32::from(target_rect.y),
            w: f32::from(target_rect.w),
            h: f32::from(target_rect.h),
        },
        rect_transition,
    );
    let w = animated_rect.w.round().clamp(1.0, f32::from(content.w)) as u16;
    let h = animated_rect.h.round().clamp(1.0, f32::from(content.h)) as u16;
    let max_x = i32::from(content.x) + i32::from(content.w.saturating_sub(w));
    let max_y = i32::from(content.y) + i32::from(content.h.saturating_sub(h));
    let rect = Rect {
        x: (animated_rect.x.round() as i32).clamp(i32::from(content.x), max_x) as i16,
        y: (animated_rect.y.round() as i32).clamp(i32::from(content.y), max_y) as i16,
        w,
        h,
    };

    let target_fraction = tutorial.finished_count() as f32 / total_tasks as f32;
    let animated_fraction = f64::from(ctx.transition::<f32>(
        "rozi-tutorial-coach-progress",
        target_fraction,
        progress_transition,
    ));

    let glow = ctx.transition::<f32>(
        "rozi-tutorial-coach-glow",
        if celebrating { 1.0 } else { 0.0 },
        glow_transition,
    );
    let border_color =
        if crate::ops::theme::chrome_colors_animate(theme.border_active, theme.status.success) {
            theme.border_active.blend_toward(theme.status.success, glow)
        } else if celebrating {
            theme.status.success
        } else {
            theme.border_active
        };

    let part = if inner_w >= 36 {
        format!(" · {}", tutorial.track.part_label())
    } else {
        String::new()
    };
    let header = HStack::new()
        .height(Length::Px(1))
        .child(
            Text::from_spans([
                Span::new(tutorial.track.header_label()).style(rozi_fg(theme).bold()),
                Span::new(part).style(fg_only(&theme.muted)),
                Span::new(format!("  {}/{}", tutorial.finished_count(), total_tasks)).style(
                    if celebrating {
                        Style::new().fg(theme.status.success).bold()
                    } else {
                        fg_only(&theme.muted)
                    },
                ),
            ])
            .overflow(Overflow::Clip)
            .width(Length::Flex(1)),
        )
        .child(coach_icon_button(
            ctx,
            "⇄",
            "Move tour card",
            Msg::Tutorial(TutorialMsg::CycleCorner),
        ))
        .child(Text::new(" ").style(fg_only(&theme.muted)))
        .child(coach_icon_button(ctx, "×", "Close tour", Msg::CloseWelcome));

    let progress = practice_progress_bar(theme, animated_fraction, border_color);

    let mut tasks_stack = VStack::new().height(Length::Flex(1));

    if compact {
        tasks_stack = push_active_task(
            tasks_stack,
            theme,
            active_task,
            celebrating,
            &tip_line,
            &hint_rows,
        );
    } else {
        for (index, task) in track_tasks.iter().copied().enumerate() {
            let status = tutorial
                .tasks
                .get(index)
                .copied()
                .unwrap_or(TutorialTaskStatus::Pending);
            let expanded = index == tutorial.active_task
                && (status == TutorialTaskStatus::Pending || celebrating);
            if expanded {
                tasks_stack =
                    push_active_task(tasks_stack, theme, task, celebrating, &tip_line, &hint_rows);
            } else {
                let (glyph, glyph_style, title_style) = match status {
                    TutorialTaskStatus::Done => (
                        "✓ ",
                        Style::new().fg(theme.status.success).bold(),
                        fg_only(&theme.muted),
                    ),
                    TutorialTaskStatus::Skipped => {
                        ("· ", fg_only(&theme.muted), fg_only(&theme.muted))
                    }
                    TutorialTaskStatus::Pending => {
                        ("○ ", fg_only(&theme.muted), fg_only(&theme.muted))
                    }
                };
                tasks_stack = tasks_stack.child(
                    Text::from_spans([
                        Span::new(glyph).style(glyph_style),
                        Span::new(task.title()).style(title_style),
                    ])
                    .overflow(Overflow::Ellipsis)
                    .height(Length::Px(1)),
                );
            }
        }
    }

    let footer = HStack::new()
        .height(Length::Px(1))
        .child(coach_text_button(
            ctx,
            "setup",
            Msg::Tutorial(TutorialMsg::BackToSetup),
            fg_only(&theme.muted),
        ))
        .child(Text::new("  ").style(fg_only(&theme.muted)))
        .child(coach_text_button(
            ctx,
            "skip step",
            Msg::Tutorial(TutorialMsg::SkipTask),
            fg_only(&theme.primary).bold(),
        ))
        .child(Spacer::new().width(Length::Flex(1)))
        .child(coach_text_button(
            ctx,
            "finish",
            Msg::Tutorial(TutorialMsg::FinishPractice),
            rozi_fg(theme).bold(),
        ));

    let mut stack = VStack::new()
        .height(Length::Flex(1))
        .padding((0, 1))
        .child(header)
        .child(progress);
    if show_modifier_tip {
        let prefix = ctx.state.config.input.prefix.label();
        let mod_label = ctx.state.config.input.modifier.label();
        stack = stack.child(
            Text::from_spans([
                Span::new("Tip: ").style(fg_only(&theme.muted)),
                Span::new(prefix).style(fg_only(&theme.primary).bold()),
                Span::new(" and ").style(fg_only(&theme.muted)),
                Span::new(mod_label).style(fg_only(&theme.primary).bold()),
                Span::new(" work interchangeably").style(fg_only(&theme.muted)),
            ])
            .overflow(Overflow::Clip)
            .height(Length::Px(1)),
        );
    }
    let stack = stack
        .child(Spacer::new().height(Length::Px(1)))
        .child(tasks_stack)
        .child(footer);

    let frame = Frame::new()
        .border_style(overlay_border_style(ctx))
        .border_merge_mode(BorderMergeMode::Replace)
        .style(Style::new().bg(theme.surface.element).fg(border_color))
        .width(Length::Px(rect.w))
        .height(Length::Px(rect.h))
        .child(stack);

    Some((rect, frame.into()))
}

struct TutorialHintRow {
    label: &'static str,
    hint: String,
    accent_hint: bool,
    done: Option<bool>,
}

impl TutorialHintRow {
    fn plain(label: &'static str, hint: String, accent_hint: bool) -> Self {
        Self {
            label,
            hint,
            accent_hint,
            done: None,
        }
    }

    fn subcheck(label: &'static str, hint: String, accent_hint: bool, done: bool) -> Self {
        Self {
            label,
            hint,
            accent_hint,
            done: Some(done),
        }
    }
}

fn push_active_task(
    stack: VStack,
    theme: &Theme,
    task: TutorialTask,
    celebrating: bool,
    tip: &str,
    hint_rows: &[TutorialHintRow],
) -> VStack {
    let (marker_glyph, marker_style, title_style, tip_style) = if celebrating {
        (
            "✓ ",
            Style::new().fg(theme.status.success).bold(),
            Style::new().fg(theme.status.success).bold(),
            Style::new().fg(theme.status.success),
        )
    } else {
        (
            "● ",
            rozi_fg(theme).bold(),
            fg_only(&theme.primary).bold(),
            fg_only(&theme.muted).italic(),
        )
    };
    let mut stack = stack
        .child(
            Text::from_spans([
                Span::new(marker_glyph).style(marker_style),
                Span::new(task.title()).style(title_style),
            ])
            .overflow(Overflow::Ellipsis)
            .height(Length::Px(1)),
        )
        .child(
            HStack::new()
                .height(Length::Auto)
                .padding((0, 0, 0, 2))
                .child(
                    Text::new(tip)
                        .overflow(Overflow::Wrap)
                        .width(Length::Flex(1))
                        .style(tip_style),
                ),
        );
    for row in hint_rows {
        let pending_hint_style = if row.accent_hint {
            Style::new().fg(theme.status.info).bold()
        } else {
            fg_only(&theme.primary)
        };
        let done = row.done.map(|d| d || celebrating);
        let mut spans = Vec::with_capacity(3);
        let (label_style, hint_style) = match done {
            Some(true) => {
                spans.push(Span::new("✓ ").style(Style::new().fg(theme.status.success).bold()));
                (Style::new().fg(theme.status.success), fg_only(&theme.muted))
            }
            Some(false) => {
                spans.push(Span::new("○ ").style(fg_only(&theme.muted)));
                (fg_only(&theme.muted), pending_hint_style)
            }
            None => (fg_only(&theme.muted), pending_hint_style),
        };
        spans.push(Span::new(row.label).style(label_style));
        spans.push(Span::new(row.hint.as_str()).style(hint_style));
        stack = stack.child(
            HStack::new()
                .height(Length::Auto)
                .padding((0, 0, 0, 2))
                .child(
                    Text::from_spans(spans)
                        .overflow(Overflow::Wrap)
                        .width(Length::Flex(1)),
                ),
        );
    }
    stack
}

fn tutorial_modal_animation(ctx: &Context<AppRoot>) -> Option<tui_lipan::VisibilityAnimation> {
    crate::view::animation::picker_animation_for_ctx(ctx).map(|animation| {
        animation.exit(TransitionConfig {
            duration: Duration::ZERO,
            easing: Easing::Linear,
        })
    })
}

fn modal_origin_rect(ctx: &Context<AppRoot>, stage: TutorialStage) -> FloatRect {
    let viewport = ctx.viewport();
    match stage {
        TutorialStage::Setup => {
            let w = SETUP_WIDTH.min(viewport.w.saturating_sub(4)).max(36);
            let reserved_h =
                Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT).resolve(viewport.h, 0);
            let h = 27u16.min(reserved_h).max(10).min(viewport.h);
            let x = viewport.w.saturating_sub(w) / 2;
            let y = viewport.h.saturating_sub(reserved_h) / 2;
            FloatRect {
                x: f32::from(x),
                y: f32::from(y),
                w: f32::from(w),
                h: f32::from(h),
            }
        }
        TutorialStage::Welcome | TutorialStage::Reference => {
            let w = WELCOME_WIDTH.min(viewport.w.saturating_sub(2));
            let h = WELCOME_ROWS.min(viewport.h.saturating_sub(2));
            let x = viewport.w.saturating_sub(w) / 2;
            let y = viewport.h.saturating_sub(h) / 2;
            FloatRect {
                x: f32::from(x),
                y: f32::from(y),
                w: f32::from(w),
                h: f32::from(h),
            }
        }
        TutorialStage::Complete => {
            let w = COMPLETE_WIDTH.min(viewport.w.saturating_sub(4)).max(36);
            let h = 18u16.min(viewport.h.saturating_sub(2));
            let x = viewport.w.saturating_sub(w) / 2;
            let y = viewport.h.saturating_sub(h) / 2;
            FloatRect {
                x: f32::from(x),
                y: f32::from(y),
                w: f32::from(w),
                h: f32::from(h),
            }
        }
        TutorialStage::Practice => FloatRect::default(),
    }
}

fn wrapped_lines(text: &str, width: u16) -> u16 {
    let width = usize::from(width.max(8));
    let chars = text.chars().count();
    chars.max(1).div_ceil(width).min(4) as u16
}

fn coach_rect(
    content: Rect,
    corner: TutorialCorner,
    show_workbar: bool,
    workbar_at_bottom: bool,
    workbar_gap: bool,
    card_w: u16,
    card_h: u16,
) -> Rect {
    let bar = if show_workbar {
        WORKBAR_HEIGHT + u16::from(workbar_gap)
    } else {
        0
    };
    let top_min = if show_workbar && !workbar_at_bottom {
        bar.saturating_add(1)
    } else {
        1
    };
    let bottom_limit = if show_workbar && workbar_at_bottom {
        content.h.saturating_sub(bar).saturating_sub(1)
    } else {
        content.h.saturating_sub(1)
    };
    let left_x = 2_u16.min(content.w.saturating_sub(card_w));
    let right_x = content.w.saturating_sub(card_w).saturating_sub(2);
    let top_y = top_min.min(content.h.saturating_sub(card_h));
    let bottom_y = bottom_limit
        .saturating_sub(card_h)
        .max(top_min.min(bottom_limit.saturating_sub(card_h)));

    let (x, y) = match corner {
        TutorialCorner::BottomRight => (right_x, bottom_y),
        TutorialCorner::TopRight => (right_x, top_y),
        TutorialCorner::BottomLeft => (left_x, bottom_y),
        TutorialCorner::TopLeft => (left_x, top_y),
    };
    Rect {
        x: i16::try_from(x).unwrap_or(0),
        y: i16::try_from(y).unwrap_or(0),
        w: card_w,
        h: card_h,
    }
}

fn coach_icon_button(ctx: &Context<AppRoot>, glyph: &str, name: &str, msg: Msg) -> Element {
    let theme = &ctx.state.theme;
    Element::from(
        MouseRegion::new()
            .on_click(ctx.link().callback(move |_| msg.clone()))
            .hover_effect(VisualEffect::transform_bg(crate::view::hover_lift()))
            .child(Element::from(Text::new(glyph).style(fg_only(&theme.muted))).semantic_hidden()),
    )
    .semantic_role(tui_lipan::automation::SemanticRole::Button)
    .semantic_name(name.to_string())
}

fn coach_text_button(ctx: &Context<AppRoot>, label: &str, msg: Msg, style: Style) -> Element {
    Element::from(
        MouseRegion::new()
            .on_click(ctx.link().callback(move |_| msg.clone()))
            .hover_effect(VisualEffect::transform_bg(crate::view::hover_lift()))
            .child(Element::from(Text::new(label).style(style)).semantic_hidden()),
    )
    .semantic_role(tui_lipan::automation::SemanticRole::Button)
    .semantic_name(label.to_string())
}

fn practice_task_copy(
    ctx: &Context<AppRoot>,
    tutorial: &TutorialState,
    task: TutorialTask,
    live_panes: usize,
) -> (String, Vec<TutorialHintRow>) {
    let prefix = ctx.state.config.input.prefix.label();

    match task {
        TutorialTask::SpawnPane => {
            let key = preferred_shortcut(ctx, "spawn", &prefix)
                .unwrap_or_else(|| format!("{prefix} Enter"));
            let can_split = ctx
                .state
                .focused_pane()
                .is_some_and(|id| crate::ops::context_menu::pane_can_split(&ctx.state, id));
            let menu_item = if can_split {
                "Split right / down"
            } else {
                "New pane"
            };
            let mouse = pane_menu_task_hint(ctx, menu_item);
            (
                "New panes tile side by side automatically.".to_string(),
                vec![
                    TutorialHintRow::plain("Key   ", key, true),
                    TutorialHintRow::plain("Mouse ", mouse, false),
                ],
            )
        }
        TutorialTask::SwitchFocus => {
            let key = focus_keys(ctx, &prefix).unwrap_or_else(|| "Arrow keys or Tab".to_string());
            let mouse = if ctx.state.config.pane.focus_on_hover {
                "Hover or click another pane".to_string()
            } else {
                "Click another pane".to_string()
            };
            let tip = if live_panes < 2 {
                format!("Open a second pane ({prefix} Enter) first, or skip.")
            } else {
                "Try both keyboard and mouse to move focus.".to_string()
            };
            (
                tip,
                vec![
                    TutorialHintRow::subcheck("Key   ", key, true, tutorial.switch_focus.key),
                    TutorialHintRow::subcheck("Mouse ", mouse, false, tutorial.switch_focus.mouse),
                ],
            )
        }
        TutorialTask::RearrangePane => {
            let swap_key = swap_keys(ctx, &prefix).unwrap_or_else(|| format!("{prefix} H J K L"));
            let drag = format!("{prefix}, drag a pane");
            let tip = if live_panes < 2 {
                format!("Open a second pane ({prefix} Enter) first, or skip.")
            } else if ctx.state.config.pane.drop_preview {
                "Capitals mean Shift (H ≠ h); watch the drop mark.".to_string()
            } else {
                "Capitals mean Shift (H ≠ h). Try both:".to_string()
            };
            (
                tip,
                vec![
                    TutorialHintRow::subcheck("Key   ", swap_key, true, tutorial.rearrange.key),
                    TutorialHintRow::subcheck("Mouse ", drag, false, tutorial.rearrange.mouse),
                ],
            )
        }
        TutorialTask::ClosePane => {
            let chord = preferred_shortcut(ctx, "close", &prefix);
            let key = match chord {
                Some(c) => format!("{c}  (or type exit)"),
                None => "Type exit in the shell".to_string(),
            };
            let tip = if live_panes <= 1 {
                "Only 1 pane open — spawn a spare first, or skip.".to_string()
            } else {
                "Tidies the workspace and expands what's left.".to_string()
            };
            let mouse = pane_menu_task_hint(ctx, "Close");
            (
                tip,
                vec![
                    TutorialHintRow::plain("Key   ", key, true),
                    TutorialHintRow::plain("Mouse ", mouse, false),
                ],
            )
        }
        TutorialTask::OpenPalette => {
            let palette = preferred_shortcut(ctx, "command-palette", &prefix);
            let help = preferred_shortcut(ctx, "help", &prefix);
            let palette_hint = match (palette, ctx.state.config.pane.show_workbar) {
                (Some(p), true) => format!("{p} · or click rozi badge"),
                (Some(p), false) => p,
                (None, true) => "Click the rozi badge on the workbar".to_string(),
                (None, false) => "Open Command Palette".to_string(),
            };
            let keys_hint = match help {
                Some(h) => format!("{h}  (rebind any key here)"),
                None => "Open Keybindings from palette".to_string(),
            };
            (
                "Every command and key can be customized.".to_string(),
                vec![
                    TutorialHintRow::subcheck(
                        "Palette ",
                        palette_hint,
                        true,
                        tutorial.discovery.palette,
                    ),
                    TutorialHintRow::subcheck(
                        "Keys    ",
                        keys_hint,
                        true,
                        tutorial.discovery.keybindings,
                    ),
                ],
            )
        }
        TutorialTask::SwitchWorkspace => {
            let home_num = tutorial.power.home_workspace + 1;
            let target_num = if home_num == 1 { 2 } else { 1 };
            let click_clause = if ctx.state.config.pane.show_workbar {
                format!(" or click tab {target_num}")
            } else {
                String::new()
            };
            let back_clause = if ctx.state.config.pane.show_workbar {
                format!(" or click tab {home_num}")
            } else {
                String::new()
            };
            (
                "Each session holds nine clean workspaces.".to_string(),
                vec![
                    TutorialHintRow::subcheck(
                        "Switch ",
                        format!("{prefix} {target_num}{click_clause}"),
                        true,
                        tutorial.power.left_home,
                    ),
                    TutorialHintRow::subcheck(
                        "Return ",
                        format!("{prefix} {home_num}{back_clause}"),
                        true,
                        tutorial.power.returned_home,
                    ),
                ],
            )
        }
        TutorialTask::ResizeAndLayouts => {
            let resize_key = preferred_shortcut(ctx, "resize-mode", &prefix)
                .unwrap_or_else(|| format!("{prefix} r"));
            let layouts_key = preferred_shortcut(ctx, "choose-layout", &prefix)
                .or_else(|| preferred_shortcut(ctx, "toggle-layout", &prefix))
                .unwrap_or_else(|| format!("{prefix} M"));
            let resize_hint = format!("{resize_key} → hjkl · {prefix}, RMB drag");
            (
                "Resize a pane live or switch the layout.".to_string(),
                vec![
                    TutorialHintRow::subcheck(
                        "Resize  ",
                        resize_hint,
                        true,
                        tutorial.power.resized,
                    ),
                    TutorialHintRow::subcheck(
                        "Layouts ",
                        format!("{layouts_key}  (pick or cycle)"),
                        true,
                        tutorial.power.layouts,
                    ),
                ],
            )
        }
        TutorialTask::FloatingPanes => {
            let float_key = preferred_shortcut(ctx, "toggle-float", &prefix)
                .unwrap_or_else(|| format!("{prefix} t"));
            let pin_key = preferred_shortcut(ctx, "toggle-pin", &prefix)
                .unwrap_or_else(|| format!("{prefix} T"));
            let min_key = preferred_shortcut(ctx, "minimize-pane", &prefix)
                .unwrap_or_else(|| format!("{prefix} z"));
            let min_all_key = preferred_shortcut(ctx, "toggle-minimize-all", &prefix);
            let min_hint = match min_all_key {
                Some(all) => {
                    let short = all
                        .strip_prefix(&prefix)
                        .map_or(all.as_str(), str::trim_start);
                    format!("{min_key}  (tray · {short} all)")
                }
                None => format!("{min_key}  (minimize to tray)"),
            };
            let drag_hint = format!("{prefix}, drag pane");
            let p = tutorial.power;
            (
                "Float, move, pin, or minimize to the tray.".to_string(),
                vec![
                    TutorialHintRow::subcheck(
                        "Float ",
                        format!("{float_key}  (toggle floating)"),
                        true,
                        p.floated,
                    ),
                    TutorialHintRow::subcheck(
                        "Key   ",
                        format!("{prefix} H J K L  (hold Shift)"),
                        true,
                        p.float_move_key,
                    ),
                    TutorialHintRow::subcheck("Mouse ", drag_hint, false, p.float_move_mouse),
                    TutorialHintRow::subcheck(
                        "Pin   ",
                        format!("{pin_key}  (stay on all tabs)"),
                        true,
                        p.pinned,
                    ),
                    TutorialHintRow::subcheck("Hide  ", min_hint, true, p.minimized),
                ],
            )
        }
        TutorialTask::ScratchpadAndSidebar => {
            let scratch_key = preferred_shortcut(ctx, "scratchpad", &prefix)
                .unwrap_or_else(|| format!("{prefix} `"));
            let sidebar_key = preferred_shortcut(ctx, "toggle-sidebar", &prefix)
                .unwrap_or_else(|| format!("{prefix} b"));
            (
                "Drop-down terminal and custom sidebar panels.".to_string(),
                vec![
                    TutorialHintRow::subcheck(
                        "Scratch ",
                        format!("{scratch_key}  (drop-down shell)"),
                        true,
                        tutorial.power.scratchpad,
                    ),
                    TutorialHintRow::subcheck(
                        "Sidebar ",
                        format!("{sidebar_key}  (sessions & agents)"),
                        true,
                        tutorial.power.sidebar_toggled,
                    ),
                    TutorialHintRow::subcheck(
                        "Panel   ",
                        "Drag a tab out to create a panel".to_string(),
                        false,
                        tutorial.power.sidebar_panel,
                    ),
                ],
            )
        }
        TutorialTask::CopyAndHints => {
            let copy_key = preferred_shortcut(ctx, "copy-mode", &prefix)
                .unwrap_or_else(|| format!("{prefix} ["));
            let hint_key = preferred_shortcut(ctx, "hint-mode", &prefix)
                .unwrap_or_else(|| format!("{prefix} u"));
            (
                "Scroll back or grab URLs without a mouse.".to_string(),
                vec![
                    TutorialHintRow::plain(
                        "Copy  ",
                        format!("{copy_key}  (scroll & yank, Esc)"),
                        true,
                    ),
                    TutorialHintRow::plain(
                        "Hints ",
                        format!("{hint_key}  (open URLs & paths)"),
                        true,
                    ),
                ],
            )
        }
        TutorialTask::SessionsAndExtensions => {
            let sessions_key = preferred_shortcut(ctx, "sessions", &prefix)
                .unwrap_or_else(|| format!("{prefix} s"));
            let palette_key = preferred_shortcut(ctx, "command-palette", &prefix)
                .unwrap_or_else(|| format!("{prefix} p"));
            (
                "Named sessions persist; plugins add tools.".to_string(),
                vec![
                    TutorialHintRow::subcheck(
                        "Sessions ",
                        format!("{sessions_key}  (switch or create)"),
                        true,
                        tutorial.power.sessions,
                    ),
                    TutorialHintRow::subcheck(
                        "Plugins  ",
                        format!("{palette_key} → Extensions…"),
                        true,
                        tutorial.power.extensions,
                    ),
                ],
            )
        }
    }
}

/// Stage 1: the mark beside one question, answered by a button.
///
/// Most people close a first-launch card on reflex, so it says only what they would miss, in a
/// glance. The words and keys wait on a page of their own.
fn welcome_stage_modal(ctx: &Context<AppRoot>) -> Element {
    let theme = &ctx.state.theme;
    let viewport = ctx.viewport();
    let with_logo = viewport.w >= LOGO_MIN_VIEWPORT.0 && viewport.h >= LOGO_MIN_VIEWPORT.1;
    let whole = with_logo || viewport.h >= INVITATION_ROWS;
    let buttons = [
        DialogButton::new(
            "Skip for now",
            Msg::CloseWelcome,
            Msg::Tutorial(TutorialMsg::FocusAnswer(DIALOG_REFUSE)),
        ),
        DialogButton::new(
            "Start the tour",
            Msg::Tutorial(TutorialMsg::StartSetup),
            Msg::Tutorial(TutorialMsg::FocusAnswer(DIALOG_AFFIRM)),
        ),
    ];
    let actions = [
        OverlayAction::new(
            "p",
            "practice only",
            Msg::Tutorial(TutorialMsg::StartPractice),
            true,
        ),
        OverlayAction::new(
            "n",
            "part 2",
            Msg::Tutorial(TutorialMsg::StartPowerTour),
            true,
        ),
        OverlayAction::new(
            "w",
            "words and keys",
            Msg::Tutorial(TutorialMsg::OpenReference),
            true,
        ),
        OverlayAction::new("ctrl-l", "guide", Msg::OpenWelcomeGuide, true),
    ];

    let line = |spans: Vec<Span>| {
        Text::from_spans(spans)
            .overflow(Overflow::Wrap)
            .width(Length::Flex(1))
    };
    let blank = || Spacer::new().height(Length::Px(1));
    let mut words = VStack::new()
        .width(Length::Flex(1))
        .height(Length::Auto)
        .padding((1, 1, 1, 1))
        .child(line(vec![
            Span::new("Welcome to rozi").style(rozi_fg(theme).bold()),
        ]));
    if whole {
        words = words.child(blank()).child(line(vec![
            Span::new(
                "Tiled terminals for keyboard and mouse, humans and agents — with sessions still \
                 running when you come back.",
            )
            .style(fg_only(&theme.primary)),
        ]));
    }
    words = words.child(blank()).child(line(vec![
        Span::new("New here? Take the tour.").style(fg_only(&theme.primary).bold()),
    ]));
    if whole {
        let part = |name: &'static str, what: &'static str| {
            line(vec![
                Span::new(name).style(rozi_fg(theme).bold()),
                Span::new(what).style(fg_only(&theme.primary)),
            ])
        };
        words = words
            .child(part("Part 1  ", "your look, then five basic steps"))
            .child(part("Part 2  ", "six power features, if you like"));
    }
    words = words.child(blank()).child(line(vec![
        Span::new("You try each step in your own panes, and can leave at any time.")
            .style(fg_only(&theme.muted)),
    ]));

    let mut top = HStack::new().height(Length::Auto);
    if with_logo {
        top = top.child(logo(theme));
    }
    let content = VStack::new()
        .height(Length::Auto)
        .padding((1, 1, 0, 1))
        .child(top.child(words))
        .child(dialog_button_row(
            ctx,
            &Msg::CloseWelcome,
            &buttons,
            &actions,
        ))
        .child(overlay_hints(ctx, &actions));

    styled_modal(ctx, "", WELCOME_WIDTH)
        .animation(tutorial_modal_animation(ctx))
        .height(Length::Auto)
        .on_close(ctx.link().callback(|_| Msg::CloseWelcome))
        .child(content)
        .key("rozi-welcome-modal")
}

/// The words rozi uses and the keys to start with, as they are bound: a page behind the welcome
/// card for whoever would rather read than take the tour.
fn reference_stage_modal(ctx: &Context<AppRoot>) -> Element {
    let theme = &ctx.state.theme;
    let back = Msg::Tutorial(TutorialMsg::BackToWelcome);
    let actions = [
        OverlayAction::new(
            "enter",
            "start the tour",
            Msg::Tutorial(TutorialMsg::StartSetup),
            true,
        ),
        OverlayAction::new("ctrl-l", "guide", Msg::OpenWelcomeGuide, true),
        OverlayAction::new("esc", "back", back.clone(), true),
    ];
    let room = ctx.viewport().h.saturating_sub(REFERENCE_CHROME).max(3);
    let height = if room >= REFERENCE_ROWS {
        Length::Auto
    } else {
        Length::Px(room)
    };
    let document = reference_document(
        ctx,
        format!("{}\n\n{}", words_markdown(), keys_markdown(ctx)),
    )
    .height(height)
    .scrollbar(true)
    .scrollbar_config(modal_scrollbar_config(theme))
    .on_key(overlay_interceptor(ctx, &actions))
    .key(welcome_key());
    let content = VStack::new()
        .height(Length::Auto)
        .padding((1, 1, 0, 1))
        .child(document)
        .child(overlay_hints(ctx, &actions));

    styled_modal(ctx, "Words and keys", REFERENCE_WIDTH)
        .animation(tutorial_modal_animation(ctx))
        .height(Length::Auto)
        .dismiss_on_escape(false)
        .on_close(ctx.link().callback(move |_| back.clone()))
        .child(content)
        .key("rozi-welcome-modal")
}

/// Stage 2: Native Settings-style Quick setup modal rendered over the un-dimmed 3-pane live
/// preview workspace. Uses the exact same `List` + capped selection pill + section headers +
/// right-aligned status values as `Settings`.
fn setup_stage_modal(ctx: &Context<AppRoot>, tutorial: &TutorialState) -> Element {
    let theme = &ctx.state.theme;
    let config = &ctx.state.config;
    let viewport = ctx.viewport();
    let width = SETUP_WIDTH.min(viewport.w.saturating_sub(4)).max(36);
    let active_row = tutorial.setup_row;
    let modified = tutorial.setup_modified(config);

    let item_style = fg_only(&theme.primary);
    let description_style = fg_only(&theme.muted);
    let disabled_style = fg_only(&theme.border);

    let mut items: Vec<ListItem> = Vec::new();
    let mut targets: Vec<Option<TutorialSetupRow>> = Vec::new();

    let push_section = |items: &mut Vec<ListItem>,
                        targets: &mut Vec<Option<TutorialSetupRow>>,
                        title: &str,
                        spacer: bool| {
        if spacer {
            items.push(ListItem::spacer());
            targets.push(None);
        }
        items.push(ListItem::header(title).style(rozi_fg(theme).bold()));
        targets.push(None);
    };

    let push_row = |items: &mut Vec<ListItem>,
                    targets: &mut Vec<Option<TutorialSetupRow>>,
                    row: TutorialSetupRow,
                    label: &str,
                    status: String,
                    disabled_reason: Option<&str>| {
        let style = if disabled_reason.is_some() {
            disabled_style
        } else {
            item_style
        };
        let value = disabled_reason.unwrap_or(&status);
        let value_style = if disabled_reason.is_some() {
            disabled_style
        } else {
            description_style
        };
        let entry = picker_row([Span::new(label).style(style)], value, value_style);
        items.push(if disabled_reason.is_some() {
            entry.pointer_shape(PointerShape::Default)
        } else {
            entry
        });
        targets.push(Some(row));
    };

    let bool_label = |enabled: bool| if enabled { "Enabled" } else { "Disabled" }.to_string();
    let workbar_labels = ["Top", "Bottom", "Hidden"];
    let titlebar_labels = ["Bar", "Border", "Integrated", "Inset", "Hidden"];

    push_section(&mut items, &mut targets, "Appearance", false);
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::Theme,
        "Theme…",
        theme_display_name(&config.theme.name),
        None,
    );
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::Borders,
        "Borders…",
        config.pane.border_mode.label().to_string(),
        None,
    );
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::Titlebar,
        "Titlebar…",
        titlebar_labels
            .get(titlebar_choice_index(&config.pane))
            .copied()
            .unwrap_or("Bar")
            .to_string(),
        None,
    );
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::NerdIcons,
        "Nerd icons",
        bool_label(config.nerd_icons),
        None,
    );
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::Animations,
        "Animations",
        bool_label(config.animations.enabled),
        None,
    );
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::Sounds,
        "Sounds",
        bool_label(config.sounds.enabled),
        None,
    );

    push_section(&mut items, &mut targets, "Workbar", true);
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::WorkbarPosition,
        "Position…",
        workbar_labels
            .get(workbar_choice_index(&config.pane))
            .copied()
            .unwrap_or("Top")
            .to_string(),
        None,
    );
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::WorkbarGap,
        "Gap",
        bool_label(config.pane.workbar_gap),
        (!config.pane.show_workbar).then_some("Needs workbar"),
    );

    push_section(&mut items, &mut targets, "Mouse & Drag", true);
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::DropPreview,
        "Drop preview",
        bool_label(config.pane.drop_preview),
        None,
    );
    push_row(
        &mut items,
        &mut targets,
        TutorialSetupRow::FocusOnHover,
        "Focus on hover",
        bool_label(config.pane.focus_on_hover),
        None,
    );

    let selected_index = targets
        .iter()
        .position(|target| *target == Some(active_row))
        .or_else(|| targets.iter().position(Option::is_some));
    let total_rows = items.len();
    let max_rows = viewport.h.saturating_sub(11).max(4);
    let list_rows = u16::try_from(total_rows).unwrap_or(u16::MAX).min(max_rows);

    let targets_arc: Arc<[Option<TutorialSetupRow>]> = targets.into();
    let select_targets = targets_arc.clone();
    let activate_targets = targets_arc;
    let (selection_left, selection_right) = crate::view::picker_selection_cap_glyphs(config);

    let selection = picker_selection(theme, None);
    let list = List::new()
        .items(items)
        .selected(selected_index)
        .border(false)
        .selection_symbol(Some(selection_left))
        .selection_symbol_right(Some(selection_right))
        .selection_symbol_style(selection.cap)
        .unselected_symbol(Some(""))
        .selection_full_width(true)
        .selection_style(selection.row)
        .unfocused_selection_style(selection.row)
        .item_hover_style(Style::new().bg(theme.surface.element.elevate_by(0.08)))
        .item_horizontal_padding((0, 1))
        .header_horizontal_padding((0, 1))
        .scroll_wheel(true)
        .scrollbar(true)
        .scrollbar_config(modal_scrollbar_config(theme))
        .height(Length::Px(list_rows))
        .focusable(false)
        .on_select(ctx.link().callback_opt(move |event: ListEvent| {
            select_targets
                .get(event.index)?
                .map(|row| Msg::Tutorial(TutorialMsg::SetupSelect(row)))
        }))
        .on_activate(ctx.link().callback_opt(move |event: ListEvent| {
            activate_targets
                .get(event.index)?
                .map(|row| Msg::Tutorial(TutorialMsg::SetupActivate(row)))
        }));

    let tabs = super::palette::picker_tabs(
        ctx,
        &["1 Make it yours", "2 Try it live"],
        0,
        ctx.link()
            .callback_opt(|event: TabsEvent| match event.index {
                1 => Some(Msg::Tutorial(TutorialMsg::StartPractice)),
                _ => None,
            }),
    );

    let description = HStack::new()
        .height(Length::Auto)
        .padding((1, 1, 0, 1))
        .child(
            Text::new(setup_row_description(active_row))
                .overflow(Overflow::Wrap)
                .width(Length::Flex(1))
                .style(fg_only(&theme.muted).italic()),
        );

    let prefix = ctx.state.config.input.prefix.label();
    let more_settings_text = match preferred_shortcut(ctx, "command-palette", &prefix) {
        Some(key) => format!("Find many more options in Settings ({key})."),
        None => "Find many more options in the Settings picker.".to_string(),
    };
    let more_settings = HStack::new()
        .height(Length::Auto)
        .padding((1, 1, 0, 1))
        .child(
            Text::new(more_settings_text)
                .overflow(Overflow::Wrap)
                .width(Length::Flex(1))
                .style(fg_only(&theme.muted)),
        );

    let nav_hint = HStack::new()
        .gap(1)
        .width(Length::Auto)
        .height(Length::Auto)
        .child(Text::new("change").style(fg_only(&theme.primary).bold()))
        .child(Text::new("←/→").style(fg_only(&theme.muted)));

    let mut footer = hint_row().child(nav_hint);
    if modified {
        footer = footer.child(hint_button(
            ctx,
            "reset",
            "r",
            Msg::Tutorial(TutorialMsg::SetupReset),
        ));
    }
    footer = footer
        .child(hint_button(
            ctx,
            "back",
            "b",
            Msg::Tutorial(TutorialMsg::BackToWelcome),
        ))
        .child(hint_button(
            ctx,
            "continue",
            "tab",
            Msg::Tutorial(TutorialMsg::StartPractice),
        ));

    let key_capture = KeyCapture::new()
        .tab_stop(false)
        .on_key(ctx.link().key_handler(move |key| match key.code {
            KeyCode::Up | KeyCode::Char('k') if !key.mods.ctrl && !key.mods.alt => {
                Some(Msg::Tutorial(TutorialMsg::SetupMove(-1)))
            }
            KeyCode::Down | KeyCode::Char('j') if !key.mods.ctrl && !key.mods.alt => {
                Some(Msg::Tutorial(TutorialMsg::SetupMove(1)))
            }
            KeyCode::Left | KeyCode::Char('h') if !key.mods.ctrl && !key.mods.alt => {
                Some(Msg::Tutorial(TutorialMsg::SetupStep(active_row, -1)))
            }
            KeyCode::Right | KeyCode::Char('l') if !key.mods.ctrl && !key.mods.alt => {
                Some(Msg::Tutorial(TutorialMsg::SetupStep(active_row, 1)))
            }
            KeyCode::Enter | KeyCode::Char(' ') if !key.mods.ctrl && !key.mods.alt => {
                Some(Msg::Tutorial(TutorialMsg::SetupActivate(active_row)))
            }
            KeyCode::Tab if !key.mods.shift => Some(Msg::Tutorial(TutorialMsg::StartPractice)),
            KeyCode::BackTab | KeyCode::Backspace => {
                Some(Msg::Tutorial(TutorialMsg::BackToWelcome))
            }
            KeyCode::Char('b') if !key.mods.ctrl && !key.mods.alt => {
                Some(Msg::Tutorial(TutorialMsg::BackToWelcome))
            }
            KeyCode::Char('t') if !key.mods.ctrl && !key.mods.alt => {
                Some(Msg::Tutorial(TutorialMsg::SetupOpenThemePicker))
            }
            KeyCode::Char('r') if modified && !key.mods.ctrl && !key.mods.alt => {
                Some(Msg::Tutorial(TutorialMsg::SetupReset))
            }
            KeyCode::Esc => Some(Msg::Tutorial(TutorialMsg::SetupRequestClose)),
            _ => None,
        }))
        .key(welcome_key());

    let body = VStack::new()
        .height(Length::Auto)
        .child(key_capture)
        .child(tabs)
        .child(Spacer::new().height(Length::Px(1)))
        .child(list)
        .child(description)
        .child(more_settings)
        .child(footer);

    let panel = super::palette::tabbed_picker_panel(ctx, "Quick setup", Length::Auto, body.into());
    let nested = tutorial.setup_choice.is_some() || tutorial.confirm_close;
    let panel: Element = Animated::new(panel)
        .opacity(crate::scratchpad::backdrop_dim(if nested {
            1.0
        } else {
            0.0
        }))
        .opacity_target(crate::view::animation::scrim(ctx))
        .transition(crate::view::animation::scratch_transition_config(ctx))
        .into();

    // Intentionally omit `with_desktop_modal_backdrop` so the 3-pane live preview behind stays
    // bright and un-dimmed while the user previews themes, borders, titlebars, and workbar layout.
    Modal::new()
        .animation(tutorial_modal_animation(ctx))
        .width(Length::Px(width))
        .height(Length::Auto)
        .max_height(Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT))
        .reserve_height(Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT))
        .border(false)
        .padding(0)
        .frame_style(Style::new().bg(ctx.state.theme.surface.element))
        .dismiss_on_escape(false)
        .on_close(
            ctx.link()
                .callback(|_| Msg::Tutorial(TutorialMsg::SetupRequestClose)),
        )
        .child(panel)
        .key("rozi-welcome-modal")
}

fn setup_row_description(row: TutorialSetupRow) -> &'static str {
    match row {
        TutorialSetupRow::Theme => {
            "Recolors frames, bars, and terminal ANSI colors live. Enter opens every theme."
        }
        TutorialSetupRow::Borders => {
            "Compare separate frames, merged seams, thin dividers, or borderless panes behind."
        }
        TutorialSetupRow::Titlebar => {
            "Where each pane displays its title: Bar, Border, Integrated, Inset, or Hidden."
        }
        TutorialSetupRow::NerdIcons => {
            "Use Nerd Font icons in titles and tabs. Disable if icons show as empty boxes."
        }
        TutorialSetupRow::Animations => {
            "Smooth glides for splits, focus, and overlays — disable for instant snaps."
        }
        TutorialSetupRow::Sounds => {
            "Play alert chimes for finished agents and bells. Respects Do Not Disturb."
        }
        TutorialSetupRow::WorkbarPosition => {
            "Pin the workspace bar to the top or bottom, or hide it completely."
        }
        TutorialSetupRow::WorkbarGap => {
            "Keep a 1-row gap between the workbar and panes (handy to disable at the bottom)."
        }
        TutorialSetupRow::DropPreview => {
            "Outline the exact slot a dragged tiled pane will land in before you let go."
        }
        TutorialSetupRow::FocusOnHover => {
            "Point at any pane to focus it automatically — great when mixing mouse and keyboard."
        }
    }
}

/// Stage 4: Warm wrap-up card celebrating completion and highlighting discovery habits. After the
/// first part it reads as halfway, and going on to the second is what `Enter` does.
fn complete_stage_modal(ctx: &Context<AppRoot>, tutorial: &TutorialState) -> Element {
    let theme = &ctx.state.theme;
    let viewport = ctx.viewport();
    let width = COMPLETE_WIDTH.min(viewport.w.saturating_sub(4)).max(38);
    let pane = &ctx.state.config.pane;
    let prefix = ctx.state.config.input.prefix.label();

    let completed = tutorial.completed_count();
    let total = tutorial.track_tasks().len();
    let score = if completed == total {
        format!("all {total} tried live")
    } else {
        format!("{completed}/{total} tried live")
    };
    let headline = match tutorial.track {
        TutorialTrack::Basics => "You've got the basics!",
        TutorialTrack::Power => "Power tour complete!",
    };

    let banner = HStack::new()
        .height(Length::Px(1))
        .padding((0, 1))
        .child(
            Text::from_spans([
                Span::new("✓ ").style(Style::new().fg(theme.status.success).bold()),
                Span::new(headline).style(fg_only(&theme.primary).bold()),
            ])
            .width(Length::Flex(1)),
        )
        .child(Text::new(score).style(fg_only(&theme.muted)));

    let message_text = match tutorial.track {
        TutorialTrack::Basics => {
            "Next is part 2: workspaces, layouts, floating panes, the scratchpad, copy mode and \
             more. Six steps, tried the same way in your own panes."
        }
        TutorialTrack::Power => {
            "Great progress — you've tried workspaces, layouts, floating panes,\n\
             sidebar panels, copy mode, and extensions. There's still plenty more\n\
             to discover in rozi — explore the Command Palette and guide anytime!"
        }
    };
    let message = HStack::new()
        .height(Length::Auto)
        .padding((1, 1, 0, 1))
        .child(
            Text::new(message_text)
                .overflow(Overflow::Wrap)
                .width(Length::Flex(1))
                .style(fg_only(&theme.primary)),
        );

    let palette_key = preferred_shortcut(ctx, "command-palette", &prefix)
        .unwrap_or_else(|| format!("{prefix} p"));
    let help_key =
        preferred_shortcut(ctx, "help", &prefix).unwrap_or_else(|| format!("{prefix} ?"));
    let quit_key =
        preferred_shortcut(ctx, "quit", &prefix).unwrap_or_else(|| format!("{prefix} q"));

    let text_w = width.saturating_sub(6);
    let message_rows = message_text
        .lines()
        .map(|line| wrapped_lines(line, text_w))
        .sum::<u16>();

    let mut tips = VStack::new()
        .height(Length::Auto)
        .padding((1, 1, 0, 1))
        .child(
            Text::new("Always within reach")
                .style(rozi_fg(theme).bold())
                .height(Length::Px(1)),
        );
    let mut tips_rows: u16 = 2; // top padding + heading
    let mut push_tip = |tips: VStack, key: &str, text: &str| -> VStack {
        tips_rows += wrapped_lines(&format!("· {key} — {text}"), text_w);
        tips.child(tip_row(theme, key, text))
    };
    if ctx.state.config.input.which_key != crate::config::WhichKey::Off {
        tips = push_tip(
            tips,
            &format!("Pause after {prefix}"),
            "see available keys without memorizing them",
        );
    } else {
        tips = push_tip(tips, &help_key, "see every bound key anytime");
    }
    let palette_hint = if pane.show_workbar {
        format!("{palette_key} or click rozi")
    } else {
        palette_key
    };
    tips = push_tip(tips, &palette_hint, "find any command, setting, or tour");
    if tutorial.track == TutorialTrack::Basics {
        tips = push_tip(
            tips,
            &help_key,
            "inspect or rebind any keybinding to fit you",
        );
    } else {
        tips = push_tip(
            tips,
            &quit_key,
            "leave rozi while named sessions keep running",
        );
    }

    let settings = Msg::Tutorial(TutorialMsg::OpenSettings);
    let focus = |index| Msg::Tutorial(TutorialMsg::FocusAnswer(index));
    let mut actions = Vec::new();
    let buttons = match tutorial.track {
        TutorialTrack::Basics => {
            actions.push(OverlayAction::new("s", "settings", settings, true));
            [
                DialogButton::new("Start working", Msg::CloseWelcome, focus(DIALOG_REFUSE)),
                DialogButton::new(
                    "Continue to part 2",
                    Msg::Tutorial(TutorialMsg::StartPowerTour),
                    focus(DIALOG_AFFIRM),
                ),
            ]
        }
        TutorialTrack::Power => [
            DialogButton::new("Open settings", settings, focus(DIALOG_REFUSE)),
            DialogButton::new("Start working", Msg::CloseWelcome, focus(DIALOG_AFFIRM)),
        ],
    };
    actions.extend([
        OverlayAction::new("b", "setup", Msg::Tutorial(TutorialMsg::StartSetup), true),
        OverlayAction::new("ctrl-l", "guide", Msg::OpenWelcomeGuide, true),
    ]);

    // Top padding, banner, the message under its gap, the answers between theirs, and the hints.
    let mut body_rows = 1 + 1 + 1 + message_rows + 3 + 1 + hint_flow_lines(&actions, text_w);
    // On a short screen the answers matter more than the tips above them.
    let show_tips = body_rows + tips_rows + 4 <= viewport.h;
    let mut content = VStack::new()
        .height(Length::Auto)
        .padding((1, 1, 0, 1))
        .child(banner)
        .child(message);
    if show_tips {
        body_rows += tips_rows;
        content = content.child(tips);
    }
    let content = content
        .child(Spacer::new().height(Length::Px(1)))
        .child(dialog_button_row(
            ctx,
            &Msg::CloseWelcome,
            &buttons,
            &actions,
        ))
        .child(overlay_hints(ctx, &actions));

    let target_h = (body_rows + 2).min(viewport.h.saturating_sub(2)).max(10);
    let target_x = viewport.w.saturating_sub(width) / 2;
    let target_y = viewport.h.saturating_sub(target_h) / 2;
    let target_rect = FloatRect {
        x: f32::from(target_x),
        y: f32::from(target_y),
        w: f32::from(width),
        h: f32::from(target_h),
    };

    let animate = ctx.state.config.animations.enabled;
    let morph_transition = if animate {
        TransitionConfig {
            duration: Duration::from_millis(340),
            easing: Easing::EaseInOutCubic,
        }
    } else {
        crate::layout::anim::instant_transition()
    };
    let glow_transition = if animate {
        TransitionConfig {
            duration: Duration::from_millis(340),
            easing: Easing::EaseOutQuad,
        }
    } else {
        crate::layout::anim::instant_transition()
    };
    if animate {
        // Reset dock to 0 so going on to part 2 from Complete hero-morphs smoothly back
        // down into the corner HUD.
        ctx.transition::<f32>(
            "rozi-tutorial-coach-dock",
            0.0,
            crate::layout::anim::instant_transition(),
        );
    }
    let animated_rect =
        ctx.transition::<FloatRect>("rozi-tutorial-coach-rect", target_rect, morph_transition);
    let glow = ctx.transition::<f32>("rozi-tutorial-coach-glow", 0.0, glow_transition);
    let border_color =
        if crate::ops::theme::chrome_colors_animate(theme.border_active, theme.status.success) {
            theme.border_active.blend_toward(theme.status.success, glow)
        } else {
            theme.border_active
        };

    let w = animated_rect.w.round().clamp(1.0, f32::from(viewport.w)) as u16;
    let h = animated_rect.h.round().clamp(1.0, f32::from(viewport.h)) as u16;
    let max_x = i32::from(viewport.w.saturating_sub(w));
    let max_y = i32::from(viewport.h.saturating_sub(h));
    let rect = Rect {
        x: (animated_rect.x.round() as i32).clamp(0, max_x) as i16,
        y: (animated_rect.y.round() as i32).clamp(0, max_y) as i16,
        w,
        h,
    };

    let card = Frame::new()
        .title(match tutorial.track {
            TutorialTrack::Basics => "Part 1 of 2 done",
            TutorialTrack::Power => "You're ready",
        })
        .title_style(modal_title_style(rozi_chrome(theme)))
        .border_style(overlay_border_style(ctx))
        .border_merge_mode(BorderMergeMode::Replace)
        .style(Style::new().bg(theme.surface.element).fg(border_color))
        .width(Length::Px(rect.w))
        .height(Length::Px(rect.h))
        .child(content);

    // Surround the card with click-to-dismiss backdrop regions so clicking outside closes the
    // summary without intercepting buttons inside the card.
    let mut canvas = Canvas::new();
    let rx = rect.x.max(0) as u16;
    let ry = rect.y.max(0) as u16;
    let right_x = rx.saturating_add(rect.w);
    let bottom_y = ry.saturating_add(rect.h);
    let backdrop_strips = [
        Rect {
            x: 0,
            y: 0,
            w: viewport.w,
            h: ry,
        },
        Rect {
            x: 0,
            y: i16::try_from(bottom_y).unwrap_or(0),
            w: viewport.w,
            h: viewport.h.saturating_sub(bottom_y),
        },
        Rect {
            x: 0,
            y: rect.y,
            w: rx,
            h: rect.h,
        },
        Rect {
            x: i16::try_from(right_x).unwrap_or(0),
            y: rect.y,
            w: viewport.w.saturating_sub(right_x),
            h: rect.h,
        },
    ];
    for strip in backdrop_strips {
        if strip.w > 0 && strip.h > 0 {
            canvas = canvas.child_at(
                strip,
                MouseRegion::new()
                    .on_click(ctx.link().callback(|_| Msg::CloseWelcome))
                    .child(Spacer::new()),
            );
        }
    }
    canvas = canvas.child_at(rect, card);

    let modal = Modal::new()
        .width(Length::Percent(100))
        .height(Length::Percent(100))
        .border(false)
        .padding(0)
        .frame_style(Style::new().bg(Color::Transparent))
        .on_close(ctx.link().callback(|_| Msg::CloseWelcome))
        .child(canvas);
    with_desktop_modal_backdrop(ctx, modal).key("rozi-welcome-modal")
}

fn hint_flow_lines(actions: &[OverlayAction], available_w: u16) -> u16 {
    let available = usize::from(available_w.max(8));
    let mut lines: u16 = 1;
    let mut cursor: usize = 0;
    for action in actions.iter().filter(|action| action.shows_hint()) {
        let key_len = crate::view::keys_display::format_keys(&action.key.label())
            .chars()
            .count();
        let pill_w = action.label.chars().count() + 1 + key_len;
        if cursor > 0 && cursor + 3 + pill_w > available {
            lines = lines.saturating_add(1);
            cursor = pill_w;
        } else if cursor > 0 {
            cursor += 3 + pill_w;
        } else {
            cursor = pill_w;
        }
    }
    lines
}

fn tip_row(theme: &Theme, key: &str, text: &str) -> Element {
    HStack::new()
        .height(Length::Auto)
        .child(
            Text::from_spans([
                Span::new("· ").style(fg_only(&theme.muted)),
                Span::new(key).style(Style::new().fg(theme.status.info).bold()),
                Span::new(" — ").style(fg_only(&theme.muted)),
                Span::new(text).style(fg_only(&theme.primary)),
            ])
            .overflow(Overflow::Wrap)
            .width(Length::Flex(1)),
        )
        .into()
}

fn theme_display_name(name: &str) -> String {
    if name.eq_ignore_ascii_case("system") {
        return "System".to_string();
    }
    if let Some(preset) = crate::state::ThemePreset::parse(name) {
        return preset.label();
    }
    name.to_string()
}

fn practice_progress_bar(theme: &Theme, fraction: f64, fill: Color) -> Element {
    ProgressBar::new(fraction.clamp(0.0, 1.0))
        .progress_style(ProgressStyle::Line)
        .filled_style(Style::new().fg(fill))
        .empty_style(fg_only(&theme.border))
        .show_percentage(false)
        .width(Length::Flex(1))
        .height(Length::Px(1))
        .into()
}

/// Markdown in the card's own table style: rounded frames with lines between every column, so the
/// words and keys read as a grid rather than a report.
fn reference_document(ctx: &Context<AppRoot>, markdown: String) -> DocumentView {
    let theme = &ctx.state.theme;
    let heading = rozi_fg(theme).bold();
    let styles = DocumentStyles {
        heading_styles: [heading; 6],
        strong_style: fg_only(&theme.primary).bold(),
        code_inline_style: Style::new().fg(theme.status.info).bold(),
        table_header_style: fg_only(&theme.muted),
        ..DocumentStyles::default()
    };
    DocumentView::new(markdown)
        .formatter(MarkdownFormatter::default().styles(styles))
        .height(Length::Auto)
        .wrap(true)
        .line_numbers(false)
        .border(false)
        .padding((0, 1, 0, 1))
        .table_width_mode(DocumentTableWidthMode::Fill)
        .table_wrap(true)
        .table_outer_frame(true)
        .table_column_separators(true)
        // A line under each header only: the rows it saves are worth more here than the grid.
        .table_row_separators(TableRowSeparators::Header)
        .table_border_variant(BorderStyle::Rounded)
        .table_border_style(fg_only(&theme.border))
        .table_cell_padding(1)
        .focusable(true)
        .style(fg_only(&theme.primary))
        .focus_content_style(fg_only(&theme.primary))
}

fn words_markdown() -> String {
    "| in rozi | means |\n\
     | --- | --- |\n\
     | **session** | your terminals; named ones keep running |\n\
     | **ephemeral** | throwaway session; closes when you leave |\n\
     | **pane** | one terminal; new ones tile beside it |\n\
     | **workspace** | a screen of panes; nine per session |"
        .to_string()
}

/// The keys, two to a row, after a clear intro pointing directly at the table below: `Enter` under
/// it reads better than `Ctrl+A Enter` seven times. A key the user moved off the prefix keeps its
/// whole chord, and a command they unbound has no cell, since a key that does nothing teaches
/// nothing.
fn keys_markdown(ctx: &Context<AppRoot>) -> String {
    let prefix = ctx.state.config.input.prefix.label();
    let workspaces = crate::view::keys_display::format_keys(&format!("{prefix} 1-9"));
    let keys: Vec<(String, &str)> = [
        (Some("spawn"), "open a new pane"),
        (None, "move between panes"),
        (Some("close"), "close current pane"),
        (None, "switch workspace"),
        (Some("sessions"), "pick a session"),
        (Some("command-palette"), "find any command"),
        (Some("help"), "see every key"),
        (Some("quit"), "leave rozi"),
    ]
    .into_iter()
    .filter_map(|(id, what)| {
        let keys = match (id, what) {
            (Some(id), _) => preferred_shortcut(ctx, id, &prefix)?,
            (None, "switch workspace") => workspaces.clone(),
            (None, _) => focus_keys(ctx, &prefix)?,
        };
        Some((keys, what))
    })
    .collect();
    let cell = |(keys, what): &(String, &str)| {
        let keys = keys
            .strip_prefix(prefix.as_str())
            .map_or(keys.as_str(), str::trim_start);
        let keys = keys
            .split(' ')
            .map(|key| format!("`{key}`"))
            .collect::<Vec<_>>()
            .join(" ");
        format!("{keys} | {what}")
    };
    let half = keys.len().div_ceil(2);
    let input = &ctx.state.config.input;
    let mut kb_line = format!("**Keyboard:** tap `{prefix}`, then a key below");
    if input.which_key != crate::config::WhichKey::Off {
        kb_line.push_str(" (pause for hints)");
    }
    if input.modifier_shortcuts {
        kb_line.push_str(&format!(" — or hold `{}`+key.", input.modifier.label()));
    } else {
        kb_line.push('.');
    }

    let focus_mouse = if ctx.state.config.pane.focus_on_hover {
        "point or click to focus"
    } else {
        "click to focus"
    };
    let drag_mouse = if input.modifier_shortcuts {
        format!("`{}`+drag to move", input.modifier.label())
    } else {
        format!("tap `{prefix}` + drag to move")
    };
    let mouse_line = match welcome_menu_clause(ctx) {
        Some(menu) => format!("**Mouse:** {focus_mouse} · {menu} · {drag_mouse}."),
        None => format!("**Mouse:** {focus_mouse} · {drag_mouse} · drag borders to resize."),
    };

    let case_line = "**Case:** capital hints mean Shift — `h` and `H` are different keys (`h` focuses, `H` swaps).";
    let mut markdown = format!("{kb_line}  \n{mouse_line}  \n{case_line}");
    markdown.push_str("\n\n| key | action | key | action |\n| --- | --- | --- | --- |\n");
    for row in 0..half {
        let left = cell(&keys[row]);
        let right = keys.get(row + half).map_or(" | ".to_string(), cell);
        markdown.push_str(&format!("| {left} | {right} |\n"));
    }
    markdown.trim_end().to_string()
}

/// Format a configured `KeyMods` bitmask for human-facing hints (e.g. `Ctrl`, `Ctrl+Shift`).
fn format_key_mods(mods: KeyMods) -> String {
    let mut parts = Vec::new();
    if mods.ctrl {
        parts.push("Ctrl");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.shift {
        parts.push("Shift");
    }
    if mods.super_key {
        parts.push("Super");
    }
    parts.join("+")
}

/// Reliable mouse gesture for opening a pane's context menu, respecting `[mouse].context_menus`,
/// `[mouse].context_menu_modifier`, and `[clipboard].right_click`.
fn pane_menu_open_hint(ctx: &Context<AppRoot>) -> Option<String> {
    if !ctx.state.config.mouse.context_menus {
        return None;
    }
    if let Some(mods) = ctx.state.config.mouse.context_menu_modifier {
        let label = format_key_mods(mods);
        if !label.is_empty() {
            return Some(format!("{label}+RMB"));
        }
    }
    if ctx.state.config.pane.show_titles {
        Some("RMB titlebar".to_string())
    } else {
        Some("RMB border".to_string())
    }
}

fn pane_menu_task_hint(ctx: &Context<AppRoot>, item: &str) -> String {
    if let Some(gesture) = pane_menu_open_hint(ctx) {
        format!("{gesture} → {item}")
    } else if ctx.state.config.pane.show_workbar {
        format!("Click rozi badge → {item}")
    } else {
        "Use the keyboard shortcut above".to_string()
    }
}

fn welcome_menu_clause(ctx: &Context<AppRoot>) -> Option<String> {
    if !ctx.state.config.mouse.context_menus {
        return None;
    }
    if let Some(mods) = ctx.state.config.mouse.context_menu_modifier {
        let label = format_key_mods(mods);
        if !label.is_empty() {
            return Some(format!("`{label}+RMB` for menu"));
        }
    }
    if ctx.state.config.pane.show_titles {
        Some("`RMB` titlebar for menu".to_string())
    } else {
        Some("`RMB` border for menu".to_string())
    }
}

/// The command's prefix chord, or its first shortcut when it has none. `None` for a command the
/// user unbound.
pub(crate) fn preferred_shortcut(ctx: &Context<AppRoot>, id: &str, prefix: &str) -> Option<String> {
    let shortcuts = crate::commands::command_shortcut_labels(ctx, id);
    shortcuts
        .iter()
        .find(|label| label.starts_with(prefix))
        .or_else(|| shortcuts.first())
        .cloned()
}

/// The four focus directions as one chord, `Ctrl+A h j k l`, when each is a prefix chord of one
/// key; otherwise the next-pane cycle, which is a single command and always reads plainly.
fn focus_keys(ctx: &Context<AppRoot>, prefix: &str) -> Option<String> {
    let directions = ["focus-left", "focus-down", "focus-up", "focus-right"]
        .into_iter()
        .map(|id| {
            let shortcut = preferred_shortcut(ctx, id, prefix)?;
            let key = shortcut.strip_prefix(prefix)?.strip_prefix(' ')?;
            (!key.contains(' ')).then(|| key.to_string())
        })
        .collect::<Option<Vec<_>>>();
    match directions {
        Some(keys) => Some(format!("{prefix} {}", keys.join(" "))),
        None => preferred_shortcut(ctx, "cycle-focus-next", prefix),
    }
}

/// The four swap directions as one chord, e.g. `Ctrl+A Shift+H/J/K/L`, or the first bound swap
/// shortcut when rebound.
fn swap_keys(ctx: &Context<AppRoot>, prefix: &str) -> Option<String> {
    let directions = ["swap-left", "swap-down", "swap-up", "swap-right"]
        .into_iter()
        .map(|id| {
            let shortcut = preferred_shortcut(ctx, id, prefix)?;
            let key = shortcut.strip_prefix(prefix)?.strip_prefix(' ')?;
            (!key.contains(' ')).then(|| key.to_string())
        })
        .collect::<Option<Vec<_>>>();
    match directions {
        Some(keys) => {
            if keys == ["H", "J", "K", "L"] || keys == ["Shift+H", "Shift+J", "Shift+K", "Shift+L"]
            {
                Some(format!("{prefix} H J K L  (Shift+h/j/k/l)"))
            } else {
                Some(format!("{prefix} {}", keys.join(" ")))
            }
        }
        None => preferred_shortcut(ctx, "swap-right", prefix)
            .or_else(|| preferred_shortcut(ctx, "swap-left", prefix)),
    }
}

/// The mark, drawn with half blocks in its own gradient, centred in its column.
fn logo(theme: &Theme) -> Element {
    let color = |row: usize| {
        let t = row as f32 / (LOGO.len() - 1) as f32;
        let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        Color::Rgb(
            mix(LOGO_TOP.0, LOGO_BOTTOM.0),
            mix(LOGO_TOP.1, LOGO_BOTTOM.1),
            mix(LOGO_TOP.2, LOGO_BOTTOM.2),
        )
    };
    let lines = LOGO.chunks(2).enumerate().map(|(index, pair)| {
        let (top, bottom) = (pair[0].as_bytes(), pair[1].as_bytes());
        let (top_color, bottom_color) = (color(index * 2), color(index * 2 + 1));
        let spans =
            (0..usize::from(LOGO_WIDTH)).map(|x| match (top[x] == b'#', bottom[x] == b'#') {
                (true, true) => Span::new("▀").style(Style::new().fg(top_color).bg(bottom_color)),
                (true, false) => Span::new("▀").style(Style::new().fg(top_color)),
                (false, true) => Span::new("▄").style(Style::new().fg(bottom_color)),
                (false, false) => Span::new(" "),
            });
        Text::from_spans(spans.collect::<Vec<_>>()).into()
    });
    let mark = lines.fold(
        VStack::new()
            .width(Length::Px(LOGO_WIDTH))
            .height(Length::Auto),
        |stack, line: Element| stack.child(line),
    );
    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let version = Text::new(format!(
        "{version:^width$}",
        width = usize::from(LOGO_WIDTH)
    ))
    .style(fg_only(&theme.muted))
    .width(Length::Px(LOGO_WIDTH));
    VStack::new()
        .width(Length::Px(LOGO_COLUMN))
        .height(Length::Auto)
        .padding((1, 3, 0, 3))
        .gap(1)
        .child(mark)
        .child(version)
        .into()
}
