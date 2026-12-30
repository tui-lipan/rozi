//! Pane-specific ballistic fragments. The framework owns timing, prepared effects and compositing;
//! this module supplies the art direction and the particle trajectories.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::layout::anim::PanePaintMotion;
use tui_lipan::CellMask;
use tui_lipan::prelude::*;
use tui_lipan::{
    CellEffect, EffectCell, EffectContext, EffectPrepareContext, FloatRect, PreparedCellEffect,
    TerminalColor,
};

const PAD_X: i16 = 22;
const PAD_Y: i16 = 18;

#[allow(clippy::too_many_arguments)]
pub(crate) fn particle_pane(
    child: Element,
    rect: FloatRect,
    motion: PanePaintMotion,
    closing: bool,
    seed: u64,
    key: Key,
    theme: &Theme,
    fill_viewport: bool,
    handoff: Option<PaneHandoff>,
) -> (FloatRect, Element) {
    // Keep this wrapper mounted at rest as well: changing terminal ancestry on the final frame
    // would lose focus and force a terminal remount. Only the effect itself comes and goes.
    // Keep the same ancestry without a padded hit/paint region while the effect is idle.
    let (pad_x, pad_y) = if matches!(motion, PanePaintMotion::Fixed(1.0)) {
        (0, 0)
    } else {
        (PAD_X, PAD_Y)
    };
    // Work in whole cells: the pane lands on `rect.to_rect()`, so the wrapper must be sized from
    // that same rounding. Mixing it with the float rect clipped a column (or row) off a pane whose
    // fractional origin sat past the left (or top) canvas edge.
    let pane = rect.to_rect();
    let left = pane.x.saturating_sub(pad_x);
    let top = pane.y.saturating_sub(pad_y);
    // The native wrapper uses unsigned padding inside the pane. Keep its origin signed
    // so the workspace clips it from the outside and the pane can still receive input.
    let (left, top) = if fill_viewport {
        (left, top)
    } else {
        (left.max(0), top.max(0))
    };
    let inner = Rect {
        x: pane.x - left,
        y: pane.y - top,
        w: pane.w,
        h: pane.h,
    };
    let body: Element = if fill_viewport {
        // Keep the padding for effects while letting the pane fill the held motion allocation.
        Frame::new()
            .border(false)
            .padding(Padding {
                left: inner.x as u16,
                top: inner.y as u16,
                right: pad_x as u16,
                bottom: pad_y as u16,
            })
            .child(child)
            .into()
    } else {
        Canvas::new()
            .passthrough(true)
            .child_at(inner, child)
            .into()
    };
    let mut scope = EffectScope::new().child(body);
    if !matches!(motion, PanePaintMotion::Fixed(1.0)) {
        scope = scope.custom_effect(ParticleEffect::new(
            inner,
            motion,
            closing,
            seed,
            theme.border_active,
        ));
    }
    if let Some(handoff) = handoff {
        let color = match handoff.direction {
            crate::state::HandoffDirection::Send => theme.border_active,
            crate::state::HandoffDirection::Receive => {
                crate::ops::theme::handoff_receive_color(theme)
            }
        };
        scope = scope.effect(handoff_ripple(inner, handoff, color));
    }
    let outer = FloatRect {
        x: f32::from(left),
        y: f32::from(top),
        w: f32::from(inner.x) + f32::from(pane.w) + f32::from(pad_x),
        h: f32::from(inner.y) + f32::from(pane.h) + f32::from(pad_y),
    };
    (outer, Element::from(scope).key(key))
}

/// A handoff ripple to run around a pane.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PaneHandoff {
    /// The effect tick the ripple starts on.
    pub(crate) start_tick: u64,
    pub(crate) direction: crate::state::HandoffDirection,
    /// Whether the pane's title sits on its own row above the frame: the ripple keeps to the frame
    /// and leaves that row alone.
    pub(crate) title_row: bool,
}

