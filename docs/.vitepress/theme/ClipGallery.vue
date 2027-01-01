<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import FrontSwitch from "./FrontSwitch.vue";
import { installMode, switchLikely, type InstallMode } from "./installMode";
import { stageSwap } from "./stageSwap";

/**
 * Recorded clips of rozi in the same window frame as `CaptureGallery`, with a tab per clip when
 * there are several.
 *
 * A clip plays, muted and looping, only while the frame is on screen. A reader who prefers reduced
 * motion gets the poster and the player's controls instead, so nothing moves unless they start it.
 * Everyone else never sees the poster: it is the clip's last frame, so it would give the ending
 * away before the clip starts.
 *
 * With several clips, each has its own video stacked in the stage, preloaded once the frame comes
 * into view. Switching rewinds the next one to its first frame and slides it in over the last one
 * (stageSwap.ts), so a tab never flashes a poster or a black frame while a new source loads.
 *
 * A clip may carry its `desktop` twin: the same steps played in the rozi-desktop window. The stage
 * then shows whichever front end the page is on (`installMode`), and the title bar holds the switch.
 * A twin loads once the reader reaches for a switch, and takes over at the second the other one had
 * reached, so the switch reads as the same session in another window. A clip without one is a
 * recording rozi made of itself, and its title bar says so.
 *
 * `v-model:active` shares the selected clip's index, so a page can show its config beside the frame.
 *
 * `bare` drops the window frame and tabs, for a single clip that was recorded with its own window.
 * A clip marked `frameless` draws its own windows, so while it plays the frame around the stage
 * fades away and leaves its space, and the clip's edges blend into the page.
 *
 * `advance` plays each clip once and moves on to the next, like a slideshow, and reports how far
 * the current one has played through `progress`. `tabs: false` hides the tab row, for a page that
 * draws its own.
 */
type Take = { src: string; poster: string };
type Clip = Take & { label: string; alt: string; frameless?: boolean; desktop?: Take };

const props = withDefaults(
  defineProps<{
    clips: Clip[];
    title?: string;
    bare?: boolean;
    advance?: boolean;
    tabs?: boolean;
  }>(),
  {
    title: "rozi",
    bare: false,
    advance: false,
    tabs: true,
  },
);

const emit = defineEmits<{ progress: [fraction: number] }>();

const active = defineModel<number>("active", { default: 0 });
const current = computed(() => props.clips[active.value]);

/** The front end on stage. It trails `installMode` for the moment the twin needs to be ready. */
const shown = ref<InstallMode>("cli");
const twinned = computed(() => props.clips.some((clip) => clip.desktop));

/** Every video in the stage: each clip, then its twin. */
const takes = computed(() =>
  props.clips.flatMap((clip, index) => {
    const own = { ...clip, index, front: "cli" as InstallMode };
    return clip.desktop ? [own, { ...clip, ...clip.desktop, index, front: "app" as InstallMode }] : [own];
  }),
);
type Shown = (typeof takes.value)[number];
const frontOf = (index: number, front: InstallMode): InstallMode =>
  props.clips[index]?.desktop ? front : "cli";
const onStage = (take: Shown) =>
  take.index === active.value && take.front === frontOf(take.index, shown.value);
const alt = (clip: Shown) => (clip.front === "app" ? `In rozi-desktop: ${clip.alt}` : clip.alt);

const root = ref<HTMLElement>();
const tabEls = ref<HTMLButtonElement[]>([]);
/* One per take, by source. Not reactive: only the handlers read it. */
const videos = new Map<string, HTMLVideoElement>();
function keep(src: string, el: unknown) {
  if (el) videos.set(src, el as HTMLVideoElement);
  else videos.delete(src);
}
function videoFor(index: number, front: InstallMode) {
  const clip = props.clips[index];
  if (!clip) return undefined;
  return videos.get(frontOf(index, front) === "app" ? clip.desktop!.src : clip.src);
}

const still = ref(true);
const inView = ref(false);
/* Set the first time the frame is on screen; until then only the clip on stage loads anything. */
const warm = ref(false);
/* Set while the clip on stage has all it needs; the other tabs' clips wait for that, so they never
   slow down the one being watched. */
