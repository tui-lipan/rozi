<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from "vue";
import { burst, ring } from "./logoEgg";

/**
 * Small rozi marks drifting in the landing page's side margins, on screens
 * wide enough to have margins that hold them clear of the column.
 *
 * Three layers per mark, so no two motions fight over one transform:
 * - the outer span sits in place and plays the click, one of two at random:
 *   it breathes, spins, and dashes off toward its edge, or it swells and
 *   bursts into sparks (`pop`); either way it fades back in later;
 * - the middle span floats, eased by script: a sum of slow waves at unrelated
 *   frequencies, so the path never visibly repeats, plus a spring that shies
 *   away from the pointer as it comes close;
 * - the drawing, and a bright copy over it that fades in as the pointer nears.
 *
 * The push peaks halfway in and fades to nothing on top of the mark, so a
 * mark leans away from an approaching pointer but can still be caught.
 */
type Mark = {
  side: "left" | "right";
  /** Page-height percentage. One that would touch the hero recording or a big background mark is left out (`place`). */
  top: string;
  /** The most it is wide; see .lp-drift-mark, which also fits it to its margin. */
  size: number;
  /** Off the margin's middle, as a share of the margin; only small ones go far. */
  dx: number;
  tilt: number;
  glyph?: boolean;
};
const MARKS: Mark[] = [
  { side: "left", top: "2.5%", size: 64, dx: -0.05, tilt: -12 },
  { side: "right", top: "4%", size: 26, dx: 0.22, tilt: 9, glyph: true },
  { side: "left", top: "6.5%", size: 22, dx: 0.25, tilt: 20 },
  { side: "right", top: "18.5%", size: 120, dx: 0, tilt: 14 },
  { side: "left", top: "23%", size: 34, dx: -0.2, tilt: 6, glyph: true },
  { side: "right", top: "28%", size: 30, dx: -0.22, tilt: -20 },
  { side: "left", top: "34%", size: 140, dx: 0.02, tilt: -8 },
  { side: "right", top: "40%", size: 52, dx: 0.12, tilt: -15 },
  { side: "left", top: "47%", size: 28, dx: 0.24, tilt: 16, glyph: true },
  { side: "right", top: "52%", size: 96, dx: -0.04, tilt: 11 },
  { side: "left", top: "58%", size: 60, dx: -0.1, tilt: 13 },
  { side: "right", top: "64%", size: 24, dx: 0.25, tilt: -9 },
  { side: "left", top: "69%", size: 36, dx: 0.2, tilt: -18 },
  { side: "right", top: "73%", size: 130, dx: 0, tilt: -6 },
  { side: "left", top: "80%", size: 44, dx: -0.15, tilt: -14, glyph: true },
  { side: "right", top: "86%", size: 58, dx: 0.1, tilt: 8 },
  { side: "left", top: "91%", size: 100, dx: 0.02, tilt: 10 },
  { side: "right", top: "96%", size: 32, dx: -0.2, tilt: 18, glyph: true },
  // Smaller ones in between, off the middle the other way.
  { side: "left", top: "19.5%", size: 30, dx: 0.22, tilt: 11, glyph: true },
  { side: "right", top: "23.5%", size: 44, dx: 0.18, tilt: -7 },
  { side: "left", top: "28.5%", size: 48, dx: 0.15, tilt: -16 },
  { side: "right", top: "34%", size: 20, dx: -0.26, tilt: 22 },
  { side: "left", top: "40.5%", size: 26, dx: -0.24, tilt: 8 },
  { side: "right", top: "45.5%", size: 36, dx: -0.18, tilt: 5, glyph: true },
  { side: "left", top: "52.5%", size: 40, dx: 0.2, tilt: -10 },
  { side: "right", top: "57.5%", size: 28, dx: 0.24, tilt: -17 },
  { side: "left", top: "63.5%", size: 22, dx: -0.25, tilt: 19, glyph: true },
  { side: "right", top: "68.5%", size: 40, dx: -0.2, tilt: 12 },
  { side: "left", top: "75%", size: 30, dx: -0.22, tilt: -6 },
  { side: "right", top: "80%", size: 22, dx: 0.24, tilt: 15, glyph: true },
  { side: "left", top: "86%", size: 26, dx: 0.24, tilt: -21 },
  { side: "right", top: "91.5%", size: 46, dx: 0.16, tilt: -12 },
  // The first screen, beside the hero and its recording.
  { side: "right", top: "1.2%", size: 48, dx: -0.12, tilt: 16 },
  { side: "left", top: "4.6%", size: 34, dx: -0.22, tilt: -9, glyph: true },
  { side: "right", top: "6.4%", size: 72, dx: 0.04, tilt: -11 },
  { side: "left", top: "8.6%", size: 90, dx: 0.06, tilt: 13 },
  { side: "right", top: "9.4%", size: 30, dx: -0.24, tilt: 21, glyph: true },
  { side: "left", top: "11.6%", size: 26, dx: -0.24, tilt: -18 },
  { side: "right", top: "12.4%", size: 64, dx: 0.12, tilt: 7 },
  { side: "left", top: "14%", size: 54, dx: 0.14, tilt: 9 },
  { side: "right", top: "15.6%", size: 24, dx: -0.2, tilt: -14 },
  { side: "left", top: "16.8%", size: 30, dx: -0.2, tilt: 15, glyph: true },
];

