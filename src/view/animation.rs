use tui_lipan::prelude::*;
use tui_lipan::{
    CubicBezier, EffectAmount, EffectPulse, ExitAnimation, FloatRect, VisibilityAnimationPhase,
};

use crate::AppRoot;
use crate::layout::anim;
use crate::state::{ChromeSlot, Mode, Pane, WorkspaceSlide};

/// Modal lifecycle is owned by the renderer: no view/layout work on animation ticks.
/// Keyed portals retain closing content, disable its input, and reverse safely on reopening.
/// On multi-surface desktop hosts, `Fade` and `Rise` run on the GPU (0 cell repaints on the host).
#[cfg(test)]
pub(crate) fn picker_animation(
    animations: anim::WindowAnimationConfig,
) -> Option<VisibilityAnimation> {
    picker_animation_for_host(animations, false)
}

pub(crate) fn picker_animation_for_ctx(ctx: &Context<AppRoot>) -> Option<VisibilityAnimation> {
    picker_animation_for_host(ctx.state.config.animations, desktop_effects(ctx))
}

/// Whether rozi draws its desktop effects: rounded corners, shadows, translucency and motion finer
/// than a cell. It takes a host that composites surfaces and `desktop.effects = "full"`; under
/// `plain` the host still composites, but rozi looks as it does in a terminal.
pub(crate) fn desktop_effects(ctx: &Context<AppRoot>) -> bool {
    ctx.host_surface_limit() > 1
        && ctx.state.config.desktop_effects == crate::config::DesktopEffects::Full
}

/// Whether the host can composite modal backdrop dimming on the GPU without repainting surface 0.
pub(crate) fn host_composited_modal_backdrop(ctx: &Context<AppRoot>) -> bool {
    host_can_composite_modal_dim(ctx) && !ctx.state.dialog_owns_backdrop()
}

/// Whether a normal dialog's dim can stay on the GPU.
///
/// [`host_composited_modal_backdrop`] is false while Agent conversations owns the backdrop, but
/// the dim it paints itself still has to be the same GPU `dim_by` the dialog it replaced used.
/// Otherwise the handoff drops that surface and the screen blinks.
pub(crate) fn host_can_composite_modal_dim(ctx: &Context<AppRoot>) -> bool {
    let animations = ctx.state.config.animations;
    let compositable_picker = !animations.enabled
        || matches!(
            animations.picker,
            anim::PickerAnimationStyle::Off
                | anim::PickerAnimationStyle::Fade
                | anim::PickerAnimationStyle::Rise
        );
    ctx.host_surface_limit() > 1
        && compositable_picker
        && ctx.state.unfocused_dim_preview().is_none()
        && !crate::scratchpad::backdrop_shown(&ctx.state)
}

pub(crate) fn picker_animation_for_host(
    animations: anim::WindowAnimationConfig,
    sub_cell: bool,
) -> Option<VisibilityAnimation> {
    let style = animations.picker;
    if !animations.enabled || style == anim::PickerAnimationStyle::Off {
        return None;
    }
    // A picker that opens as another closes replaces it at once: animating both leaves the old
    // one's remains over the new one.
    let animation = VisibilityAnimation::new()
        .enter(style.enter_transition())
        .exit(style.exit_transition())
        .handoff();
    Some(match style {
        anim::PickerAnimationStyle::Portal | anim::PickerAnimationStyle::Scan => {
            animation.effect(move |context| {
                super::pane_reveal::picker_reveal_effect(
                    style,
                    context.progress,
                    matches!(context.phase, VisibilityAnimationPhase::Entering),
                )
            })
        }
        // A desktop host moves the picker a fraction of a cell; a terminal moves whole rows.
        anim::PickerAnimationStyle::Rise => animation.slide(0.0, if sub_cell { 0.35 } else { 1.0 }),
        anim::PickerAnimationStyle::Fade => animation,
        anim::PickerAnimationStyle::Off => unreachable!(),
    })
}

/// A context menu fades in briefly whatever the picker style is: it opens where the user clicked,
/// so a reveal only delays it. It closes at once, so a chosen entry's result is not seen through
/// the menu. Turning picker animations off turns this off too.
pub(crate) fn context_menu_animation(
    animations: anim::WindowAnimationConfig,
) -> Option<VisibilityAnimation> {
    if !animations.enabled || animations.picker == anim::PickerAnimationStyle::Off {
        return None;
    }
    Some(
        VisibilityAnimation::new()
            .enter(TransitionConfig {
                duration: std::time::Duration::from_millis(100),
                easing: Easing::EaseOutQuad,
            })
            .exit(TransitionConfig {
                duration: std::time::Duration::ZERO,
                easing: Easing::Linear,
            })
            .handoff(),
    )
}

/// How a toast arrives, leaves, and moves when the stack around it changes.
///
/// A slide enters from the right because toasts sit at the bottom-right (`app::entry`); the toast
/// travels its own width, so it starts just past the screen edge. Arrival decelerates into place
/// and departure accelerates away. With animations off a toast appears and leaves at once, and the
/// stack jumps.
pub(crate) fn toast_motion(animations: anim::WindowAnimationConfig) -> ToastMotion {
    let style = if animations.enabled {
        animations.toast
    } else {
        anim::ToastAnimationStyle::Off
    };
    let timing = |millis, easing| TransitionConfig {
        duration: std::time::Duration::from_millis(millis),
        easing,
    };
    let instant = timing(0, Easing::Linear);
    match style {
        anim::ToastAnimationStyle::Off => ToastMotion {
            visibility: VisibilityAnimation::new().enter(instant).exit(instant),
            restack: instant,
        },
        anim::ToastAnimationStyle::Fade => ToastMotion {
            visibility: VisibilityAnimation::new(),
            restack: timing(200, decelerate()),
        },
        anim::ToastAnimationStyle::Slide => ToastMotion {
            visibility: VisibilityAnimation::new()
                .enter(timing(280, decelerate()))
                .exit(timing(180, accelerate()))
                .slide(1.0, 0.0),
            restack: timing(220, decelerate()),
        },
    }
}

/// The parts of a [`Toast`] that [`toast_motion`] decides.
pub(crate) struct ToastMotion {
    pub(crate) visibility: VisibilityAnimation,
    pub(crate) restack: TransitionConfig,
}

impl ToastMotion {
    pub(crate) fn apply(self, toast: Toast) -> Toast {
        toast.animation(self.visibility).restack(self.restack)
    }

    /// A toast that takes over an on-screen one's slot appears in place rather than arriving
    /// again, so a changed message reads as the same toast updating. It still leaves as usual.
    pub(crate) fn replacing(mut self) -> Self {
        self.visibility = self.visibility.enter(TransitionConfig {
            duration: std::time::Duration::ZERO,
            easing: Easing::Linear,
        });
        self
    }
}

/// Fast off the mark, then a long settle: the toast lands rather than stops.
fn decelerate() -> Easing {
    Easing::CubicBezier(CubicBezier::new(0.16, 1.0, 0.3, 1.0).expect("valid control points"))
}

/// Slow to start, then gone: the mirror of [`decelerate`] for leaving.
fn accelerate() -> Easing {
    Easing::CubicBezier(CubicBezier::new(0.7, 0.0, 0.84, 0.0).expect("valid control points"))
}

pub(crate) fn transition_config_for(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    viewport_changed: bool,
    target_rect: FloatRect,
) -> TransitionConfig {
    anim::geometry_transition_for_pane(&ctx.state, pane, viewport_changed, Some(target_rect))
}

/// How long a floating pane takes to fade as focus moves to or from it.
const FOCUS_FADE: TransitionConfig = TransitionConfig {
    duration: std::time::Duration::from_millis(140),
    easing: tui_lipan::animation::Easing::EaseOutQuad,
};

/// How long a dropped floating pane takes to glide onto the cell grid.
pub(crate) const FLOAT_SETTLE: TransitionConfig = TransitionConfig {
    duration: std::time::Duration::from_millis(100),
    easing: tui_lipan::animation::Easing::EaseOutQuad,
};

/// The transition that carries a dropped floating pane from where the pointer left it onto the
/// cell its session rect names.
pub(crate) fn float_settle_key(pane: crate::pane::id::PaneId) -> String {
    format!("rozi-float-settle-{pane}")
}

/// How far, in cells, a Spatial tile that was just let go is drawn from its place.
pub(crate) fn spatial_settle_key(pane: crate::pane::id::PaneId) -> String {
    format!("rozi-spatial-settle-{pane}")
}

/// The offset, in cells, that a Spatial canvas is drawn off the cell grid during and after a pan.
pub(crate) fn spatial_pan_key(workspace: crate::state::WorkspaceId) -> String {
    format!("rozi-spatial-pan-{workspace:?}")
}

/// The offset, in cells, that a Spatial canvas is drawn from where its view rests: the fraction a
/// pan holds, or the rest of a glide.
pub(crate) fn spatial_pan(
    ctx: &Context<AppRoot>,
    workspace: &crate::state::Workspace,
) -> FloatRect {
    let (x, y) = workspace.spatial.pan_rest;
    ctx.transition(
        spatial_pan_key(workspace.id),
        FloatRect {
            x,
            y,
            ..FloatRect::default()
        },
        anim::instant_transition(),
    )
}