const fed = ref(false);
function onReady(take: Shown) {
  if (onStage(take)) fed.value = true;
}
/* Within a screen or so of view: close enough to fetch the other front end's clip. */
const near = ref(false);
function preload(take: Shown) {
  const current = take.index === active.value;
  if (onStage(take)) return take.front === "cli" || near.value ? "auto" : "none";
  // The clip on stage, in the front end the page is on or may be about to switch to.
  if (current) return near.value && (switchLikely.value || installMode.value === take.front) ? "auto" : "none";
  return warm.value && fed.value && take.front === frontOf(take.index, shown.value) ? "auto" : "none";
}
/* The bare clip is the page's first picture, so its poster is in the prerendered page. A twin's
   poster holds the stage if the switch outruns its download. */
function poster(take: Shown) {
  if (take.front === "app") {
    return take.index === active.value && near.value && installMode.value === "app" ? take.poster : undefined;
  }
  return still.value || props.bare ? take.poster : undefined;
}

function playing(el: HTMLVideoElement | undefined, on: boolean) {
  if (!el) return;
  if (on) {
    el.play().catch((error: DOMException) => {
      // A pause that lands before playback began is ours, not the browser refusing to autoplay.
      if (error.name !== "AbortError") still.value = true;
    });
  } else {
    el.pause();
  }
}

function sync() {
  const on = inView.value && !still.value;
  const current = videoFor(active.value, shown.value);
  videos.forEach((el) => playing(el, on && el === current));
}

function select(index: number) {
  const count = props.clips.length;
  active.value = (index + count) % count;
}

function onTabKey(event: KeyboardEvent, index: number) {
  const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
  if (event.key === "Home" || event.key === "End" || step) {
    event.preventDefault();
    select(
      event.key === "Home" ? 0 : event.key === "End" ? props.clips.length - 1 : index + step!,
    );
    nextTick(() => tabEls.value[active.value]?.focus());
  }
}

/* A recording at phone width is too small to read; full screen lets the reader
   turn the phone and see it at its own size. iOS only offers it on the video. */
function fullscreen() {
  const el = videoFor(active.value, shown.value) as
    | (HTMLVideoElement & { webkitEnterFullscreen?: () => void })
    | undefined;
  if (!el) return;
  if (el.requestFullscreen) el.requestFullscreen().catch(() => {});
  else el.webkitEnterFullscreen?.();
}

function onTime(take: Shown, event: Event) {
  const el = event.target as HTMLVideoElement;
  if (onStage(take) && el.duration) emit("progress", el.currentTime / el.duration);
}

function onEnded(take: Shown) {
  if (props.advance && onStage(take)) select(active.value + 1);
}

/* How long the last clip keeps its place after a switch, before it is rewound. */
const FADE_MS = 700;
function rewindLater(el: HTMLVideoElement | undefined) {
  setTimeout(() => {
    if (el && el !== videoFor(active.value, shown.value)) el.currentTime = 0;
  }, FADE_MS);
}

watch(active, (now, before) => {
  emit("progress", 0);
  const next = videoFor(now, shown.value);
  const last = videoFor(before, shown.value);
  if (next) next.currentTime = 0;
  // Forward is the short way round, so the slideshow's wrap reads as forward.
  const count = props.clips.length;
  if (next && !still.value) stageSwap(next, last, (now - before + count) % count <= count / 2);
  sync();
  rewindLater(last);
});

/* A switch answers within this, ready or not: past it the click feels lost. */
const SWITCH_MS = 250;
/** Resolves once `el` can draw the moment it was sent to, or after `SWITCH_MS`. */
function ready(el: HTMLVideoElement) {
  return new Promise<void>((resolve) => {
    const check = () => {
      if (el.seeking || el.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) return;
      done();
    };
    const done = () => {
      clearTimeout(timer);
      ["loadeddata", "seeked"].forEach((name) => el.removeEventListener(name, check));
      resolve();
    };
    const timer = setTimeout(done, SWITCH_MS);
    ["loadeddata", "seeked"].forEach((name) => el.addEventListener(name, check));
    check();
  });
}

/* The page changed front end. Off screen, and where nothing plays, the twin just takes the stage.
   On screen the old one plays on until the twin can show the same moment, then they swap. */
async function follow(front: InstallMode) {
  const index = active.value;
  const next = videoFor(index, front);
  const last = videoFor(index, shown.value);
  if (!next || next === last) {
    shown.value = front;
    return;
  }
  // Before the twin has loaded this is where it will start.
  if (last && !still.value) next.currentTime = Math.min(last.currentTime, (next.duration || Infinity) - 0.1);
  if (!still.value && inView.value) {
    next.preload = "auto";
    await ready(next);
    if (front !== installMode.value) return;
    if (index !== active.value) return follow(front);
    stageSwap(next, last, front === "app");
  }
  shown.value = front;
  if (next.readyState === HTMLMediaElement.HAVE_ENOUGH_DATA) fed.value = true;
  await nextTick();
  // No rewind: the other front end is sent to the right moment when the reader comes back to it.
  sync();
}
watch(installMode, (front) => {
  fed.value = false;
  follow(front);
});