/** When each one catches the light: own period and phase, never in step. */
const shine = (i: number) => ({ "--shine": `${17 + ((i * 7) % 17)}s`, "--delay": `${-((i * 5) % 19)}s` });

const layer = ref<HTMLElement | null>(null);

type Motion = {
  outer: HTMLElement;
  float: HTMLElement;
  bright: HTMLElement;
  /** Wave frequencies and phases, from the mark's index: stable per load. */
  f: number[];
  p: number[];
  /** The spring's offset and velocity, away from the pointer. */
  ox: number;
  oy: number;
  vx: number;
  vy: number;
  near: number;
  lit: boolean;
  gone: boolean;
};
let motions: Motion[] = [];
let frame = 0;
let pointer: { x: number; y: number } | null = null;
const wide = typeof window === "undefined" ? null : window.matchMedia("(min-width: 1400px)");
const still = typeof window === "undefined" ? null : window.matchMedia("(prefers-reduced-motion: reduce)");

function onPointer(event: PointerEvent) {
  pointer = { x: event.clientX, y: event.clientY };
}
function onLeave() {
  pointer = null;
}

let last = 0;
function tick(now: number) {
  frame = requestAnimationFrame(tick);
  if (!wide?.matches) return;
  const dt = Math.min(0.05, (now - (last || now)) / 1000);
  last = now;
  const t = now / 1000;
  // Read every position first, then write: one layout per frame.
  const boxes = motions.map((m) => m.outer.getBoundingClientRect());
  motions.forEach((m, i) => {
    const box = boxes[i];
    // Off screen: let it rest.
    if (box.bottom < -200 || box.top > innerHeight + 200) return;
    // How far it may wander and lean: by its drawn width, which shrinks with
    // the margin, so a large mark on a narrow margin stays clear of the column.
    const reach = 8 + Math.min(22, box.width / 6);
    let tx = 0;
    let ty = 0;
    let near = 0;
    if (pointer && !m.gone) {
      const cx = box.left + box.width / 2;
      const cy = box.top + box.height / 2;
      const dx = cx - pointer.x;
      const dy = cy - pointer.y;
      const d = Math.hypot(dx, dy) || 1;
      const radius = 150 + box.width / 2;
      if (d < radius) {
        const k = 1 - d / radius;
        const push = Math.sin(Math.PI * Math.min(1, k * 1.25)) * reach;
        tx = (dx / d) * push;
        ty = (dy / d) * push;
        near = Math.min(1, k * 1.6);
      }
    }
    // A soft spring toward where the pointer leaves it.
    const stiffness = 28;
    const damping = Math.exp(-7 * dt);
    m.vx = (m.vx + (tx - m.ox) * stiffness * dt) * damping;
    m.vy = (m.vy + (ty - m.oy) * stiffness * dt) * damping;
    m.ox += m.vx * dt;
    m.oy += m.vy * dt;
    m.near += (near - m.near) * Math.min(1, dt * 6);

    const [f1, f2, f3, f4, f5] = m.f;
    const [p1, p2, p3, p4, p5] = m.p;
    const sway = 4 + reach / 2;
    const x = sway * (0.62 * Math.sin(t * f1 + p1) + 0.38 * Math.sin(t * f2 + p2)) + m.ox;
    const y = sway * 1.4 * (0.6 * Math.sin(t * f3 + p3) + 0.4 * Math.sin(t * f4 + p4)) + m.oy;
    const turn = 7 * Math.sin(t * f5 + p5) + m.ox * 0.25;
    m.float.style.transform = `translate(${x.toFixed(2)}px, ${y.toFixed(2)}px) rotate(${turn.toFixed(2)}deg)`;
    m.bright.style.opacity = m.lit ? "0.8" : (m.near * 0.32).toFixed(3);
  });
}