/// How long a handoff ripple runs, in effect ticks of 16 ms.
pub(crate) const HANDOFF_RIPPLE_TICKS: u32 = 54;

/// How long after its sender's ripple a receiver's starts, in effect ticks of 16 ms. The message is
/// already in the receiving pane by then, so the two overlap: the light still reads as passing from
/// one pane to the other without trailing far behind the text it stands for.
pub(crate) const HANDOFF_STAGGER_TICKS: u32 = 14;

/// Light running along `pane`'s border, anchored below the request marks in its top right. A pane
/// that sent a request or an answer lets it run outward from the marks; the pane that received it
/// gathers it inward into them, at full strength and in a color of its own, starting shortly after
/// the sender's, so the light reads as passing from one pane to the other.
fn handoff_ripple(pane: Rect, handoff: PaneHandoff, color: Color) -> VisualEffect {
    use crate::state::HandoffDirection;
    let PaneHandoff {
        start_tick,
        direction,
        title_row,
    } = handoff;
    // The frame: below a separate title row, the whole pane otherwise.
    let pane = if title_row && pane.h > 1 {
        Rect {
            y: pane.y + 1,
            h: pane.h - 1,
            ..pane
        }
    } else {
        pane
    };
    let (w, h) = (f32::from(pane.w), f32::from(pane.h));
    let reach = w.hypot(h) + 2.0;
    let (radius, strength) = match direction {
        HandoffDirection::Receive => (
            RippleRadius::collapse(reach, HANDOFF_RIPPLE_TICKS, start_tick),
            1.0,
        ),
        HandoffDirection::Send => (
            RippleRadius::once(reach * 0.75, HANDOFF_RIPPLE_TICKS, start_tick),
            0.7,
        ),
    };
    let ripple = VisualEffect::Ripple {
        origin: EffectOrigin::cell(f32::from(pane.x) + (w - 4.0).max(0.0), f32::from(pane.y)),
        radius,
        // A wide ring crosses the one-cell border as a streak of light rather than a dot.
        ring_width: 8.0,
        tint: color,
        strength,
    };
    VisualEffect::Clipped {
        bounds: Some(pane),
        mask: Some(Arc::new(border_mask(pane))),
        inner: Box::new(ripple),
    }
}

/// The cells of `pane`'s border, in the scope's coordinates.
fn border_mask(pane: Rect) -> CellMask {
    let (w, h) = (usize::from(pane.w), usize::from(pane.h));
    let mut bits = vec![0u64; (w * h).div_ceil(64)];
    for y in 0..h {
        for x in 0..w {
            if y == 0 || y + 1 == h || x == 0 || x + 1 == w {
                let index = y * w + x;
                bits[index / 64] |= 1 << (index % 64);
            }
        }
    }
    CellMask {
        origin: (pane.x.max(0) as u16, pane.y.max(0) as u16),
        w: pane.w,
        h: pane.h,
        bits: bits.into(),
    }
}

#[derive(Debug)]
struct ParticleEffect {
    inner: Rect,
    motion: PanePaintMotion,
    closing: bool,
    color: Color,
    fragments: Box<[ParticleSource]>,
    finished: AtomicBool,
}

#[derive(Clone, Copy, Debug)]
struct ParticleSource {
    fragment: Fragment,
    start: f32,
    arrival: f32,
    life: f32,
    twinkle: f32,
    emits: bool,
}

impl ParticleEffect {
    fn source_intact(&self, source: &ParticleSource, progress: f32) -> bool {
        if self.closing {
            (1.0 - progress) * (4.0 / 3.0) <= source.fragment.delay
        } else {
            progress >= source.arrival
        }
    }