/// Rounded corners and a shadow for a floating pane at rest.
pub(crate) fn floating_pane_chrome() -> tui_lipan::style::OverlayChrome {
    tui_lipan::style::OverlayChrome::rounded(0.75).shadow(
        tui_lipan::style::OverlayShadow::soft()
            .opacity(0.5)
            .blur(2.0)
            .offset(0.0, 0.5),
    )
}

/// Rounded corners and a shadow lighter than a floating pane's, so floats still sit above tiles.
pub(crate) fn tile_chrome() -> tui_lipan::style::OverlayChrome {
    tui_lipan::style::OverlayChrome::rounded(0.75).shadow(
        tui_lipan::style::OverlayShadow::soft()
            .opacity(0.3)
            .blur(1.5)
            .offset(0.0, 0.35),
    )
}

/// Whether rounded tiles are asked for and can apply: the setting is on, under full effects and
/// separate borders.
fn tiles_are_cards(
    ctx: &Context<AppRoot>,
    border_mode: crate::pane::chrome::PaneBorderMode,
) -> bool {
    desktop_effects(ctx)
        && ctx.state.config.desktop_rounded_tiles
        && border_mode == crate::pane::chrome::PaneBorderMode::Separate
}

/// Whether a workspace with `panes` panes rounds its tiles. Each rounded tile is a surface of its
/// own, and a workspace switch shows two workspaces at once: a workspace too full for both to fit
/// keeps square tiles, rather than rounding some of them and not others.
pub(crate) fn rounds_tiles(
    ctx: &Context<AppRoot>,
    border_mode: crate::pane::chrome::PaneBorderMode,
    panes: usize,
) -> bool {
    // Surface 0, plus a slide's page and a few overlays and resize strips, per workspace.
    const RESERVED: usize = 3;
    tiles_are_cards(ctx, border_mode)
        && panes + RESERVED <= ctx.host_surface_limit().saturating_sub(1) / 2
}

/// Whether `visible` Spatial tiles can all be drawn as the floating panes they behave like. Beyond
/// what the host has surfaces for, all of them stay flat rather than some.
pub(crate) fn floats_spatial_tiles(ctx: &Context<AppRoot>, visible: usize) -> bool {
    const RESERVED: usize = 3;
    desktop_effects(ctx) && visible + RESERVED <= ctx.host_surface_limit().saturating_sub(1) / 2
}

/// A deeper shadow for a pane the pointer is carrying.
pub(crate) fn lifted_pane_chrome() -> tui_lipan::style::OverlayChrome {
    tui_lipan::style::OverlayChrome::rounded(0.75).shadow(
        tui_lipan::style::OverlayShadow::soft()
            .opacity(0.62)
            .blur(2.4)
            .offset(0.0, 0.7),
    )
}

/// Explicit GPU surface overrides for a pane on multi-surface hosts (`max_surfaces > 1`).
#[derive(Clone, Copy)]
pub(crate) struct PaneSurfaceStyle {
    pub(crate) promote: bool,
    pub(crate) offset: (f32, f32),
    pub(crate) size_delta: (f32, f32),
    pub(crate) opacity: f32,
    /// Ease opacity changes, as focus moves or a carried pane is set down. Off, they apply at
    /// once, so a pane turns translucent the moment it is picked up.
    pub(crate) fade: bool,
    pub(crate) chrome: Option<tui_lipan::style::OverlayChrome>,
    /// Where the pane was last drawn, when it has just moved to another layer and its wrapper
    /// mounts afresh there.
    pub(crate) motion_from: Option<Rect>,
}

impl Default for PaneSurfaceStyle {
    fn default() -> Self {
        Self {
            promote: false,
            offset: (0.0, 0.0),
            size_delta: (0.0, 0.0),
            opacity: 1.0,
            fade: false,
            chrome: None,
            motion_from: None,
        }
    }
}

/// A keyed wrapper keeps pane geometry in the host renderer across layout changes.
pub(crate) fn pane_surface(
    element: Element,
    key: String,
    config: TransitionConfig,
    motion: bool,
    style: PaneSurfaceStyle,
) -> Element {
    Animated::new(element)
        .position_transition(motion)
        .size_transition(motion)
        .transition(config)
        .opacity_transition(if style.fade {
            FOCUS_FADE
        } else {
            anim::instant_transition()
        })
        .motion_from(style.motion_from)
        .promote_surface(style.promote)
        .surface_offset(style.offset.0, style.offset.1)
        .surface_size_delta(style.size_delta.0, style.size_delta.1)
        .opacity(style.opacity)
        .surface_chrome(style.chrome)
        .key(key)
}

/// Slide progress for an opening or closing pane: `0.0` fully outside its tile, `1.0` deployed.
///
/// Mirrors [`window_opacity_config`]'s mechanism - the target flips when `opening` clears or
/// `closing` is set, and the transition carries the pane the rest of the way. A pane that never
/// slides reads a constant `1.0`, so the key stays alive and a config change mid-life does not make
/// it jump.
pub(crate) fn slide_progress(ctx: &Context<AppRoot>, pane: &Pane, key: String) -> f32 {
    let animations = ctx.state.config.animations;
    let spec = anim::pane_animation_for_pane(animations, pane);
    match spec.kind {
        anim::PaneAnimationStyle::Slide if !pane.floating => {}
        anim::PaneAnimationStyle::Off
        | anim::PaneAnimationStyle::Scale
        | anim::PaneAnimationStyle::Portal
        | anim::PaneAnimationStyle::Scan
        | anim::PaneAnimationStyle::Particles
        | anim::PaneAnimationStyle::Slide => {
            ctx.transition(key, 1.0, anim::instant_transition());
            return 1.0;
        }
    }
    let (target, enabled) = open_close_target(pane, animations);
    // Disabled means no motion, not a pane parked outside its own tile: snap to deployed rather
    // than letting an instant transition land the target of 0.0 and hide it.
    if !enabled {
        ctx.transition(key, 1.0, anim::instant_transition());
        return 1.0;
    }
    ctx.transition(key, target, spec.transition(pane.closing))
}

/// Where a pane effect that runs forward on open and backward on close is heading, and whether
/// it is timed at all.
///
/// The target follows the lifecycle flags, never the snapshot. A snapshot outlives
/// `Pane::opening` on purpose - it holds the effect mounted and on its original recipe until
/// the terminal goes live - so reading it here would park every opening pane at its starting
/// value for the whole transition and then snap it to settled when the snapshot cleared.
/// Timing follows [`anim::lifecycle_motion_enabled`]: a missing snapshot is not a licence to
/// ignore the Animations master switch.
fn open_close_target(pane: &Pane, animations: anim::WindowAnimationConfig) -> (f32, bool) {
    (
        if pane.closing || pane.opening {
            0.0
        } else {
            1.0
        },
        anim::lifecycle_motion_enabled(animations, pane),
    )
}

/// Progress for a centre-scaled pane while its subtree remains at the settled rectangle.
///
/// Call this on every frame the pane is drawn, not only while it animates: the key has to hold
/// 1.0 before a close flips its target, or the close has nothing to depart from. See the note
/// at the call site in `view::render_workspace_panes`.
pub(crate) fn scale_progress(ctx: &Context<AppRoot>, pane: &Pane, key: String) -> f32 {
    let animations = ctx.state.config.animations;
    let spec = anim::pane_animation_for_pane(animations, pane);
    match spec.kind {
        anim::PaneAnimationStyle::Scale => {}
        anim::PaneAnimationStyle::Off
        | anim::PaneAnimationStyle::Slide
        | anim::PaneAnimationStyle::Portal
        | anim::PaneAnimationStyle::Scan
        | anim::PaneAnimationStyle::Particles => {
            ctx.transition(key, 1.0, anim::instant_transition());
            return 1.0;
        }
    }
    let (target, enabled) = open_close_target(pane, animations);
    if !enabled {
        ctx.transition(key, 1.0, anim::instant_transition());
        return 1.0;
    }
    ctx.transition(key, target, spec.transition(pane.closing))
}

/// How far a floating pane is into the corner tray: 0.0 on screen, 1.0 shown only as its pill.
///
/// Read on every frame the pane's layer is drawn, minimized or not, so the key already rests at
/// its value when the flag flips and the motion has somewhere to depart from. A pane minimized on
/// a workspace that is not drawn loses its key and simply rests in the tray when it is next seen.
pub(crate) fn minimize_progress(ctx: &Context<AppRoot>, pane: &Pane) -> f32 {
    if !pane.floating && !pane.minimized {
        return 0.0;
    }
    let animations = ctx.state.config.animations;
    let config = if animations.enabled && animations.minimize {
        anim::geometry_transition(animations.geometry_duration)
    } else {
        anim::instant_transition()
    };
    ctx.transition(
        format!("rozi-pane-minimize-{}", pane.id),
        if pane.minimized { 1.0_f32 } else { 0.0 },
        config,
    )
}

/// Progress for a full-size pane paint effect, sampled without a view transition.
/// Its rectangle remains at the destination while the renderer advances the mask.
pub(crate) fn pane_reveal_progress(ctx: &Context<AppRoot>, pane: &Pane) -> f32 {
    if anim::pane_reveal_effects_for_pane(ctx.state.config.animations, pane) {
        pane_paint_motion(ctx, pane).sample(ctx.elapsed()).0
    } else {
        1.0
    }
}