/**
 * A clicked mark lights up, breathes in and out, spins, and dashes off
 * toward its own edge of the page; a few seconds later it fades back in.
 */
function flick(i: number, skip = 0) {
  const m = motions[i];
  // A click plays one of two: the dash, or a pop. A blast always dashes.
  if (skip === 0 && m && !m.gone && !still?.matches && Math.random() < 0.5) {
    pop(m);
    return;
  }
  if (!m || m.gone || still?.matches) return;
  m.gone = true;
  m.lit = true;
  const away = MARKS[i].side === "left" ? -1 : 1;
  // Each phase eases on its own: breaths in and out, then a dash that
  // gathers speed. An easing for the whole would squash the breathing.
  const breathe = "cubic-bezier(0.45, 0, 0.55, 1)";
  const out = m.outer.animate(
    [
      { transform: "none", opacity: 1, easing: breathe },
      { transform: "scale(1.35)", offset: 0.16, easing: breathe },
      { transform: "scale(0.82) rotate(-25deg)", offset: 0.3, easing: breathe },
      { transform: "scale(1.25) rotate(40deg)", offset: 0.44, easing: "cubic-bezier(0.3, 0, 0.3, 1)" },
      {
        transform: `translateX(${away * -18}px) scale(1.1) rotate(400deg)`,
        opacity: 1,
        offset: 0.62,
        easing: "cubic-bezier(0.55, 0, 0.85, 0.35)",
      },
      { transform: `translate(${away * 900}px, -140px) scale(0.45) rotate(${away * 1080}deg)`, opacity: 0 },
    ],
    { duration: 1700, fill: "forwards" },
  );
  out.currentTime = skip;
  void out.finished.then(() => {
    // Unlit while out of sight, so it comes back plain, not with a flash.
    m.lit = false;
    window.setTimeout(
      () => {
        const back = m.outer.animate(
          [
            { transform: "scale(0.6)", opacity: 0, filter: "blur(6px)" },
            { transform: "none", opacity: 1, filter: "blur(0)" },
          ],
          { duration: 1200, easing: "cubic-bezier(0.22, 1, 0.36, 1)" },
        );
        out.cancel();
        void back.finished.then(() => (m.gone = false));
      },
      4000 + Math.random() * 4000,
    );
  });
}

/**
 * The hero logo's supernova (logoEgg.ts): the blast reaches each mark in
 * the viewport in turn, nearest first, and sends it off.
 */
