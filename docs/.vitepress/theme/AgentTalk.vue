<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from "vue";

/**
 * Two agents in two panes, one asking the other for a review: drawn in the
 * same frames as the diagram in "Bring your own terminal", and played while it
 * is on screen.
 *
 * What it shows is what rozi does, not a story about it. Each pane is drawn
 * the way its agent draws itself (Claude Code's `⏺` turns and `❯` composer
 * between rules, Codex's `•` turns and `›` composer; see the captures in
 * tests/fixtures/agents/). The command is a real `agents ask`; the request in
 * Codex's pane is the text rozi types in (`delivery_text` in
 * src/session/server/agent_requests.rs), with a request id in its real shape;
 * the states are the ones `agents request` reports; `→1` and `←1` are the
 * open-request marks rozi puts at the right end of pane titles. The light is
 * rozi's handoff ripple (`handoff_ripple` in src/view/pane_particles.rs): a
 * ring centred under the marks, crossing the border. It runs outward on the
 * pane that sends, and once that has run, gathers inward on the pane that
 * receives.
 *
 * Every line is always laid out and only shown or hidden, and the command
 * types over a transparent copy of itself, so the diagram is the same height
 * at every step and on every screen: nothing it does moves the page.
 */
const ID = "rq_4f1c9a2e07b3d518";
const ASK = 'rozi agents ask --target 4 --wait --timeout 30m --format text -- "Review the parser changes"';

type Who = "user" | "turn" | "tool" | "out" | "typed" | "gap";
type Line = { who: Who; text: string; cmd?: boolean };
const LEFT: Line[] = [
  { who: "user", text: "❯ Fix the parser bug, then get Codex to review it" },
  { who: "turn", text: "⏺ Fixed. Asking Codex for a review." },
  { who: "tool", text: ASK, cmd: true },
  { who: "out", text: "⎿  Running in the background (↓ to manage)" },
  { who: "turn", text: "⏺ Codex says the fix holds, but an empty input still panics. Adding a test." },
];
const RIGHT: Line[] = [
  { who: "typed", text: `Request ${ID} from Claude Code in pane 2:` },
  { who: "typed", text: "Review the parser changes" },
  { who: "typed", text: `Answer with \`rozi agents reply ${ID} --format text --stdin\`` },
  { who: "turn", text: "• The fix holds. One gap: an empty input still panics." },
  { who: "tool", text: `• Ran rozi agents reply ${ID} --format text --stdin` },
];

/** How many lines of each pane are showing, and how much of the command is typed. */
const left = ref(1);
const right = ref(0);
const typed = ref(0);
/** The open-request marks: Claude Code waits on one, Codex owes one. */
const asking = ref(false);
const owing = ref(false);
/** Each agent's activity row, above its composer: empty while it is idle. */
const busy = ref<[string, string]>(["", ""]);
const state = ref("");
const fading = ref(false);

/** A line as words, each with the part typed so far and the part still to come. */
function words(line: Line) {
  let start = 0;
  return line.text.split(" ").map((word) => {
    const from = start;
    start += word.length + 1;
    if (!line.cmd) return { shown: word, ghost: "" };
    const cut = Math.max(0, Math.min(word.length, typed.value - from));
    return { shown: word.slice(0, cut), ghost: word.slice(cut) };
  });
}

const figure = ref<HTMLElement>();
const panes = ref<HTMLElement[]>([]);
const lights = ref<SVGPathElement[]>([]);
const rings = ref<SVGCircleElement[]>([]);

let timers: number[] = [];
let frames: number[] = [];
let running = false;
const at = (ms: number, fn: () => void) => timers.push(window.setTimeout(fn, ms));

/** rozi's ripple runs 54 ticks of 16 ms. */
const RIPPLE = 54 * 16;

/**
 * The handoff light on one pane: a soft ring centred under the request marks,
 * seen only where it crosses the border. Sending, it leaves the marks and
 * fades as it goes (to three quarters of the pane's diagonal, easing out, at
 * 70%); receiving, it gathers from past the far corner into the marks (easing
 * in, so it lands fast) and brightens as it comes.
 */