/// Pane masks sample the renderer's clock, preserving their lifecycle snapshot and cadence.
/// Lifecycle changes set an anchor once; unrelated updates never restart it.
pub(crate) fn pane_paint_motion(ctx: &Context<AppRoot>, pane: &Pane) -> anim::PanePaintMotion {
    let animations = ctx.state.config.animations;
    let previous = pane.paint_clock.get();
    let clock = match previous {
        Some(clock) if clock.opening == pane.opening && clock.closing == pane.closing => clock,
        _ => {
            let clock = anim::PanePaintClock {
                opening: pane.opening,
                closing: pane.closing,
                started_at: ctx.elapsed(),
                animating: pane.closing
                    || anim::pane_opening_transition(pane)
                    || previous.is_some_and(|clock| clock.opening),
            };
            pane.paint_clock.set(Some(clock));
            clock
        }
    };
    if !anim::lifecycle_motion_enabled(animations, pane) {
        return anim::PanePaintMotion::Fixed(if pane.closing { 0.0 } else { 1.0 });
    }
    if pane.opening && !pane.closing {
        return anim::PanePaintMotion::Fixed(0.0);
    }
    if !clock.animating {
        return anim::PanePaintMotion::Fixed(1.0);
    }
    let motion = anim::PanePaintMotion::Timed {
        started_at: clock.started_at,
        transition: anim::pane_animation_for_pane(animations, pane).transition(pane.closing),
        closing: pane.closing,
        interval: std::time::Duration::from_nanos(
            1_000_000_000
                / u64::from(ctx.state.runtime_frame_rate().clamp(
                    1,
                    if anim::pane_animation_for_pane(animations, pane).kind
                        == anim::PaneAnimationStyle::Particles
                    {
                        30
                    } else {
                        480
                    },
                )),
        ),
    };
    if !pane.closing && motion.sample(ctx.elapsed()).1 {
        anim::PanePaintMotion::Fixed(1.0)
    } else {
        motion
    }
}

/// Preserve the fade's current value when a pane moves from its live canvas into the
/// paint-only closing layer. Seed the remounted wrapper once, then hand it the final target.
/// The wrapper continues to own the fade, including the image encoding target.
pub(crate) fn pane_fade(ctx: &Context<AppRoot>, pane: &Pane) -> Fade {
    let target = anim::pane_opacity_target(ctx.state.config.animations, pane);
    let transition = window_opacity_config(ctx, pane);
    let current = ctx.transition(pane.keys.opacity.clone(), target, transition);
    let was_closing = pane.fade_closing.replace(pane.closing);
    let stage = if pane.closing {
        anim::FadeStage::next(!was_closing, pane.fade_stage.get())
    } else {
        anim::FadeStage::Handoff
    };
    pane.fade_stage.set(stage);
    Fade {
        current,
        target,
        transition,
        stage,
    }
}

pub(crate) fn window_opacity_config(ctx: &Context<AppRoot>, pane: &Pane) -> TransitionConfig {
    let animations = ctx.state.config.animations;
    let snapshot_active = pane
        .closing_animation
        .or(pane.opening_animation)
        .is_some_and(|snapshot| snapshot.active);
    if !animations.enabled && !snapshot_active {
        return anim::instant_transition();
    }
    // A slide is not faded: it is clipped to its tile, so it genuinely emerges. A fade on top
    // would make the leading edge ghostly instead of solid. Off does not fade either; its
    // opacity target is already the settled value, so the transition is instant.
    let spec = anim::pane_animation_for_pane(animations, pane);
    if !anim::pane_opacity_animates(animations, pane) {
        return anim::instant_transition();
    }
    if anim::pane_opening_transition(pane) || pane.closing {
        spec.visual_transition(pane.closing)
    } else {
        anim::instant_transition()
    }
}

/// The colour a layer under a dialog or the scratchpad dims toward. On a light theme the backdrop
/// would wash the layer out instead of dimming it.
pub(crate) fn scrim(ctx: &Context<AppRoot>) -> Color {
    ctx.state
        .theme
        .scrim(ctx.host_terminal_colors().map(|colors| colors.bg))
}

pub(crate) fn scratch_transition_config(ctx: &Context<AppRoot>) -> TransitionConfig {
    let animations = ctx.state.config.animations;
    if animations.enabled && animations.tile_float {
        anim::geometry_transition(anim::scratch_transition_duration(
            animations.geometry_duration,
        ))
    } else {
        anim::instant_transition()
    }
}

/// Timing for focus colour changes on pane chrome, workbar tabs, and sidebar rows.
///
/// Instant on the first frame of a new session view: the incoming session should appear already
/// focused, with only its layer fading in, rather than its chrome animating out of the previous
/// session's colours. See [`crate::state::State::session_view_changed`].
pub(crate) fn focus_chrome_transition_config(ctx: &Context<AppRoot>) -> TransitionConfig {
    let animations = ctx.state.config.animations;
    if animations.enabled && animations.focus_chrome && !ctx.state.session_view_changed.get() {
        TransitionConfig {
            duration: animations.focus_chrome_duration,
            easing: Easing::EaseInOutCubic,
        }
    } else {
        anim::instant_transition()
    }
}

pub(super) fn mode_chip(mode: Mode, theme: &Theme) -> Option<(&'static str, Color)> {
    match mode {
        Mode::Resize => Some((" RESIZE ", theme.splitter.active)),
        Mode::Copy => Some((" COPY ", theme.status.info)),
        Mode::Hint => Some((" HINT ", theme.status.info)),
        Mode::Normal => None,
    }
}

pub(super) fn mode_border_color(ctx: &Context<AppRoot>) -> Option<Color> {
    let mode = ctx.state.mode;
    mode_chip(mode, &ctx.state.theme)
        .filter(|_| mode.shows_shortcut_feedback())
        .map(|(_, color)| color)
}

const MODE_PULSE: &str = "rozi-blocked-shortcut-pulse";

fn mode_pulse_transition() -> TransitionConfig {
    TransitionConfig {
        duration: std::time::Duration::from_millis(340),
        easing: Easing::EaseOutQuad,
    }
}

pub(crate) fn pulse_mode_chrome(ctx: &mut Context<AppRoot>) -> Update {
    let animations = ctx.state.config.animations;
    if !animations.enabled || !animations.focus_chrome {
        return Update::none();
    }
    ctx.restart_transition_from(MODE_PULSE, 0.55_f32, 0.0, mode_pulse_transition());
    Update::paint()
}

pub(crate) fn clear_mode_pulse(ctx: &mut Context<AppRoot>) {
    ctx.snap_transition(MODE_PULSE, 0.0_f32);
}

pub(super) fn mode_pulse(ctx: &Context<AppRoot>) -> EffectAmount {
    let animations = ctx.state.config.animations;
    if animations.enabled && animations.focus_chrome {
        ctx.animated_amount(MODE_PULSE, 0.0, mode_pulse_transition())
    } else {
        0.0.into()
    }
}

pub(super) fn mode_border_pulse(ctx: &Context<AppRoot>) -> ColorTransform {
    ColorTransform::tint(ctx.state.theme.surface.backdrop, mode_pulse(ctx))
}

/// One breath of an alert, from `peak` to `trough` and back, as a pulse the animation registry
/// owns. `None` while the pulse chain is not running. `calm` picks the slower rate.
///
/// Every surface that breathes with an alert - a pane's border and content tint, and a marked
/// workspace tab - reads a pulse from here, and each is anchored where the chain's beat is: the instant it armed, plus the turn
/// that surface starts fading on (the first, or the second at the calm rate). Before that turn it
/// holds at `peak`; from there it eases to `trough` over one beat and back over the next. Its value
/// is therefore a function of the clock alone. However late the chain's ticks are handled, however
/// long the loop stalls, and whenever a pane starts alerting or a surface starts being drawn, every
/// surface sits at the point of the breath the clock says, in step with the others.
///
/// Each `key` is shared by every surface reading it, so everything alerting at a rate reads one
/// pulse. The renderer resolves it on each frame, so a breath repaints but never rebuilds the view.
fn alert_pulse(
    ctx: &Context<AppRoot>,
    key: &'static str,
    calm: bool,
    peak: f32,
    trough: f32,
) -> Option<EffectAmount> {
    let state = &ctx.state;
    if !state.alert_pulse_armed {
        return None;
    }
    let beat = state.alert_pulse_half * if calm { 2 } else { 1 };
    Some(
        ctx.pulsing_amount(
            key,
            EffectPulse::new(peak, trough)
                .period(beat * 2)
                .easing(Easing::EaseInOutCubic)
                .frame_rate(anim::ALERT_PULSE_FRAME_RATE)
                .starting_at(state.alert_pulse_armed_at + beat),
        ),
    )
}

/// How strongly the content alert tint covers a pane's text and background: from
/// [`anim::ALERT_CONTENT_TINT`] at the peak of the breath to nothing at its trough.
pub(crate) fn alert_tint_pulse(ctx: &Context<AppRoot>, calm: bool) -> Option<EffectAmount> {
    let key = if calm {
        "rozi-alert-tint-calm"
    } else {
        "rozi-alert-tint"
    };
    alert_pulse(ctx, key, calm, anim::ALERT_CONTENT_TINT, 0.0)
}