function blast(event: Event) {
  const { x, y } = (event as CustomEvent<{ x: number; y: number }>).detail;
  motions.forEach((m, i) => {
    const r = m.outer.getBoundingClientRect();
    if (r.bottom < 0 || r.top > innerHeight) return;
    const d = Math.hypot(r.left + r.width / 2 - x, r.top + r.height / 2 - y);
    // Straight into the dash: a blast has no wind-up.
    window.setTimeout(() => flick(i, 1000), d * 0.3);
  });
}

/**
 * Leaves out every mark whose whole drift could reach the hero recording or
 * one of the big still marks behind the page: one floating over another
 * looks like a mistake. Measured, so it holds at every width.
 */
function place() {
  if (!layer.value || !wide?.matches) return;
  const pad = 36;
  const keepOut = [...document.querySelectorAll<HTMLElement>(".lp-bg-mark, .lp-bg-glyph, .lp-hero-stage")].map((e) =>
    e.getBoundingClientRect(),
  );
  layer.value.querySelectorAll<HTMLElement>(".lp-drift-mark").forEach((mark) => {
    mark.classList.remove("off");
    const r = mark.getBoundingClientRect();
    const hit = keepOut.some(
      (k) => r.left - pad < k.right && r.right + pad > k.left && r.top - pad < k.bottom && r.bottom + pad > k.top,
    );
    mark.classList.toggle("off", hit);
  });
}
let watch: ResizeObserver | null = null;

/** It swells and shakes, lights up, then bursts into sparks and small marks. */
function pop(m: Motion) {
  m.gone = true;
  m.lit = true;
  const out = m.outer.animate(
    [
      { transform: "none", opacity: 1 },
      { transform: "scale(1.15) rotate(-6deg)", offset: 0.2 },
      { transform: "scale(1.2) rotate(7deg)", offset: 0.35 },
      { transform: "scale(1.28) rotate(-8deg)", offset: 0.5 },
      { transform: "scale(1.36) rotate(9deg)", offset: 0.65 },
      { transform: "scale(1.45) rotate(-4deg)", opacity: 1, offset: 0.82 },
      { transform: "scale(2.1)", opacity: 0 },
    ],
    { duration: 820, easing: "ease-in", fill: "forwards" },
  );
  window.setTimeout(() => {
    const r = m.outer.getBoundingClientRect();
    const at = { x: r.left + r.width / 2, y: r.top + r.height / 2, size: r.width / 1.45 };
    ring(at, 3.4, 2, 650);
    burst(at, 14 + Math.round(at.size / 4), 260 + at.size * 3, Math.max(2, Math.round(at.size / 22)));
  }, 680);
  void out.finished.then(() => {
    m.lit = false;
    window.setTimeout(
      () => {
        const back = m.outer.animate(
          [
            { transform: "scale(0.6)", opacity: 0, filter: "blur(6px)" },
            { transform: "none", opacity: 1, filter: "blur(0)" },
          ],
          { duration: 1200, easing: "cubic-bezier(0.22, 1, 0.36, 1)" },
        );
        out.cancel();
        void back.finished.then(() => (m.gone = false));
      },
      4000 + Math.random() * 4000,
    );
  });
}

