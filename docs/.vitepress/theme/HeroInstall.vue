<script setup lang="ts">
import { ref, watch } from "vue";
import DesktopDownload from "./DesktopDownload.vue";
import InstallTabs from "./InstallTabs.vue";
import { installArrivals, installMode, switchLikely, type InstallMode } from "./installMode";

/**
 * The hero's install box, for either front end. One frame: a header with the
 * two front ends, then the CLI's channels or the rozi-desktop download under
 * it. Both sit in one `.rz-swap` cell, so switching never changes the hero's
 * height; they slide sideways, the way the header's highlight moves. The compare section's
 * buttons set the mode and scroll here (`showInstall`); the box flashes once
 * when they do, so the eye lands on it.
 */
const MODES: { id: InstallMode; label: string; hint: string }[] = [
  { id: "cli", label: "Terminal", hint: "rozi" },
  { id: "app", label: "Desktop app", hint: "rozi-desktop + rozi" },
];

const flashing = ref(false);
watch(installArrivals, () => {
  flashing.value = false;
  // A frame without the class, so the animation replays on every arrival.
  requestAnimationFrame(() => requestAnimationFrame(() => (flashing.value = true)));
});
</script>

<template>
  <div
    id="install"
    class="lp-get"
    :class="{ flashing }"
    :data-mode="installMode"
    @animationend.self="flashing = false"
  >
    <div
      class="lp-get-modes"
      role="tablist"
      aria-label="What to install"
      @pointerenter="switchLikely = true"
      @focusin="switchLikely = true"
    >
      <span class="lp-get-thumb" aria-hidden="true"></span>
      <button
        v-for="mode in MODES"
        :key="mode.id"
        type="button"
        role="tab"
        :class="{ active: installMode === mode.id, 'rz-glint': mode.id === 'app' }"
        :aria-selected="installMode === mode.id"
        @click="installMode = mode.id"
      >
        <b>{{ mode.label }}</b>
        <span>{{ mode.hint }}</span>
      </button>
    </div>
    <div class="rz-swap lp-get-boxes">
      <!-- The hidden side is inert: it shares the cell with the shown one, and
           its own shown row would otherwise take the clicks over it. -->
      <InstallTabs :class="{ active: installMode === 'cli' }" :inert="installMode !== 'cli' || undefined" />
      <DesktopDownload :class="{ active: installMode === 'app' }" :inert="installMode !== 'app' || undefined" />
    </div>
  </div>
</template>

<style>
/* ── The hero's install box, for either front end ───────────────────── */

/* One frame, the install box's own; the boxes inside drop theirs. */
.lp-get {
    position: relative;
    max-width: 600px;
    margin: 28px auto 0;
    overflow: hidden;
    text-align: left;
    background: var(--vp-code-block-bg);
    border: 1px solid var(--vp-c-border);
    border-radius: var(--rz-radius);
    /* Clear of the sticky top bar when a button scrolls here. */
    scroll-margin-top: 96px;
}

/* The header: the two front ends, each half the width. The picked half
   carries the active tab's rose band of light and a gradient rule, both on
   one thumb that slides between the halves. */
.lp-get-modes {
    position: relative;
    display: grid;
    grid-template-columns: 1fr 1fr;
    border-bottom: 1px solid var(--vp-c-divider);
}
.lp-get-modes button {
    position: relative;
    z-index: 1;
    display: flex;
    align-items: baseline;
    justify-content: center;
    gap: 8px;
    padding: 12px 16px 11px;
    font: inherit;
    color: var(--vp-c-text-3);
    background: none;
    border: 0;
    cursor: pointer;
    transition: color 0.3s;
}
.lp-get-modes button + button {
    border-left: 1px solid var(--vp-c-divider);
}
.lp-get-modes b {
    font-size: 14px;
    font-weight: 600;
}
/* The app half's glint comes round every eleven seconds. */
.lp-get-modes button.rz-glint {
    --glint-every: 11s;
    --glint-delay: 3s;
    --glint-alpha: 0.12;
}
.lp-get-modes span {
    font-family: var(--vp-font-family-mono);
    font-size: 11.5px;
    opacity: 0.7;
}
.lp-get-modes button:hover {
    color: var(--vp-c-text-2);
}
.lp-get-modes button.active {
    color: var(--vp-c-text-1);
}
.lp-get-modes button.active span {
    color: var(--vp-c-brand-1);
    opacity: 1;
}
.lp-get-thumb {
    position: absolute;
    inset: 0 auto 0 0;
    width: 50%;
    pointer-events: none;
    background: linear-gradient(
        to top,
        color-mix(in srgb, var(--vp-c-brand-1) 19%, transparent) 0%,
        color-mix(in srgb, var(--vp-c-brand-1) 6%, transparent) 45%,
        transparent 85%
    );
    transition: transform 0.45s cubic-bezier(0.3, 1.25, 0.45, 1);
}
.lp-get-thumb::after {
    content: "";
    position: absolute;
    left: 0;
    right: 0;
    bottom: -1px;
    height: 2px;
    background: var(--rozi-gradient);
    box-shadow: 0 0 12px var(--vp-c-brand-1);
}
.lp-get[data-mode="app"] .lp-get-thumb {
    transform: translateX(100%);
}

/* The two boxes, frameless inside this one, as tall as the taller with the
   extra in the note row. */
.rz-swap.lp-get-boxes {
    align-items: stretch;
}
.lp-get-boxes > .lp-install {
    display: flex;
    flex-direction: column;
    max-width: none;
    margin: 0;
    background: none;
    border: 0;
    border-radius: 0;
}
/* The command rows are the same height on both sides, so the rules under
   them line up; any room left over (a phone, where the app's notes take a
   second line) goes to the shorter note, centred. */
.lp-get-boxes > .lp-install > .lp-install-note {
    flex: 1;
    align-content: center;
}
/* Sideways, in the direction the header moved: the terminal's box waits to
   the left, the app's to the right. */
.lp-get-boxes > * {
    filter: blur(3px);
    transition:
        opacity 0.3s ease,
        transform 0.45s cubic-bezier(0.3, 1.1, 0.45, 1),
        filter 0.3s ease,
        visibility 0s 0.45s;
}
.lp-get-boxes > :first-child {
    transform: translateX(-36px);
}
.lp-get-boxes > :last-child {
    transform: translateX(36px);
}
.lp-get-boxes > .active {
    transform: none;
    filter: none;
    transition:
        opacity 0.35s ease 0.05s,
        transform 0.5s cubic-bezier(0.3, 1.25, 0.45, 1),
        filter 0.35s ease 0.05s;
}

/* Arriving from a button further down: one ring of light round the box. */
.lp-get.flashing {
    animation: lp-get-flash 1.1s ease-out;
}
@keyframes lp-get-flash {
    0%,
    25% {
        box-shadow:
            0 0 0 1px var(--vp-c-brand-1),
            0 0 36px -4px var(--vp-c-brand-1);
    }
    100% {
        box-shadow:
            0 0 0 1px transparent,
            0 0 36px -4px transparent;
    }
}

@media (max-width: 720px) {
    .lp-get-modes button {
        flex-direction: column;
        align-items: center;
        gap: 1px;
        padding: 10px 8px 9px;
    }
    .lp-get-modes b {
        font-size: 13px;
    }
    .lp-get-modes span {
        font-size: 10.5px;
    }
}
@media (prefers-reduced-motion: reduce) {
    .lp-get-thumb,
    .lp-get-boxes > *,
    .lp-get-boxes > .active {
        transition: none;
    }
}
</style>