/// How far alert chrome - a pane border, or a marked workspace tab - has moved from its peak colour
/// toward its trough: nothing at the peak of the breath, all the way at its trough.
pub(crate) fn alert_chrome_pulse(ctx: &Context<AppRoot>, calm: bool) -> Option<EffectAmount> {
    let key = if calm {
        "rozi-alert-chrome-calm"
    } else {
        "rozi-alert-chrome"
    };
    alert_pulse(ctx, key, calm, 0.0, 1.0)
}

/// A pane chrome colour, as a paint the renderer resolves while drawing.
///
/// `animated_color` rather than `transition`: chrome colours only ever land in styles, so naming
/// the fade instead of embedding its current value keeps this element identical for the whole
/// 160ms. Each frame of a focus change is then a repaint rather than a rebuild of every pane,
/// workbar segment and sidebar row in the window.
/// These take the `Pane` rather than its id because the key they need is already built and
/// cached on it. Formatting `rozi-pane-chrome-{id}-{slot}` here cost two allocations per slot
/// per pane per frame, for an identity that is fixed for the pane's whole life.
pub(crate) fn chrome_color(
    ctx: &Context<AppRoot>,
    pane: &Pane,
    slot: ChromeSlot,
    target: Color,
) -> Paint {
    // Only truecolor targets may fade. Named/indexed ANSI colors must be emitted
    // verbatim so the user's terminal palette resolves them; blending them animates
    // through `Color::Rgb` (`blend_toward` always returns Rgb), which bypasses the
    // palette and flips the hue mid-fade - e.g. an ANSI theme's `LightCyan` chrome
    // shows as true cyan while the focus animation runs but as the palette color at
    // rest. Snapping keeps palette themes consistent (and matching the workbar).
    let config = if crate::ops::theme::chrome_color_animates(target) {
        focus_chrome_transition_config(ctx)
    } else {
        anim::instant_transition()
    };
    ctx.animated_color(pane.keys.chrome(slot).clone(), target, config)
}

fn paint_frame_interval(ctx: &Context<AppRoot>) -> std::time::Duration {
    std::time::Duration::from_nanos(
        1_000_000_000 / u64::from(ctx.state.runtime_frame_rate().max(1)),
    )
}

/// How far a newly shown session has taken over the screen.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SessionReveal {
    /// Opacity of the session content layer (workbar and workspace) over the outgoing session
    /// beneath it, heading for `1.0`. Below 1 only while a fade reveal is running.
    pub(crate) opacity: Fade,
    /// How far the portal has opened or the wave has crossed, `1.0` when neither is drawn.
    pub(crate) portal: anim::PanePaintMotion,
}

/// The reveal of the session content layer, for the configured [`anim::SessionAnimationStyle`].
///
/// The attachment has already swapped by the time this runs; only its presentation moves. The
/// first frame after [`State::session_view_revision`] moves restarts the reveal from its beginning:
/// a transparent layer for a fade, a closed portal for a portal. The very
/// first render has no previous session to delimit from, so the client's initial frame never
/// animates.
///
/// [`State::session_view_revision`]: crate::state::State::session_view_revision
pub(crate) fn session_reveal(ctx: &Context<AppRoot>) -> SessionReveal {
    let revision = ctx.state.session_view_revision;
    let previous = ctx.state.session_reveal_seen.replace(Some(revision));
    let changed = previous.is_some_and(|seen| seen != revision);
    let was_changed = ctx.state.session_view_changed.replace(changed);
    let stage = anim::FadeStage::next(
        changed,
        if was_changed {
            anim::FadeStage::Restart
        } else {
            anim::FadeStage::Running
        },
    );
    if changed {
        // Anchor the incoming session once. Disabling animations makes the sampled duration
        // instant, so an in-flight reveal immediately settles.
        ctx.state.session_reveal_started.set(Some(ctx.elapsed()));
    }
    let animations = ctx.state.config.animations;
    let config =
        anim::session_reveal_transition(animations).unwrap_or_else(anim::instant_transition);
    let motion = ctx
        .state
        .session_reveal_started
        .get()
        .map(|started_at| anim::PanePaintMotion::Timed {
            started_at,
            transition: config,
            closing: false,
            interval: paint_frame_interval(ctx),
        })
        // A finished reveal settles for good. Left timed, the portal or wave scope keeps a
        // backdrop-reading effect mounted, and no pane under it can get its own host surface.
        .filter(|motion| !motion.sample(ctx.elapsed()).1);
    if motion.is_none() {
        ctx.state.session_reveal_started.set(None);
    }
    let motion = motion.unwrap_or(anim::PanePaintMotion::Fixed(1.0));
    let progress = motion.sample(ctx.elapsed()).0;
    match animations.session {
        anim::SessionAnimationStyle::Off | anim::SessionAnimationStyle::Fade => SessionReveal {
            opacity: Fade {
                current: progress,
                target: 1.0,
                transition: config,
                stage,
            },
            portal: anim::PanePaintMotion::Fixed(1.0),
        },
        anim::SessionAnimationStyle::Portal | anim::SessionAnimationStyle::Wave => SessionReveal {
            opacity: Fade::settled(),
            portal: motion,
        },
    }
}

/// The screenshot flash for this frame: what it covers and how strongly it tints, or `None` at rest.
///
/// Restarted from its peak on the first frame after each screenshot, the same way
/// [`session_reveal`] restarts. Its clock is sampled only on view updates; Animated owns the
/// intermediate paints. Two bounded refreshes hand over its target and restore the normal tint.
pub(crate) fn screenshot_flash(
    ctx: &Context<AppRoot>,
) -> Option<(crate::state::ScreenshotTarget, f32)> {
    let flash = ctx.state.screenshot.flash?;
    if !anim::screenshot_flash_enabled(ctx.state.config.animations) {
        return None;
    }
    let previous = ctx
        .state
        .screenshot
        .flash_seen
        .replace(Some(flash.revision));
    let restarted = previous != Some(flash.revision);
    if restarted {
        ctx.state.screenshot.flash_started.set(ctx.elapsed());
        // The tint needs a handoff even if the flash is currently suppressed by a dim/reveal,
        // or its layer already has the peak opacity and emits no transition-end callback.
        ctx.link()
            .send(crate::Msg::SchedulePaintRefresh(paint_frame_interval(ctx)));
        ctx.link()
            .send(crate::Msg::SchedulePaintRefresh(anim::SCREENSHOT_FLASH));
    }
    let stage = &ctx.state.screenshot.flash_stage;
    stage.set(anim::FadeStage::next(restarted, stage.get()));
    let progress = anim::PanePaintMotion::Timed {
        started_at: ctx.state.screenshot.flash_started.get(),
        transition: anim::screenshot_flash_transition(),
        closing: false,
        interval: paint_frame_interval(ctx),
    }
    .sample(ctx.elapsed())
    .0;
    (progress < 1.0).then_some((flash.target, anim::SCREENSHOT_FLASH_PEAK * (1.0 - progress)))
}

/// What a screenshot flash tints toward: the theme accent, else the focused border colour.
pub(crate) fn screenshot_flash_color(theme: &Theme) -> Color {
    match theme.accent.fg {
        Some(Paint::Solid(color) | Paint::Alpha { color, .. }) => color,
        _ => theme.border_active,
    }
}

/// A fade this frame: the opacity its transition is at, the one it settles on, its timing, and
/// its [`anim::FadeStage`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fade {
    pub current: f32,
    pub target: f32,
    pub transition: TransitionConfig,
    pub stage: anim::FadeStage,
}

impl Fade {
    /// A fade with nothing to do: fully opaque, and staying so.
    pub(crate) fn settled() -> Self {
        Self {
            current: 1.0,
            target: 1.0,
            transition: anim::instant_transition(),
            stage: anim::FadeStage::Running,
        }
    }

    /// A screenshot flash of `strength` toward its colour, easing back to none.
    pub(crate) fn flash(strength: f32, stage: anim::FadeStage) -> Self {
        Self {
            current: 1.0 - strength,
            target: 1.0,
            transition: anim::screenshot_flash_transition(),
            stage,
        }
    }
}

/// What a fading layer's `Animated` is given this frame.
///
/// A fade is handed to the layer at the opacity it ends at, with its timing, and the layer's
/// `Animated` runs it. tui-lipan recolours the images under an `Animated` at the opacity it is
/// heading for, so they encode once per fade. Stepping the opacity from the view instead makes
/// every frame a new final opacity: each image under the layer re-encodes and retransmits on every
/// frame, and shows black until the fade stops.
///
/// Only the frame a fade changes carries its timing: on a [`anim::FadeStage::Restart`] the layer
/// snaps to where the fade begins, on the [`anim::FadeStage::Handoff`] after it the layer is given
/// where it ends. Every other frame is instant, since the same `Animated` may follow the layer's
/// height, which snaps on resize; the fade already running is unaffected.
///
/// One `Animated` runs one transition, so each layer carries exactly one fade. Fades that overlap
/// on their own timelines - a session reveal and the dim of the picker that started it - each take
/// a layer of their own; nested fades toward the same colour compound exactly.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LayerFade {
    /// The opacity handed to the `Animated`.
    pub opacity: f32,
    pub color: Color,
    pub transition: TransitionConfig,
}