onMounted(() => {
  if (layer.value && typeof ResizeObserver !== "undefined") {
    // The page's height and the hero's size both move the marks.
    watch = new ResizeObserver(() => place());
    watch.observe(layer.value);
    place();
  }
  if (!layer.value || still?.matches) return;
  window.addEventListener("rozi:supernova", blast);
  motions = [...layer.value.querySelectorAll<HTMLElement>(".lp-drift-mark")].map((outer, i) => {
    // Slow waves, 0.1-0.35 rad/s, spread by index so neighbours differ.
    const f = [0.21, 0.13, 0.17, 0.11, 0.09].map((base, k) => base * (1 + (((i * 7 + k * 3) % 11) - 5) / 14));
    const p = [0, 1, 2, 3, 4].map((k) => (i * 2.399 + k * 1.7) % (Math.PI * 2));
    return {
      outer,
      float: outer.querySelector<HTMLElement>(".lp-drift-float")!,
      bright: outer.querySelector<HTMLElement>("b")!,
      f,
      p,
      ox: 0,
      oy: 0,
      vx: 0,
      vy: 0,
      near: 0,
      lit: false,
      gone: false,
    };
  });
  window.addEventListener("pointermove", onPointer, { passive: true });
  document.documentElement.addEventListener("pointerleave", onLeave);
  frame = requestAnimationFrame(tick);
});
onBeforeUnmount(() => {
  watch?.disconnect();
  cancelAnimationFrame(frame);
  window.removeEventListener("rozi:supernova", blast);
  window.removeEventListener("pointermove", onPointer);
  document.documentElement.removeEventListener("pointerleave", onLeave);
});
</script>

<template>
  <div ref="layer" class="lp-drift" aria-hidden="true">
    <span
      v-for="(mark, i) in MARKS"
      :key="i"
      class="lp-drift-mark"
      :class="[mark.side, { glyph: mark.glyph }]"
      :style="{ top: mark.top, '--size': `${mark.size}px`, '--dx': mark.dx, '--tilt': `${mark.tilt}deg` }"
      @click="flick(i)"
    >
      <span class="lp-drift-float"><i :style="shine(i)"></i><b></b></span>
    </span>
  </div>
</template>

<style>
/* ── Marks in the margins ────────────────────────────────────────────────
   Above the page (below the topbar), so a click reaches them; the layer
   itself takes no pointer, and every mark stays clear of the column. */
.lp-drift {
    position: absolute;
    inset: 0;
    z-index: 2;
    display: none;
    overflow: hidden;
    pointer-events: none;
}
@media (min-width: 1400px) {
    .lp-drift {
        display: block;
    }
}
/* No wider than 60% of the margin, centred on `--dx` of it. */
.lp-drift-mark {
    --fit: min(var(--size), (100% - var(--lp-max)) * 0.3);
    position: absolute;
    width: var(--fit);
    aspect-ratio: 1 / 1.1;
    pointer-events: auto;
    cursor: pointer;
}
.lp-drift-mark.glyph {
    aspect-ratio: 1;
}
.lp-drift-mark.off {
    visibility: hidden;
}
.lp-drift-mark.left {
    left: calc((100% - var(--lp-max)) / 2 * (0.5 + var(--dx)));
    margin-left: calc(var(--fit) / -2);
}
.lp-drift-mark.right {
    right: calc((100% - var(--lp-max)) / 2 * (0.5 + var(--dx)));
    margin-right: calc(var(--fit) / -2);
}
.lp-drift-float {
    position: absolute;
    inset: 0;
    rotate: var(--tilt);
    will-change: transform;
}
.lp-drift-float i,
.lp-drift-float b {
    position: absolute;
    inset: 0;
    background: var(--rozi-mark) center / contain no-repeat;
}
.lp-drift-mark.glyph i,
.lp-drift-mark.glyph b {
    background-image: var(--rozi-glyph);
}
/* The mark itself, catching the light now and then. */
.lp-drift-float i {
    opacity: 0.08;
    animation: lp-shine var(--shine) ease-in-out var(--delay) infinite;
}
/* Its bright copy: faded in by script as the pointer nears, full when lit. */
.lp-drift-float b {
    opacity: 0;
    filter: drop-shadow(0 0 14px rgba(253, 74, 128, 0.8));
    transition: opacity 0.2s linear;
}
@keyframes lp-shine {
    0%,
    86%,
    100% {
        opacity: 0.08;
        filter: none;
    }
    91% {
        opacity: 0.5;
        filter: drop-shadow(0 0 16px rgba(253, 74, 128, 0.75));
    }
}
@media (prefers-reduced-motion: reduce) {
    .lp-drift-float i {
        animation: none;
    }
}
</style>