let observer: IntersectionObserver | undefined;
let approach: IntersectionObserver | undefined;

onMounted(() => {
  shown.value = installMode.value;
  still.value = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  // The hero's clip only peeks over the fold at first, and has to be moving there already.
  const enough = props.bare ? 0.05 : 0.35;
  observer = new IntersectionObserver(
    (entries) => {
      // A busy page delivers several at once; only the last one is still true.
      inView.value = entries[entries.length - 1].intersectionRatio >= enough;
      if (inView.value) warm.value = true;
      sync();
    },
    { threshold: enough },
  );
  approach = new IntersectionObserver((entries) => (near.value = entries[entries.length - 1].isIntersecting), {
    rootMargin: "1000px 0px",
  });
  if (root.value) {
    observer.observe(root.value);
    approach.observe(root.value);
  }
});

onBeforeUnmount(() => {
  observer?.disconnect();
  approach?.disconnect();
});
</script>

<template>
  <figure v-if="bare" ref="root" class="rz-clips-bare">
    <button
      type="button"
      class="rz-gallery-zoom rz-clips-full"
      aria-label="Play full screen"
      title="Play full screen"
      @click="fullscreen"
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <path d="M2 6V2h4M14 6V2h-4M2 10v4h4M14 10v4h-4" />
      </svg>
    </button>
    <video
      v-for="take in takes"
      :key="take.src"
      :ref="(el) => keep(take.src, el)"
      :class="{ active: onStage(take) }"
      :src="take.src"
      :poster="poster(take)"
      :aria-label="alt(take)"
      :aria-hidden="!onStage(take)"
      :controls="still && onStage(take)"
      :preload="preload(take)"
      muted
      :loop="!advance"
      playsinline
      @loadeddata="sync"
      @canplaythrough="onReady(take)"
      @timeupdate="onTime(take, $event)"
      @ended="onEnded(take)"
    ></video>
  </figure>
  <figure
    v-else
    ref="root"
    class="rz-gallery rz-clips"
    :class="{ 'rz-clips-frameless': current.frameless }"
  >
    <div v-if="tabs && clips.length > 1" class="rz-gallery-tabs" role="tablist" :aria-label="title">
      <button
        v-for="(clip, index) in clips"
        :key="clip.src"
        ref="tabEls"
        type="button"
        role="tab"
        class="rz-gallery-tab"
        :class="{ active: index === active }"
        :aria-selected="index === active"
        :tabindex="index === active ? 0 : -1"
        @click="select(index)"
        @keydown="onTabKey($event, index)"
      >
        {{ clip.label }}
      </button>
    </div>

    <div class="rz-gallery-window">
      <div class="rz-gallery-bar">
        <span class="rz-gallery-dots" aria-hidden="true"><i /><i /><i /></span>
        <Transition name="rz-clips-title" mode="out-in">
          <span :key="title" class="rz-gallery-title">{{ title }}</span>
        </Transition>
        <span class="rz-gallery-end">
          <FrontSwitch v-if="twinned" />
          <span v-else class="rz-gallery-badge"><i aria-hidden="true" />recorded by rozi</span>
          <button
            type="button"
            class="rz-gallery-zoom"
            aria-label="Play full screen"
            title="Play full screen"
            @click="fullscreen"
          >
            <svg viewBox="0 0 16 16" aria-hidden="true">
              <path d="M2 6V2h4M14 6V2h-4M2 10v4h4M14 10v4h-4" />
            </svg>
          </button>
        </span>
      </div>
      <div class="rz-gallery-stage rz-clips-stage">
        <video
          v-for="take in takes"
          :key="take.src"
          :ref="(el) => keep(take.src, el)"
          :class="{ active: onStage(take), frameless: take.frameless }"
          :src="take.src"
          :poster="poster(take)"
          :aria-label="alt(take)"
          :aria-hidden="!onStage(take)"
          :controls="still && onStage(take)"
          :preload="preload(take)"
          width="1920"
          height="1088"
          muted
          :loop="!advance"
          playsinline
          @loadeddata="sync"
          @canplaythrough="onReady(take)"
          @timeupdate="onTime(take, $event)"
          @ended="onEnded(take)"
        ></video>
      </div>
    </div>
  </figure>
</template>