impl LayerFade {
    /// `fade` as a layer's fade toward `color`.
    pub(crate) fn new(fade: Fade, color: Color) -> Self {
        let (opacity, transition) = fade.staged();
        Self {
            opacity,
            color,
            transition,
        }
    }

    pub(crate) fn apply(self, animated: Animated) -> Animated {
        animated
            .opacity(self.opacity)
            .opacity_target(self.color)
            .transition(self.transition)
    }
}

/// `fade` as a layer's fade over whatever is painted beneath it, rather than toward a colour:
/// colours blend with it and glyphs crossfade with the layer's. Handed to the `Animated` the way
/// [`LayerFade`] hands it. Image pixels under the layer take no part in it.
pub(crate) fn crossfade(fade: Fade, animated: Animated) -> Animated {
    let (opacity, transition) = fade.staged();
    animated.opacity(opacity).transition(transition)
}

impl Fade {
    /// The opacity and timing an `Animated` is given this frame; see [`LayerFade`].
    fn staged(self) -> (f32, TransitionConfig) {
        match self.stage {
            anim::FadeStage::Restart => (self.current, anim::instant_transition()),
            anim::FadeStage::Handoff => (self.target, self.transition),
            anim::FadeStage::Running => (self.target, anim::instant_transition()),
        }
    }
}

/// A dimmable layer's fade: the UI screenshot flash's tint, or its dim toward `backdrop`.
///
/// The flash rides the dim's layer rather than an effect scope of its own, because every level
/// wrapped around the whole view tree is recursion each frame carries. A dimmed layer keeps its
/// dim: a flash is not worth un-dimming a dialog's backdrop for.
pub(crate) fn layer_fade(dim: Fade, backdrop: Color, flash: Option<(Color, Fade)>) -> LayerFade {
    match flash {
        Some((color, flash)) if dim.current >= 1.0 => LayerFade::new(flash, color),
        _ => LayerFade::new(dim, backdrop),
    }
}

/// How the outgoing session's layer leaves once a switch replaces it.
///
/// It stays painted beneath its successor, so an opaque successor covers it at once. It matters
/// in two places. During a fresh attach's grace period it stands in for a Connecting scene that
/// would only flash. And it is what the reveal plays over, so under a reveal it has to outlast
/// both the grace period and the reveal: a portal opens over it as it recedes, and a fade
/// crossfades from it, so it holds whole until the incoming session has covered it. With no
/// reveal, ease-in keeps it nearly whole for a local attach, which lands in tens of
/// milliseconds, and only a slow one watches it fade into Connecting.
pub(crate) fn session_layer_exit(animations: anim::WindowAnimationConfig) -> ExitAnimation {
    let hold = crate::ops::session::CONNECT_HOLD;
    let millis = |duration: std::time::Duration| duration.as_millis() as u64;
    match anim::session_reveal_transition(animations) {
        Some(portal) if anim::session_portal_enabled(animations) => {
            ExitAnimation::new(millis(hold + portal.duration))
                .opacity(anim::SESSION_PORTAL_RECEDE)
                .easing(Easing::EaseInQuad)
        }
        // The wave wipes the outgoing session away, so it holds whole like a fade's.
        Some(fade) => ExitAnimation::new(millis(hold + fade.duration)).keep_opacity(),
        None => ExitAnimation::new(millis(hold)).easing(Easing::EaseInQuad),
    }
}

/// Record a workspace switch for [`workspace_offsets`] to slide between. Runs after every update,
/// key, and viewport change, because the view may not change the runtime.
pub(crate) fn sync_workspace_slide(ctx: &mut Context<AppRoot>) {
    let active = ctx.state.current().active_workspace;
    let epoch = ctx.state.runtime_epoch;
    let content_viewport = ctx.state.content_viewport(ctx.viewport());
    let previous = ctx.state.workspace_slide;
    let switched = !previous.is_some_and(|slide| slide.epoch == epoch && slide.active == active);
    let mut slide = match previous {
        Some(slide) if !switched => slide,
        _ => {
            let shown = ctx.state.workspace_shown.get();
            let same_attachment = shown.is_some_and(|(shown_epoch, _)| shown_epoch == epoch);
            WorkspaceSlide {
                epoch,
                active,
                outgoing: shown
                    .filter(|_| same_attachment)
                    .map_or(active, |(_, shown_active)| shown_active),
                same_attachment,
                motion: previous.is_some_and(|slide| slide.motion),
                content_viewport: previous.map_or(content_viewport, |slide| slide.content_viewport),
            }
        }
    };
    let motion =
        workspace_motion_enabled(ctx.state.config.animations, false, slide.same_attachment);
    // A zero-length request leaves a page already sliding toward an unchanged target in motion, so
    // turning motion off or resizing the workspace lands every page where it belongs.
    let resized = slide.content_viewport != content_viewport;
    if (slide.motion && !motion) || resized {
        for index in 0..ctx.state.current().workspaces.len() {
            let target = workspace_target(index, active);
            ctx.snap_transition(workspace_slide_key(epoch, index), target);
        }
    }
    slide.motion = motion;
    slide.content_viewport = content_viewport;
    ctx.state.workspace_slide = Some(slide);
}

/// Seed every workspace off-screen on its numbered side. Only the outgoing and active pages
/// travel, so jumping from 1 to 9 does not sweep through the seven intermediate workspaces.
pub(crate) fn workspace_offsets(ctx: &Context<AppRoot>, resized: bool) -> Vec<(usize, f32)> {
    let active = ctx.state.current().active_workspace;
    let slide = ctx
        .state
        .workspace_slide
        .filter(|slide| slide.epoch == ctx.state.runtime_epoch && slide.active == active);
    let outgoing = slide.map_or(active, |slide| slide.outgoing);
    let shown = (ctx.state.runtime_epoch, active);
    // Another workspace or another session replaces the whole screen, and the slide or portal
    // already shows where the user went. A smear from the old screen's cursor to the new one's
    // would join two unrelated places, so the cursor arrives without a trail. Decided here, from
    // what the frame shows, so switches that end back where they started ask for nothing.
    if ctx
        .state
        .workspace_shown
        .replace(Some(shown))
        .is_some_and(|previous| previous != shown)
    {
        ctx.skip_cursor_trail();
    }
    let same_attachment = slide.is_some_and(|slide| slide.same_attachment);
    let enabled = workspace_motion_enabled(ctx.state.config.animations, resized, same_attachment);
    let mut visible = Vec::with_capacity(2);
    for index in 0..ctx.state.current().workspaces.len() {
        let moving = index == active || index == outgoing;
        let offset = workspace_offset(ctx, index, active, enabled && moving);
        if index == active || (moving && offset.abs() < 1.0) {
            visible.push((index, offset));
        }
    }
    // Keep the destination above the outgoing page when a rapid switch reverses their motion.
    visible.sort_by_key(|(index, _)| *index == active);
    visible
}

fn workspace_motion_enabled(
    animations: anim::WindowAnimationConfig,
    resized: bool,
    same_attachment: bool,
) -> bool {
    animations.enabled
        && animations.workspace
        && !animations.workspace_duration.is_zero()
        && !resized
        && same_attachment
}

fn workspace_offset(ctx: &Context<AppRoot>, index: usize, active: usize, animate: bool) -> f32 {
    let target = workspace_target(index, active);
    let config = if animate {
        TransitionConfig {
            duration: ctx.state.config.animations.workspace_duration,
            easing: tui_lipan::animation::Easing::EaseOutQuad,
        }
    } else {
        anim::instant_transition()
    };
    ctx.transition(
        workspace_slide_key(ctx.state.runtime_epoch, index),
        target,
        config,
    )
}

/// Where a page rests: off-screen on its numbered side, or in view when active.
fn workspace_target(index: usize, active: usize) -> f32 {
    match index.cmp(&active) {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    }
}