    fn new(inner: Rect, motion: PanePaintMotion, closing: bool, seed: u64, color: Color) -> Self {
        let fragments = (0..i32::from(inner.h))
            .flat_map(|y| {
                (0..i32::from(inner.w)).map(move |x| {
                    let fragment = Fragment::new(x, y, inner.w, inner.h, seed);
                    let spark_hash = hash(x, y, seed ^ 0x5a17);
                    ParticleSource {
                        fragment,
                        start: unit(fragment.hash, 0) * 0.15,
                        arrival: 0.38 + unit(fragment.hash, 10) * 0.56,
                        life: 0.48 + unit(spark_hash, 0).powf(1.8) * 0.80,
                        twinkle: unit(spark_hash, 20) * 6.0,
                        emits: spark_hash.is_multiple_of(5),
                    }
                })
            })
            .collect();
        Self {
            inner,
            motion,
            closing,
            color,
            fragments,
            finished: AtomicBool::new(false),
        }
    }
}

/// A spatial hash gives every fragment its own repeatable trajectory without random state or
/// frame-rate dependence. Neighbouring 3x2 patches depart together, like small pieces of a pane.
fn hash(x: i32, y: i32, seed: u64) -> u64 {
    let mut n = seed
        ^ (x as u64).wrapping_mul(0x9e3779b97f4a7c15)
        ^ (y as u64).wrapping_mul(0xbf58476d1ce4e5b9);
    n = (n ^ (n >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    n = (n ^ (n >> 27)).wrapping_mul(0x94d049bb133111eb);
    n ^ (n >> 31)
}
fn unit(n: u64, shift: u32) -> f32 {
    ((n >> shift) & 1023) as f32 / 1023.0
}

#[derive(Clone, Copy, Debug)]
struct Fragment {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    delay: f32,
    hash: u64,
}
impl Fragment {
    fn new(x: i32, y: i32, width: u16, height: u16, seed: u64) -> Self {
        let n = hash(x / 3, y / 2, seed);
        let dx = (x as f32 - f32::from(width) * 0.5) * 0.5;
        let dy = y as f32 - f32::from(height) * 0.5;
        let distance = dx.hypot(dy).max(1.0);
        let radius = (distance
            / (f32::from(width) * 0.25)
                .hypot(f32::from(height) * 0.5)
                .max(1.0))
        .min(1.0);
        let speed = 3.0 + unit(n, 10) * 5.0;
        Self {
            x: x as f32,
            y: y as f32,
            vx: dx / distance * speed * 2.0 + (unit(n, 20) - 0.5) * 4.0,
            vy: dy / distance * speed * 0.45 - 5.0 - unit(n, 30) * 3.0,
            delay: radius * 0.20 + unit(n, 0) * 0.10,
            hash: n,
        }
    }
    fn age(self, dispersion: f32) -> f32 {
        ((dispersion - self.delay) / (1.0 - self.delay)).max(0.0)
    }
    fn assembly_position(self, age: f32) -> (f32, f32) {
        let distance = (1.0 - age).powi(3);
        let dx = (unit(self.hash, 20) - 0.5) * 14.0;
        let dy = (unit(self.hash, 30) - 0.5) * 6.0;
        // A slight sideways curl guides each mote into place, with zero velocity at arrival.
        let curl = (age * std::f32::consts::PI).sin() * distance;
        (
            self.x + dx * distance + dy * curl,
            self.y + dy * distance - dx * 0.12 * curl,
        )
    }

    fn position(self, age: f32) -> (f32, f32) {
        // Terminal columns are approximately half as wide as rows are tall. Horizontal velocity
        // is doubled above, so the burst is circular in pixels rather than flattened in cells.
        (
            self.x + self.vx * age,
            self.y + self.vy * age + 13.0 * age * age,
        )
    }
}

#[derive(Clone, Copy, Debug)]
enum SparkGlyph {
    Dot,
    Ember,
    Chip,
    Burst,
}
impl SparkGlyph {
    fn symbol(self) -> &'static str {
        match self {
            Self::Dot => "·",
            Self::Ember => "•",
            Self::Chip => "▪",
            Self::Burst => "⠶",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Spark {
    glyph: SparkGlyph,
    alpha: f32,
    heat: f32,
}
#[derive(Debug)]
struct ParticleFrame {
    bounds: Rect,
    inner: Rect,
    intact: Vec<bool>,
    sparks: Vec<Option<Spark>>,
    color: TerminalColor,
}
impl CellEffect for ParticleEffect {
    fn apply(&self, _: &mut EffectCell, _: &EffectContext) {}
    fn image_mask(&self, ctx: &EffectPrepareContext) -> Option<tui_lipan::CellMask> {
        let (progress, _) = self.motion.sample(ctx.elapsed);
        if progress >= 1.0 {
            return None;
        }
        let width = usize::from(ctx.bounds.w);
        let mut bits = vec![0u64; (width * usize::from(ctx.bounds.h)).div_ceil(64)];
        for (index, source) in self.fragments.iter().enumerate() {
            if !self.source_intact(source, progress) {
                continue;
            }
            let x = index % usize::from(self.inner.w) + self.inner.x.max(0) as usize;
            let y = index / usize::from(self.inner.w) + self.inner.y.max(0) as usize;
            if x < width && y < usize::from(ctx.bounds.h) {
                let bit = y * width + x;
                bits[bit / 64] |= 1 << (bit % 64);
            }
        }
        Some(tui_lipan::CellMask {
            origin: (0, 0),
            w: ctx.bounds.w,
            h: ctx.bounds.h,
            bits: bits.into(),
        })
    }
    fn uses_backdrop(&self) -> bool {
        self.closing || !self.finished.load(Ordering::Relaxed)
    }
    fn is_animated(&self) -> bool {
        matches!(self.motion, PanePaintMotion::Timed { .. })
            && !self.finished.load(Ordering::Relaxed)
    }
    fn animation_interval(&self) -> Duration {
        match self.motion {
            PanePaintMotion::Timed { interval, .. } => interval,
            PanePaintMotion::Fixed(_) => Duration::from_nanos(33_333_333),
        }
    }
    fn prepare(&self, ctx: &EffectPrepareContext) -> Option<Box<dyn PreparedCellEffect>> {
        let (progress, finished) = self.motion.sample(ctx.elapsed);
        self.finished.store(
            finished && (self.closing || progress >= 1.0),
            Ordering::Relaxed,
        );
        // Settled opens need neither scratch buffers nor backdrop copies. The persistent wrapper
        // and terminal subtree stay mounted, but the custom effect becomes a no-op.
        if progress >= 1.0 {
            return None;
        }
        let width = usize::from(ctx.bounds.w);
        let mut frame = ParticleFrame {
            bounds: ctx.bounds,
            inner: self.inner,
            intact: vec![false; usize::from(self.inner.w) * usize::from(self.inner.h)],
            sparks: vec![None; width * usize::from(ctx.bounds.h)],
            color: super::pane_reveal::terminal_color(self.color).unwrap_or(TerminalColor::Cyan),
        };
        let flight = (1.0 - progress) * (4.0 / 3.0);
        for (index, source) in self.fragments.iter().enumerate() {
            let fragment = source.fragment;
            let intact = self.source_intact(source, progress);
            frame.intact[index] = intact;
            if intact || !source.emits {
                continue;
            }
            let (age, life) = if self.closing {
                (fragment.age(flight), source.life)
            } else {
                (
                    ((progress - source.start) / (source.arrival - source.start)).clamp(0.0, 1.0),
                    1.0,
                )
            };
            if age <= 0.0 || age >= life {
                continue;
            }
            let remaining = (1.0 - age / life).clamp(0.0, 1.0);
            // A faint twinkle as embers cool. Its phase follows elapsed motion, never
            // the frame counter, so captures and delayed frames follow the same path.
            let twinkle = if self.closing {
                1.0 - (1.0 - remaining) * 0.22 * (age * 46.0 + source.twinkle).sin().abs()
            } else {
                (age * 9.0).min(1.0)
            };
            let alpha = remaining.powf(if self.closing { 0.7 } else { 0.3 }) * twinkle;
            let glyph = if remaining < 0.28 {
                SparkGlyph::Dot
            } else if remaining < 0.60 {
                SparkGlyph::Ember
            } else if fragment.hash & 1 == 0 {
                SparkGlyph::Chip
            } else {
                SparkGlyph::Burst
            };
            // Short dim trails make the initial impulse legible; they shorten near arrival.
            for trail in (0..=2).rev() {
                let sample = (age - trail as f32 * 0.035).max(0.0);
                let (px, py) = if self.closing {
                    fragment.position(sample)
                } else {
                    fragment.assembly_position(sample)
                };
                let col = px.round() as i32 + i32::from(self.inner.x);
                let row = py.round() as i32 + i32::from(self.inner.y);
                if col < 0
                    || row < 0
                    || col >= i32::from(ctx.bounds.w)
                    || row >= i32::from(ctx.bounds.h)
                {
                    continue;
                }
                let trail_alpha = alpha
                    * if trail == 0 {
                        0.95
                    } else {
                        0.24 / trail as f32
                    };
                let glyph = if trail > 0 { SparkGlyph::Dot } else { glyph };
                let index = row as usize * width + col as usize;
                if frame.sparks[index].is_none_or(|old| old.alpha < trail_alpha) {
                    frame.sparks[index] = Some(Spark {
                        glyph,
                        alpha: trail_alpha,
                        heat: if trail == 0 { remaining * 0.3 } else { 0.0 },
                    });
                }
            }
        }
        Some(Box::new(frame))
    }
}
impl PreparedCellEffect for ParticleFrame {
    fn apply(&self, _: &mut EffectCell, _: &EffectContext) {}
    fn apply_with_backdrop(
        &self,
        cell: &mut EffectCell,
        backdrop: &EffectCell,
        ctx: &EffectContext,
    ) {
        let x = i32::from(ctx.x) - i32::from(self.bounds.x);
        let y = i32::from(ctx.y) - i32::from(self.bounds.y);
        let ix = x - i32::from(self.inner.x);
        let iy = y - i32::from(self.inner.y);
        let intact = ix >= 0
            && iy >= 0
            && ix < i32::from(self.inner.w)
            && iy < i32::from(self.inner.h)
            && self.intact[iy as usize * usize::from(self.inner.w) + ix as usize];
        if intact {
            return;
        }
        *cell = backdrop.clone();
        if x < 0 || y < 0 || x >= i32::from(self.bounds.w) || y >= i32::from(self.bounds.h) {
            return;
        }
        if let Some(spark) = self.sparks[y as usize * usize::from(self.bounds.w) + x as usize] {
            cell.set_symbol(spark.glyph.symbol());
            cell.set_modifiers(Default::default());
            cell.set_fg(match (self.color, backdrop.bg()) {
                (TerminalColor::Rgb(r, g, b), TerminalColor::Rgb(br, bg, bb)) => {
                    let mix = |a: u8, b: u8| {
                        let hot = f32::from(a) + (255.0 - f32::from(a)) * spark.heat;
                        (f32::from(b) + (hot - f32::from(b)) * spark.alpha) as u8
                    };
                    TerminalColor::Rgb(mix(r, br), mix(g, bg), mix(b, bb))
                }
                _ => self.color,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picture_fragments_follow_the_same_mask_as_the_particle_cells() {
        let bounds = Rect {
            x: 0,
            y: 0,
            w: 60,
            h: 35,
        };
        let inner = Rect {
            x: 14,
            y: 7,
            w: 20,
            h: 10,
        };
        for closing in [false, true] {
            for progress in [1.0, 0.95, 0.85, 0.5, 0.0] {
                let effect = ParticleEffect::new(
                    inner,
                    PanePaintMotion::Fixed(progress),
                    closing,
                    4,
                    Color::Cyan,
                );
                let ctx = EffectPrepareContext::new(bounds);
                let mask = effect.image_mask(&ctx);
                let prepared = effect.prepare(&ctx);
                for y in 0..inner.h {
                    for x in 0..inner.w {
                        let (x, y) = (inner.x + x as i16, inner.y + y as i16);
                        let mut cell = EffectCell::new("A");
                        let backdrop = EffectCell::new("x");
                        if let Some(prepared) = &prepared {
                            prepared.apply_with_backdrop(
                                &mut cell,
                                &backdrop,
                                &EffectContext::new(x, y, bounds),
                            );
                        }
                        assert_eq!(
                            mask.as_ref().is_none_or(|mask| mask.test_scope_local(x, y)),
                            cell.symbol() == "A",
                            "image and text must leave together: closing={closing}, progress={progress}, cell={x},{y}"
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn gravity_turns_an_upward_burst_downward() {
        let fragment = Fragment::new(20, 10, 40, 20, 7);
        let (_, initial) = fragment.position(0.1);
        let (_, apex) = fragment.position(-fragment.vy / 26.0);
        let (_, final_y) = fragment.position(0.9);
        assert!(initial < fragment.y);
        assert!(apex < initial);
        assert!(final_y > apex);
    }
    #[test]
    fn endpoints_restore_backdrop_and_leave_settled_content_intact() {
        let bounds = Rect {
            x: 0,
            y: 0,
            w: 50,
            h: 25,
        };
        let mut effect = ParticleEffect::new(
            Rect {
                x: 14,
                y: 7,
                w: 20,
                h: 10,
            },
            PanePaintMotion::Fixed(0.0),
            true,
            4,
            Color::Cyan,
        );
        let backdrop = EffectCell::new("x");
        for progress in [0.0, 1.0] {
            effect.motion = PanePaintMotion::Fixed(progress);
            let frame = effect.prepare(&EffectPrepareContext::new(bounds));
            for (x, y) in [(18, 10), (0, 0)] {
                let mut cell = EffectCell::new("A");
                if let Some(frame) = &frame {
                    frame.apply_with_backdrop(
                        &mut cell,
                        &backdrop,
                        &EffectContext::new(x, y, bounds),
                    );
                } else if x == 0 {
                    cell = backdrop.clone(); // Canvas padding is never painted by the child.
                }
                assert_eq!(
                    cell.symbol(),
                    if progress == 1.0 && x == 18 { "A" } else { "x" }
                );
            }
        }
    }
    #[test]
    fn assembly_eases_into_its_home_instead_of_reversing_gravity() {
        let fragment = Fragment::new(20, 10, 40, 20, 7);
        let distance = |age| {
            let (x, y) = fragment.assembly_position(age);
            (x - fragment.x).hypot(y - fragment.y)
        };
        assert!(distance(0.5) < distance(0.0) * 0.3);
        assert!(distance(0.9) < distance(0.5) * 0.02);
        assert_eq!(fragment.assembly_position(1.0), (fragment.x, fragment.y));
    }

    #[test]
    fn sparks_die_individually_and_a_small_tail_survives() {
        let bounds = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 80,
        };
        let mut effect = ParticleEffect::new(
            Rect {
                x: 30,
                y: 25,
                w: 40,
                h: 20,
            },
            PanePaintMotion::Fixed(0.6),
            true,
            4,
            Color::Cyan,
        );
        let mut counts = Vec::new();
        for progress in [0.6, 0.3, 0.1, 0.0] {
            effect.motion = PanePaintMotion::Fixed(progress);
            let frame = effect.prepare(&EffectPrepareContext::new(bounds)).unwrap();
            let mut count = 0;
            for y in 0..bounds.h {
                for x in 0..bounds.w {
                    let mut cell = EffectCell::new(" ");
                    frame.apply_with_backdrop(
                        &mut cell,
                        &EffectCell::new(" "),
                        &EffectContext::new(x as i16, y as i16, bounds),
                    );
                    count += usize::from(cell.symbol() != " ");
                }
            }
            counts.push(count);
        }
        assert!(counts[0] > counts[1] && counts[1] > counts[2], "{counts:?}");
        assert!(counts[2] > 0, "a few embers should linger");
        assert_eq!(counts[3], 0, "the last frame must restore the backdrop");
    }

    struct ParticlePaintProbe {
        views: std::rc::Rc<std::cell::Cell<usize>>,
        closing: bool,
    }
    impl Component for ParticlePaintProbe {
        type State = ();
        type Properties = ();
        type Message = ();
        fn create_state(&self, _: &()) {}
        fn update(&mut self, _: (), _: &mut Context<Self>) -> Update {
            Update::none()
        }
        fn view(&self, ctx: &Context<Self>) -> Element {
            self.views.set(self.views.get() + 1);
            let (rect, element) = particle_pane(
                Text::new("ASSEMBLED CONTENT").into(),
                FloatRect {
                    x: 10.0,
                    y: 5.0,
                    w: 20.0,
                    h: 10.0,
                },
                PanePaintMotion::Timed {
                    started_at: Duration::ZERO,
                    transition: TransitionConfig {
                        duration: Duration::from_millis(880),
                        easing: Easing::Linear,
                    },
                    closing: self.closing,
                    interval: Duration::from_nanos(33_333_333),
                },
                self.closing,
                4,
                "particles".into(),
                &ctx.theme(),
                false,
                None,
            );
            Canvas::new().child_at(rect.to_rect(), element).into()
        }
    }

    #[test]
    fn wrapper_keeps_the_far_edges_of_a_pane_past_the_canvas_origin() {
        let theme = Theme::default();
        let timed = PanePaintMotion::Timed {
            started_at: Duration::ZERO,
            transition: TransitionConfig {
                duration: Duration::from_millis(880),
                easing: Easing::Linear,
            },
            closing: false,
            interval: Duration::from_nanos(33_333_333),
        };
        for (motion, pad_x, pad_y) in [(PanePaintMotion::Fixed(1.0), 0, 0), (timed, PAD_X, PAD_Y)] {
            for origin in [-2.4, -0.4, 0.4, 3.6] {
                let rect = FloatRect {
                    x: origin,
                    y: origin,
                    w: 24.5,
                    h: 6.5,
                };
                let (outer, _) = particle_pane(
                    Text::new("").into(),
                    rect,
                    motion,
                    false,
                    4,
                    "particles".into(),
                    &theme,
                    false,
                    None,
                );
                let (outer, pane) = (outer.to_rect(), rect.to_rect());
                assert_eq!(
                    outer.x + outer.w as i16,
                    pane.x + pane.w as i16 + pad_x,
                    "right edge at origin {origin}"
                );
                assert_eq!(
                    outer.y + outer.h as i16,
                    pane.y + pane.h as i16 + pad_y,
                    "bottom edge at origin {origin}"
                );
            }
        }
    }

    #[test]
    fn native_pane_past_the_top_and_left_edges_still_paints_its_visible_corner() {
        struct ClippedPane;

        impl Component for ClippedPane {
            type State = ();
            type Properties = ();
            type Message = ();

            fn create_state(&self, _: &()) {}

            fn update(&mut self, _: (), _: &mut Context<Self>) -> Update {
                Update::none()
            }

            fn view(&self, ctx: &Context<Self>) -> Element {
                let (rect, child) = particle_pane(
                    Frame::new().border(true).child(Text::new("")).into(),
                    FloatRect {
                        x: -4.0,
                        y: -2.0,
                        w: 12.0,
                        h: 6.0,
                    },
                    PanePaintMotion::Fixed(1.0),
                    false,
                    4,
                    "partly-outside".into(),
                    &ctx.theme(),
                    true,
                    None,
                );
                Canvas::new().child_at(rect.to_rect(), child).into()
            }
        }

        let mut backend = tui_lipan::TestBackend::new(ClippedPane);
        backend.set_viewport(Rect {
            x: 0,
            y: 0,
            w: 20,
            h: 12,
        });
        backend.render();
        let rows = backend.capture_frame().to_fixed_grid_lines();
        assert_eq!(rows[3].chars().nth(7), Some('┘'), "{rows:?}");
    }

    #[test]
    fn particles_advance_with_paints_without_rebuilding_the_view() {
        for closing in [false, true] {
            let views = std::rc::Rc::new(std::cell::Cell::new(0));
            let mut backend = tui_lipan::TestBackend::new(ParticlePaintProbe {
                views: views.clone(),
                closing,
            });
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 60,
                h: 35,
            });
            backend.render();
            let before = backend.capture_frame().to_fixed_grid_lines();
            let initial_views = views.get();
            for _ in 0..44 {
                backend.advance_frame(Duration::from_millis(10));
            }
            let midway = backend.capture_frame().to_fixed_grid_lines();
            assert_ne!(before, midway, "particles must move on a paint-only frame");
            for _ in 0..44 {
                backend.advance_frame(Duration::from_millis(10));
            }
            let settled = backend.capture_frame().to_fixed_grid_lines();
            assert_eq!(settled.join("\n").contains("ASSEMBLED CONTENT"), !closing);
            for _ in 0..40 {
                backend.advance_frame(Duration::from_millis(10));
            }
            assert_eq!(backend.capture_frame().to_fixed_grid_lines(), settled);
            assert_eq!(
                views.get(),
                initial_views,
                "particle ticks must not call view()"
            );
        }
    }

    #[test]
    fn paint_clock_quantizes_paints_and_stops_at_the_endpoint() {
        let bounds = Rect {
            x: 0,
            y: 0,
            w: 60,
            h: 35,
        };
        let motion = PanePaintMotion::Timed {
            started_at: Duration::from_millis(100),
            transition: TransitionConfig {
                duration: Duration::from_millis(220),
                easing: Easing::Linear,
            },
            closing: false,
            interval: Duration::from_millis(66), // A 15 FPS client remains below 30 FPS.
        };
        assert_eq!(
            motion.sample(Duration::from_millis(170)),
            motion.sample(Duration::from_millis(180))
        );
        assert_eq!(motion.sample(Duration::from_millis(320)), (1.0, true));
        let effect = ParticleEffect::new(
            Rect {
                x: 10,
                y: 5,
                w: 20,
                h: 10,
            },
            motion,
            false,
            4,
            Color::Cyan,
        );
        assert!(effect.is_animated());
        assert!(effect.uses_backdrop());
        assert_eq!(effect.animation_interval(), Duration::from_millis(66));
        assert!(
            effect
                .prepare(
                    &EffectPrepareContext::new(bounds).with_elapsed(Duration::from_millis(320))
                )
                .is_none()
        );
        assert!(!effect.is_animated());
        assert!(!effect.uses_backdrop());
    }

    /// Local timing probe; excludes terminal I/O and application view/layout work.
    #[test]
    #[ignore = "local performance measurement"]
    fn particle_frame_cost() {
        let bounds = Rect {
            x: 0,
            y: 0,
            w: 200,
            h: 60,
        };
        let mut effect = ParticleEffect::new(
            Rect {
                x: 22,
                y: 18,
                w: 156,
                h: 24,
            },
            PanePaintMotion::Fixed(0.5),
            true,
            4,
            Color::Cyan,
        );
        let started = std::time::Instant::now();
        for frame in 0..2000 {
            effect.motion = PanePaintMotion::Fixed(1.0 - (frame % 100) as f32 / 100.0);
            std::hint::black_box(effect.prepare(&EffectPrepareContext::new(bounds)));
        }
        eprintln!(
            "particle prepare: {:?}/frame (200x60 scope)",
            started.elapsed() / 2000
        );
    }
}