function ripple(pane: 0 | 1, direction: "send" | "receive") {
  const el = panes.value[pane];
  const light = lights.value[pane];
  const ring = rings.value[pane];
  if (!el || !light || !ring) return;
  const reach = Math.hypot(el.offsetWidth, el.offsetHeight) + 16;
  const start = performance.now();
  const step = (now: number) => {
    const t = Math.min(1, (now - start) / RIPPLE);
    const [r, strength] =
      direction === "send"
        ? [reach * 0.75 * (1 - (1 - t) * (1 - t)), 0.7 * (1 - t)]
        : [reach * (1 - t * t), 0.3 + 0.7 * t];
    ring.setAttribute("r", r.toFixed(1));
    light.style.opacity = t < 1 ? strength.toFixed(3) : "0";
    if (t < 1) frames.push(requestAnimationFrame(step));
  };
  frames.push(requestAnimationFrame(step));
  if (direction === "receive")
    el.animate(
      [{ boxShadow: "0 0 0 0 transparent" }, { boxShadow: "0 0 26px -10px #fd4a80" }, { boxShadow: "0 0 0 0 transparent" }],
      { duration: 1100, delay: RIPPLE * 0.7, easing: "ease-out" },
    );
}

/** One agent hands to the other: its light leaves, then the other's gathers,
 * and `landed` runs as it reaches the marks. */
function handoff(from: 0 | 1, landed?: () => void) {
  ripple(from, "send");
  at(RIPPLE, () => ripple(from === 0 ? 1 : 0, "receive"));
  if (landed) at(RIPPLE * 1.85, landed);
}

function reset() {
  timers.forEach(clearTimeout);
  frames.forEach(cancelAnimationFrame);
  timers = [];
  frames = [];
  lights.value.forEach((light) => (light.style.opacity = "0"));
  left.value = 1;
  right.value = 0;
  typed.value = 0;
  asking.value = owing.value = fading.value = false;
  busy.value = ["", ""];
  state.value = "";
}

/** An activity row that counts seconds, the way both agents' do. */
function count(pane: 0 | 1, from: number, until: number, label: (s: number) => string) {
  for (let s = 0; from + s * 1000 < until; s++)
    at(from + s * 1000, () => {
      const next: [string, string] = [...busy.value];
      next[pane] = label(s + 1);
      busy.value = next;
    });
  at(until, () => {
    const next: [string, string] = [...busy.value];
    next[pane] = "";
    busy.value = next;
  });
}

function play() {
  reset();
  count(0, 400, 1300, (s) => `✻ Thinking… (${s}s · esc to interrupt)`);
  at(700, () => (left.value = 2));
  at(1200, () => (left.value = 3));
  for (let i = 1; i <= ASK.length; i++) at(1300 + i * 16, () => (typed.value = i));
  const asked = 1300 + ASK.length * 16 + 300;
  at(asked, () => {
    asking.value = true;
    state.value = "queued";
    left.value = 4;
    handoff(0, () => {
      right.value = 3;
      owing.value = true;
      state.value = "active";
    });
  });
  count(0, asked + 600, asked + 5200, (s) => `✻ Testing… (${s}s · esc to interrupt)`);
  count(1, asked + RIPPLE * 2, asked + 3400, (s) => `• Working (${s}s • esc to interrupt)`);
  at(asked + 2600, () => (right.value = 4));
  at(asked + 3400, () => {
    right.value = 5;
    owing.value = false;
    state.value = "answered";
    handoff(1, () => (asking.value = false));
  });
  at(asked + 3400 + RIPPLE + 700, () => (left.value = 5));
  at(asked + 10500, () => (fading.value = true));
  at(asked + 11300, () => running && play());
}

function finished() {
  reset();
  left.value = LEFT.length;
  right.value = RIGHT.length;
  typed.value = ASK.length;
  state.value = "answered";
}

/** Each pane's border as one path, and the ring's centre under its marks. */
function trace() {
  panes.value.forEach((pane, i) => {
    const w = pane.offsetWidth;
    const h = pane.offsetHeight;
    const r = 6;
    const k = r - 0.5;
    const d = `M${r} 0.5H${w - r}a${k} ${k} 0 0 1 ${k} ${k}V${h - r}a${k} ${k} 0 0 1 -${k} ${k}H${r}a${k} ${k} 0 0 1 -${k} -${k}V${r}a${k} ${k} 0 0 1 ${k} -${k}Z`;
    lights.value[i]?.setAttribute("d", d);
    const marks = pane.querySelector<HTMLElement>(".at-marks");
    const cx = marks ? marks.offsetLeft + marks.offsetWidth / 2 : w - 30;
    rings.value[i]?.setAttribute("cx", cx.toFixed(1));
    pane.querySelector("svg")?.setAttribute("viewBox", `0 0 ${w} ${h}`);
  });
}