fn workspace_slide_key(epoch: u64, index: usize) -> String {
    format!("rozi-workspace-slide-{epoch}-{index}")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::layout::anim;

    use tui_lipan::TestBackend;
    use tui_lipan::{Color, Rect};

    use crate::AppRoot;

    struct PickerPaintProbe {
        style: anim::PickerAnimationStyle,
        views: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl tui_lipan::Component for PickerPaintProbe {
        type State = bool;
        type Properties = ();
        type Message = bool;
        fn create_state(&self, _: &()) -> bool {
            false
        }
        fn update(
            &mut self,
            visible: bool,
            ctx: &mut tui_lipan::Context<Self>,
        ) -> tui_lipan::Update {
            ctx.state = visible;
            tui_lipan::Update::full()
        }
        fn view(&self, ctx: &tui_lipan::Context<Self>) -> tui_lipan::Element {
            use tui_lipan::prelude::*;
            self.views.set(self.views.get() + 1);
            let mut root = ZStack::new().child(Button::new("underneath").key("underneath"));
            if ctx.state {
                root = root.child(
                    Modal::new()
                        .title("Picker")
                        .width(Length::Px(30))
                        .height(Length::Px(7))
                        .animation(super::picker_animation(anim::WindowAnimationConfig {
                            picker: self.style,
                            ..Default::default()
                        }))
                        .child(Button::new("picker content").key("picker-input"))
                        .key("picker-modal"),
                );
            }
            root.into()
        }
    }

    #[test]
    fn picker_lifecycle_paints_without_rebuilding_and_reopens_without_remounting() {
        use anim::PickerAnimationStyle;
        for style in [
            PickerAnimationStyle::Fade,
            PickerAnimationStyle::Rise,
            PickerAnimationStyle::Portal,
            PickerAnimationStyle::Scan,
        ] {
            let views = std::rc::Rc::new(std::cell::Cell::new(0));
            let mut backend = tui_lipan::TestBackend::new(PickerPaintProbe {
                style,
                views: views.clone(),
            });
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 60,
                h: 20,
            });
            backend.render();
            backend.dispatch(true).unwrap();
            backend.pump().unwrap();
            let input_id = backend.focused().unwrap();
            let entering = backend.capture_frame().to_ansi_text();
            let before = views.get();
            backend.advance_frame(Duration::from_millis(50));
            assert_eq!(
                views.get(),
                before,
                "{style:?}: entering ticks must be paint-only"
            );
            assert_ne!(backend.capture_frame().to_ansi_text(), entering);
            backend.advance(style.enter_transition().duration);
            assert!(
                backend
                    .capture_frame()
                    .plain_text()
                    .contains("picker content")
            );
            let settled_views = views.get();
            for _ in 0..20 {
                backend.advance_frame(Duration::from_millis(50));
            }
            assert_eq!(
                views.get(),
                settled_views,
                "{style:?}: settled picker must not tick the view"
            );
            backend.dispatch(false).unwrap();
            assert_ne!(
                backend.focused(),
                Some(input_id),
                "closing input must lose focus immediately"
            );
            let before = views.get();
            backend.advance_frame(Duration::from_millis(30));
            assert_eq!(
                views.get(),
                before,
                "{style:?}: closing ticks must be paint-only"
            );
            backend.dispatch(true).unwrap();
            assert_eq!(
                backend.focused(),
                Some(input_id),
                "reopening should retain input identity"
            );
            backend.advance(style.enter_transition().duration);
            backend.dispatch(false).unwrap();
            backend.advance(style.exit_transition().duration + Duration::from_millis(50));
            assert!(
                !backend
                    .capture_frame()
                    .plain_text()
                    .contains("picker content")
            );
        }
        let disabled = anim::WindowAnimationConfig {
            enabled: false,
            ..Default::default()
        };
        assert!(super::picker_animation(disabled).is_none());
        assert!(
            super::picker_animation(anim::WindowAnimationConfig {
                picker: PickerAnimationStyle::Off,
                ..Default::default()
            })
            .is_none()
        );
        // Turning picker animations off turns the context menu's own fade off with them.
        assert!(
            super::context_menu_animation(anim::WindowAnimationConfig {
                picker: PickerAnimationStyle::Off,
                ..Default::default()
            })
            .is_none()
        );
    }

    fn in_stack(body: impl FnOnce() + Send + 'static) {
        crate::test_support::on_large_stack(body);
    }

    const VIEWPORT_W: u16 = 80;
    const VIEWPORT_H: u16 = 24;

    fn backend() -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new(AppRoot::default());
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: VIEWPORT_W,
            h: VIEWPORT_H,
        });
        backend.render();
        backend
    }

    /// Backgrounds only: the workbar clock may change its text between frames, never its colour.
    fn backgrounds(backend: &TestBackend<AppRoot>) -> Vec<Color> {
        backend
            .capture_frame()
            .cells
            .into_iter()
            .map(|cell| cell.bg)
            .collect()
    }

    fn reveal_duration(backend: &TestBackend<AppRoot>) -> Duration {
        crate::layout::anim::session_reveal_transition(backend.state().config.animations)
            .expect("session reveal enabled")
            .duration
    }

    #[test]
    fn a_new_session_view_resolves_in_and_then_settles() {
        in_stack(|| {
            let mut backend = backend();
            backend.state_mut().config.animations.session = anim::SessionAnimationStyle::Fade;
            let settled = backgrounds(&backend);

            backend.state_mut().session_view_revision += 1;
            backend.render();
            assert_ne!(
                backgrounds(&backend),
                settled,
                "the incoming session should start crossfading from what was beneath it"
            );

            // The layer is handed the fade on the frame after the restart, a test tick later.
            let duration = reveal_duration(&backend);
            backend.advance(duration + Duration::from_millis(80));
            assert_eq!(backgrounds(&backend), settled);

            // Nothing new to reveal: a redraw of the same session must not fade again.
            backend.render();
            assert_eq!(backgrounds(&backend), settled);
        });
    }

    /// Two tiled panes, `focus` focused, the session fade off so frames compare exactly.
    fn two_panes(focus: crate::pane::id::PaneId) -> TestBackend<AppRoot> {
        let mut backend = backend();
        {
            let state = backend.state_mut();
            state.config.animations.session = anim::SessionAnimationStyle::Off;
            let workspace = &mut state.current_mut().workspaces[0];
            for id in [1, 2] {
                let mut pane = crate::state::Pane::new(id, 100, tui_lipan::FloatRect::default());
                pane.opening = false;
                workspace.panes.push(pane);
                crate::layout::tiling::append_tiled_window(workspace, id);
            }
            workspace.focused_pane = Some(focus);
            state.current_mut().focused_pane = Some(focus);
        }
        backend.render();
        backend.advance(Duration::from_secs(1));
        backend
    }

    fn move_focus(backend: &mut TestBackend<AppRoot>, focus: crate::pane::id::PaneId) {
        let state = backend.state_mut();
        state.current_mut().workspaces[0].focused_pane = Some(focus);
        state.current_mut().focused_pane = Some(focus);
    }

    /// Pane ids repeat across sessions, and chrome transitions are keyed by pane id. The incoming
    /// session's focused pane must arrive focused rather than fading out of the colours the
    /// outgoing session's pane with the same id was wearing.
    #[test]
    fn a_new_session_view_arrives_with_its_focus_chrome_settled() {
        in_stack(|| {
            let settled = backgrounds(&two_panes(2));
            let foregrounds = |backend: &TestBackend<AppRoot>| -> Vec<Color> {
                backend
                    .capture_frame()
                    .cells
                    .into_iter()
                    .map(|cell| cell.fg)
                    .collect()
            };
            let settled_fg = foregrounds(&two_panes(2));

            let mut switched = two_panes(1);
            move_focus(&mut switched, 2);
            switched.state_mut().session_view_revision += 1;
            switched.render();
            assert_eq!(backgrounds(&switched), settled);
            assert_eq!(foregrounds(&switched), settled_fg);

            // Control: the same focus move inside one session still animates.
            let mut moved = two_panes(1);
            move_focus(&mut moved, 2);
            moved.render();
            assert_ne!(foregrounds(&moved), settled_fg);
        });
    }

    fn symbols(backend: &TestBackend<AppRoot>) -> Vec<String> {
        backend
            .capture_frame()
            .cells
            .into_iter()
            .map(|cell| cell.symbol)
            .collect()
    }

    /// The real layer stack under a portal switch: the outgoing session is retained beneath the
    /// incoming one, and the portal opens from the centre. Midway, cells near the centre already
    /// show the new session while cells near the edge still show the old one.
    #[test]
    fn a_portal_switch_opens_the_new_session_over_the_old_one() {
        in_stack(|| {
            let mut old = two_panes(1);
            {
                old.state_mut().config.animations.session = anim::SessionAnimationStyle::Portal;
            }
            old.render();
            let before = symbols(&old);

            // Another session takes the foreground: a different attachment under a new id.
            {
                let state = old.state_mut();
                state.attachment = crate::state::Attachment::new();
                state.runtime_epoch = 99;
                state.current_mut().epoch = 99;
                state.session_view_revision += 1;
            }
            old.render();
            let duration = anim::session_reveal_transition(old.state().config.animations)
                .expect("portal enabled")
                .duration;
            old.advance(duration / 2);
            let midway = symbols(&old);
            old.advance(duration + Duration::from_secs(1));
            let after = symbols(&old);

            let width = usize::from(VIEWPORT_W);
            let height = usize::from(VIEWPORT_H);
            let reach = |index: usize| {
                let (x, y) = ((index % width) as f32, (index / width) as f32);
                let (cx, cy) = ((width - 1) as f32 / 2.0, (height - 1) as f32 / 2.0);
                let max = cx.hypot(cy * 2.0);
                (x - cx).hypot((y - cy) * 2.0) / max
            };
            let changed: Vec<usize> = (0..before.len())
                .filter(|&index| before[index] != after[index])
                .collect();
            let inner: Vec<usize> = changed
                .iter()
                .copied()
                .filter(|&i| reach(i) < 0.2)
                .collect();
            let outer: Vec<usize> = changed
                .iter()
                .copied()
                .filter(|&i| reach(i) > 0.85)
                .collect();
            assert!(
                !inner.is_empty() && !outer.is_empty(),
                "the two sessions must differ at both"
            );
            for index in inner {
                assert_eq!(
                    midway[index], after[index],
                    "centre cell {index} shows the new session"
                );
            }
            for index in outer {
                assert_eq!(
                    midway[index], before[index],
                    "edge cell {index} still shows the old one"
                );
            }
            assert_ne!(midway, after, "the portal is still opening midway");
        });
    }

    /// The real layer stack under a wave switch: the outgoing session is retained beneath the
    /// incoming one and the wave wipes it away from the left. A quarter of the way through, the
    /// left columns already show the new session while the right ones still show the old.
    #[test]
    fn a_wave_switch_wipes_the_old_session_away_from_the_left() {
        in_stack(|| {
            let mut old = two_panes(1);
            old.state_mut().config.animations.session = anim::SessionAnimationStyle::Wave;
            old.render();
            let before = symbols(&old);
            {
                let state = old.state_mut();
                state.attachment = crate::state::Attachment::new();
                state.runtime_epoch = 99;
                state.current_mut().epoch = 99;
                state.session_view_revision += 1;
            }
            old.render();
            let duration = reveal_duration(&old);
            old.advance(duration / 4);
            let early = symbols(&old);
            old.advance(duration + Duration::from_secs(1));
            let after = symbols(&old);

            let width = usize::from(VIEWPORT_W);
            let column = |index: usize| (index % width) as f32 / width as f32;
            let changed: Vec<usize> = (0..before.len())
                .filter(|&index| before[index] != after[index])
                .collect();
            let left: Vec<usize> = changed
                .iter()
                .copied()
                .filter(|&i| column(i) < 0.15)
                .collect();
            let right: Vec<usize> = changed
                .iter()
                .copied()
                .filter(|&i| column(i) > 0.8)
                .collect();
            assert!(
                !left.is_empty() && !right.is_empty(),
                "the two sessions must differ at both edges"
            );
            for index in left {
                assert_eq!(
                    early[index], after[index],
                    "left cell {index} shows the new session"
                );
            }
            for index in right {
                assert_eq!(
                    early[index], before[index],
                    "right cell {index} still shows the old one"
                );
            }
            assert_eq!(
                duration,
                old.state().config.animations.geometry_duration * 4,
                "the wave runs four times geometry_ms"
            );
        });
    }

    /// Switching straight back to the session just left, while its layer is still retained beneath
    /// the one that replaced it: the portal opens over the outgoing session again rather than the
    /// revived layer surfacing from under it.
    #[test]
    fn a_portal_switch_back_mid_reveal_opens_a_new_portal() {
        in_stack(|| {
            let portal = || {
                let mut backend = two_panes(1);
                backend.state_mut().config.animations.session = anim::SessionAnimationStyle::Portal;
                backend.render();
                backend.advance(Duration::from_secs(1));
                backend
            };
            // Another session takes the foreground; its predecessor's attachment is handed back.
            let switch = |backend: &mut TestBackend<AppRoot>, attachment, epoch| {
                let state = backend.state_mut();
                let previous = std::mem::replace(&mut state.attachment, attachment);
                state.runtime_epoch = epoch;
                state.current_mut().epoch = epoch;
                state.session_view_revision += 1;
                backend.render();
                previous
            };
            let mut backend = portal();
            let duration = reveal_duration(&backend);
            switch(&mut backend, crate::state::Attachment::new(), 99);
            backend.advance(duration + Duration::from_secs(1));
            let second = symbols(&backend);

            // Switch away again, and back before the portal onto the other session settles.
            let mut backend = portal();
            let first = symbols(&backend);
            let first_epoch = backend.state().runtime_epoch;
            let first_attachment = switch(&mut backend, crate::state::Attachment::new(), 99);
            backend.advance(duration / 4);
            switch(&mut backend, first_attachment, first_epoch);
            backend.advance(duration / 2);
            let midway = symbols(&backend);

            let width = usize::from(VIEWPORT_W);
            let (cx, cy) = ((width - 1) as f32 / 2.0, (VIEWPORT_H - 1) as f32 / 2.0);
            let centre: Vec<usize> = (0..first.len())
                .filter(|&index| {
                    let (x, y) = ((index % width) as f32, (index / width) as f32);
                    (x - cx).hypot((y - cy) * 2.0) / cx.hypot(cy * 2.0) < 0.2
                })
                .filter(|&index| first[index] != second[index])
                .collect();
            assert!(
                !centre.is_empty(),
                "the two sessions must differ at the centre"
            );
            for index in centre {
                assert_eq!(
                    midway[index], first[index],
                    "centre cell {index} shows the session switched back to"
                );
            }
            assert_ne!(midway, first, "the portal is still opening midway");
        });
    }

    /// Switching straight back mid-reveal settles on the reveal's own time for every style: the
    /// session left behind does not stay on top while its retained layer exits.
    #[test]
    fn a_switch_back_mid_reveal_settles_on_its_own_reveal() {
        for style in [
            anim::SessionAnimationStyle::Off,
            anim::SessionAnimationStyle::Fade,
            anim::SessionAnimationStyle::Wave,
        ] {
            in_stack(move || {
                let mut backend = two_panes(1);
                backend.state_mut().config.animations.session = style;
                backend.render();
                backend.advance(Duration::from_secs(1));
                let first = symbols(&backend);
                let first_epoch = backend.state().runtime_epoch;
                let switch = |backend: &mut TestBackend<AppRoot>, attachment, epoch| {
                    let state = backend.state_mut();
                    let previous = std::mem::replace(&mut state.attachment, attachment);
                    state.runtime_epoch = epoch;
                    state.current_mut().epoch = epoch;
                    state.session_view_revision += 1;
                    backend.render();
                    previous
                };
                let first_attachment = switch(&mut backend, crate::state::Attachment::new(), 99);
                backend.advance(Duration::from_millis(60));
                switch(&mut backend, first_attachment, first_epoch);
                if let Some(reveal) =
                    anim::session_reveal_transition(backend.state().config.animations)
                {
                    backend.advance(reveal.duration + Duration::from_millis(80));
                }
                assert_eq!(symbols(&backend), first, "{style:?} settles on the session");
            });
        }
    }

    /// The real layer stack under a fade switch: the outgoing session is held beneath the incoming
    /// one, which crossfades in over it. Early on, the old session's text still shows wherever the
    /// two differ, rather than cutting straight to the new one.
    #[test]
    fn a_fade_switch_crossfades_from_the_old_session() {
        in_stack(|| {
            let mut old = two_panes(1);
            old.state_mut().config.animations.session = anim::SessionAnimationStyle::Fade;
            old.render();
            let before = symbols(&old);

            // Another session takes the foreground: a different attachment under a new id.
            {
                let state = old.state_mut();
                state.attachment = crate::state::Attachment::new();
                state.runtime_epoch = 99;
                state.current_mut().epoch = 99;
                state.session_view_revision += 1;
            }
            old.render();
            let duration = anim::session_reveal_transition(old.state().config.animations)
                .expect("fade enabled")
                .duration;
            old.advance(duration / 5);
            let early = symbols(&old);
            old.advance(duration + Duration::from_secs(1));
            let after = symbols(&old);

            let old_text: Vec<usize> = (0..before.len())
                .filter(|&index| before[index] != after[index] && before[index] != " ")
                .collect();
            assert!(!old_text.is_empty(), "the two sessions must differ");
            for index in old_text {
                assert_eq!(
                    early[index], before[index],
                    "cell {index} still shows the old session early in the fade"
                );
            }
        });
    }

    #[test]
    fn a_disabled_session_reveal_snaps() {
        in_stack(|| {
            let mut backend = backend();
            let settled = backgrounds(&backend);
            backend.state_mut().config.animations.session = anim::SessionAnimationStyle::Off;
            backend.state_mut().session_view_revision += 1;
            backend.render();
            assert_eq!(backgrounds(&backend), settled);

            backend.state_mut().config.animations.session = anim::SessionAnimationStyle::Fade;
            backend.state_mut().config.animations.enabled = false;
            backend.state_mut().session_view_revision += 1;
            backend.render();
            assert_eq!(backgrounds(&backend), settled);
        });
    }

    #[test]
    fn disabling_an_in_flight_session_fade_settles_immediately() {
        in_stack(|| {
            let mut backend = backend();
            backend.state_mut().config.animations.session = anim::SessionAnimationStyle::Fade;
            backend.render();
            let settled = backgrounds(&backend);
            backend.state_mut().session_view_revision += 1;
            backend.render();
            for _ in 0..5 {
                backend.advance_frame(Duration::from_millis(10));
            }
            assert_ne!(backgrounds(&backend), settled);
            backend.state_mut().config.animations.enabled = false;
            backend.render();
            assert_eq!(backgrounds(&backend), settled);
        });
    }

    fn fade(current: f32, target: f32, stage: anim::FadeStage) -> super::Fade {
        super::Fade {
            current,
            target,
            transition: anim::geometry_transition(Duration::from_millis(200)),
            stage,
        }
    }

    #[test]
    fn fade_stages_restart_then_hand_over_once() {
        use anim::FadeStage::{Handoff, Restart, Running};
        assert_eq!(anim::FadeStage::next(true, Running), Restart);
        assert_eq!(anim::FadeStage::next(true, Restart), Restart);
        assert_eq!(anim::FadeStage::next(false, Restart), Handoff);
        assert_eq!(anim::FadeStage::next(false, Handoff), Running);
        assert_eq!(anim::FadeStage::next(false, Running), Running);
    }

    #[test]
    fn a_dim_hands_its_final_opacity_to_the_layer_once() {
        use anim::FadeStage::{Handoff, Running};
        let backdrop = Color::Black;
        let opening = super::layer_fade(fade(1.0, 0.5, Handoff), backdrop, None);
        assert_eq!(
            opening.opacity, 0.5,
            "images under the layer dim once, to where the fade ends"
        );
        assert_eq!(opening.transition.duration, Duration::from_millis(200));

        let midway = super::layer_fade(fade(0.75, 0.5, Running), backdrop, None);
        assert_eq!(midway.opacity, 0.5);
        assert!(
            midway.transition.duration.is_zero(),
            "later frames snap, so a resize does not animate the layer's height"
        );
    }

    /// Agent conversations takes the dim off the session layer and paints its own. That swap is
    /// one frame, so a cell behind Settings must stay at the dim it already had.
    #[test]
    fn opening_agent_conversations_from_settings_holds_the_backdrop() {
        in_stack(|| {
            let mut backend = backend();
            let sample = |backend: &TestBackend<AppRoot>| backend.capture_frame().cell(2, 0).bg;
            let lit = sample(&backend);
            backend
                .dispatch(crate::Msg::RunAction(crate::input::Action::OpenSettings))
                .unwrap();
            backend.advance(Duration::from_secs(1));
            assert!(backend.state().show_settings);
            let dimmed = sample(&backend);
            let depth = (lit.luminance() - dimmed.luminance()).abs();
            assert!(
                depth > 0.02,
                "settings should dim the workbar, lit={lit:?} dimmed={dimmed:?}"
            );

            backend
                .dispatch(crate::Msg::RunAction(
                    crate::input::Action::OpenAgentConversations,
                ))
                .unwrap();
            assert!(backend.state().agent_conversations.is_some());
            assert!(!backend.state().show_settings);
            let handed = sample(&backend);
            let jump = (handed.luminance() - dimmed.luminance()).abs();
            assert!(
                jump / depth < 0.2,
                "the backdrop jumped on open: lit={lit:?} settings={dimmed:?} handed={handed:?}"
            );

            let duration = anim::scratch_transition_duration(
                backend.state().config.animations.geometry_duration,
            );
            backend.advance(duration / 2);
            let midway = sample(&backend);
            let drift = (midway.luminance() - dimmed.luminance()).abs();
            assert!(
                drift / depth < 0.2,
                "the backdrop drifted while the old dim eased out: settings={dimmed:?} midway={midway:?}"
            );
        });
    }

    #[test]
    fn a_restarted_fade_snaps_to_its_start_then_hands_over_its_end() {
        use anim::FadeStage::{Handoff, Restart};
        let backdrop = Color::Black;
        let restart = super::LayerFade::new(fade(0.8, 1.0, Restart), backdrop);
        assert_eq!(
            restart.opacity, 0.8,
            "the layer snaps to where the fade begins"
        );
        assert!(restart.transition.duration.is_zero());

        let handoff = super::LayerFade::new(fade(0.8, 1.0, Handoff), backdrop);
        assert_eq!(handoff.opacity, 1.0);
        assert_eq!(handoff.transition.duration, Duration::from_millis(200));
    }

    #[test]
    fn a_flash_hands_over_its_fade_unless_the_layer_is_dimmed() {
        use anim::FadeStage::{Handoff, Restart, Running};
        let backdrop = Color::Black;
        let rest = super::Fade::settled();
        let flash = |stage| Some((Color::Red, super::Fade::flash(0.25, stage)));

        let restart = super::layer_fade(rest, backdrop, flash(Restart));
        assert_eq!((restart.opacity, restart.color), (0.75, Color::Red));
        assert!(restart.transition.duration.is_zero());

        let handoff = super::layer_fade(rest, backdrop, flash(Handoff));
        assert_eq!((handoff.opacity, handoff.color), (1.0, Color::Red));
        assert_eq!(handoff.transition.duration, anim::SCREENSHOT_FLASH);

        let dimmed = super::layer_fade(fade(0.5, 0.5, Running), backdrop, flash(Restart));
        assert_eq!(
            (dimmed.opacity, dimmed.color),
            (0.5, backdrop),
            "a dimmed layer keeps its dim"
        );
    }

    /// Switching sessions from the picker is two beats: its backdrop undims on its own short
    /// transition while the session it opened resolves in on the longer reveal. With no reveal,
    /// once the backdrop's time has passed the switch looks exactly like one made with nothing
    /// open; a fade is still crossfading then.
    #[test]
    fn a_switch_from_the_picker_undims_before_the_session_resolves_in() {
        in_stack(|| {
            let switch = |from_picker: bool, style: anim::SessionAnimationStyle| {
                let mut backend = backend();
                backend.state_mut().config.animations.session = style;
                let rest = backgrounds(&backend);
                if from_picker {
                    backend.state_mut().show_palette = true;
                    // `advance` draws only at its end; the dim needs its first frame to start.
                    backend.render();
                    backend.advance(Duration::from_secs(1));
                    assert!(backend.state().has_modal_overlay());
                    assert_ne!(
                        backgrounds(&backend),
                        rest,
                        "the palette dims the workspace"
                    );
                    backend.state_mut().show_palette = false;
                }
                let state = backend.state_mut();
                state.runtime_epoch += 1;
                state.session_view_revision += 1;
                backend.render();
                // TestBackend does not execute Command::after. Deliver the one scheduled
                // mount handoff explicitly; subsequent opacity frames require no app messages.
                backend.advance_frame(Duration::from_millis(9));
                backend.dispatch(crate::Msg::RefreshPaintLayers).unwrap();
                let animations = backend.state().config.animations;
                let backdrop = anim::scratch_transition_duration(animations.geometry_duration);
                backend.advance(backdrop + Duration::from_millis(40));
                if let Some(reveal) = anim::session_reveal_transition(animations) {
                    assert!(backdrop + Duration::from_millis(40) < reveal.duration);
                }
                (rest, backgrounds(&backend))
            };
            let (settled, from_picker) = switch(true, anim::SessionAnimationStyle::Off);
            assert_eq!(
                from_picker, settled,
                "the picker's backdrop has undimmed on its own"
            );
            let (settled, fading) = switch(false, anim::SessionAnimationStyle::Fade);
            assert_ne!(fading, settled, "the session is still resolving in");
        });
    }

    /// Screen switches always skip the trail. Within a workspace the selected mode decides.
    #[test]
    fn cursor_trail_skips_screen_switches_and_optional_focus_changes() {
        use crate::Msg;
        use crate::input::Action;
        use crate::layout::anim::CursorTrailMode;
        use crate::layout::model::Direction;
        use crate::layout::tiling::append_tiled_window;
        use crate::state::Pane;
        use tui_lipan::FloatRect;

        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                state.config.animations.enabled = true;
                state.config.animations.cursor_trail.mode = CursorTrailMode::Jump;
                let first = &mut state.current_mut().workspaces[0].panes[0];
                first.opening = false;
                first.terminal_active = true;
                for (workspace, id) in [(0, 2), (1, 3)] {
                    let mut pane = Pane::new(id, 100, FloatRect::default());
                    pane.opening = false;
                    pane.terminal_active = true;
                    let workspace = &mut state.current_mut().workspaces[workspace];
                    workspace.panes.push(pane);
                    append_tiled_window(workspace, id);
                }
            }
            backend.render();
            assert!(backend.focus_key(&crate::view::pane_terminal_key(1).into()));
            backend.pump().unwrap();
            backend.take_cursor_trail_skip();

            let before = backend.state().current().focused_pane;
            backend
                .dispatch(Msg::RunAction(Action::Focus(Direction::Right)))
                .expect("focus");
            backend.render();
            backend.pump().unwrap();
            assert_ne!(
                backend.state().current().focused_pane,
                before,
                "focus moved"
            );
            assert!(
                !backend.take_cursor_trail_skip(),
                "All jumps keeps the trail between panes"
            );

            backend.state_mut().config.animations.cursor_trail.mode = CursorTrailMode::JumpsOnly;
            backend
                .dispatch(Msg::RunAction(Action::Focus(Direction::Left)))
                .expect("focus back");
            backend.render();
            backend.pump().unwrap();
            assert_eq!(backend.state().current().focused_pane, before);
            assert!(
                backend.take_cursor_trail_skip(),
                "Jumps only skips the focus move"
            );
            backend.render();
            assert!(!backend.take_cursor_trail_skip(), "later moves may trail");

            backend
                .dispatch(Msg::RunAction(Action::RenamePane))
                .unwrap();
            assert!(backend.take_cursor_trail_skip(), "entering a prompt");
            backend.dispatch(Msg::CloseRenamePane).unwrap();
            assert!(backend.take_cursor_trail_skip(), "returning to the pane");

            backend.state_mut().config.animations.cursor_trail.mode = CursorTrailMode::Jump;
            backend
                .dispatch(Msg::RunAction(Action::SwitchWorkspace(1)))
                .expect("switch workspace");
            backend.render();
            assert!(
                backend.take_cursor_trail_skip(),
                "a workspace switch skips the trail"
            );
            backend.render();
            assert!(
                !backend.take_cursor_trail_skip(),
                "the frames after the switch ask for nothing"
            );

            backend.state_mut().runtime_epoch += 1;
            backend
                .dispatch(crate::Msg::RefreshPaintLayers)
                .expect("refresh");
            assert!(
                backend.take_cursor_trail_skip(),
                "a session switch skips the trail"
            );
        });
    }
}