let seen: IntersectionObserver | undefined;
let sized: ResizeObserver | undefined;
onMounted(() => {
  trace();
  sized = new ResizeObserver(trace);
  panes.value.forEach((pane) => sized?.observe(pane));
  if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return finished();
  seen = new IntersectionObserver(
    ([entry]) => {
      if (entry.isIntersecting && !running) {
        running = true;
        play();
      } else if (!entry.isIntersecting && running) {
        running = false;
        reset();
      }
    },
    { threshold: 0.4 },
  );
  if (figure.value) seen.observe(figure.value);
});
onBeforeUnmount(() => {
  running = false;
  reset();
  seen?.disconnect();
  sized?.disconnect();
});

const PANES = [
  { name: "Claude Code", lines: LEFT, mark: "→1", composer: "❯", footer: "⏵⏵ auto mode on · 1 shell · ↓ to manage" },
  { name: "Codex", lines: RIGHT, mark: "←1", composer: "› Ask Codex to do anything", footer: "" },
] as const;
</script>

<template>
  <figure ref="figure" class="hx-diagram at-talk" :class="{ fading }">
    <figcaption>
      <span># one agent asks another</span>
      <span class="hx-count at-state" aria-live="off">
        request <b :key="state">{{ state || "—" }}</b>
      </span>
    </figcaption>
    <div class="at-panes" aria-label="Claude Code in pane 2 asks Codex in pane 4 to review its changes; Codex answers, and Claude Code carries on with the answer" role="img">
      <div
        v-for="(pane, p) in PANES"
        :key="p"
        :ref="(el) => el && (panes[p] = el as HTMLElement)"
        class="at-pane"
        :class="p === 0 ? 'claude' : 'codex'"
      >
        <svg class="at-run" aria-hidden="true" preserveAspectRatio="none">
          <defs>
            <linearGradient :id="`at-grad-${p}`" x1="0" y1="0" x2="1" y2="1">
              <stop offset="0" stop-color="#fd4a80" />
              <stop offset="1" stop-color="#982bf2" />
            </linearGradient>
            <filter :id="`at-soft-${p}`" x="-50%" y="-50%" width="200%" height="200%">
              <feGaussianBlur stdDeviation="14" />
            </filter>
            <mask :id="`at-ring-${p}`" maskUnits="userSpaceOnUse" x="-2000" y="-2000" width="4000" height="4000">
              <circle
                :ref="(el) => el && (rings[p] = el as SVGCircleElement)"
                cy="0"
                r="0"
                fill="none"
                stroke="#fff"
                stroke-width="44"
                :filter="`url(#at-soft-${p})`"
              />
            </mask>
          </defs>
          <path
            :ref="(el) => el && (lights[p] = el as SVGPathElement)"
            :stroke="`url(#at-grad-${p})`"
            :mask="`url(#at-ring-${p})`"
          />
        </svg>
        <span class="hx-title at-title">{{ pane.name }}</span>
        <span class="hx-title at-marks" :class="{ on: p === 0 ? asking : owing }">{{ pane.mark }}</span>
        <div class="at-body">
          <p
            v-for="(line, i) in pane.lines"
            :key="i"
            class="at-line"
            :class="[line.who, { on: i < (p === 0 ? left : right) }]"
          >
            <template v-if="line.cmd"
              ><span class="at-bullet">⏺</span> <b>Bash</b>(</template
            >
            <!-- Word by word, so a line wraps only between words: a command
                 never breaks inside a flag. The command types over a
                 transparent copy of itself, so it wraps where it will end. -->
            <template v-for="(word, w) in words(line)" :key="w"
              >{{ w ? " " : "" }}<span class="at-word"
                >{{ word.shown }}<span v-if="word.ghost" class="at-ghost">{{ word.ghost }}</span></span
              ></template
            ><template v-if="line.cmd">)</template>
          </p>
          <p class="at-busy">{{ busy[p] || " " }}</p>
          <div class="at-composer">
            <p>{{ pane.composer }}</p>
          </div>
          <p v-if="pane.footer" class="at-footer">{{ pane.footer }}</p>
        </div>
      </div>
    </div>
  </figure>
</template>
