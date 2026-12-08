<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from "vue";

/**
 * Two agents in two panes, one asking the other for a review: drawn in the
 * same frames as the diagram in "Bring your own terminal", and played while it
 * is on screen.
 *
 * What it shows is what rozi does, not a story about it. The command is a real
 * `agents ask`; the request text in Codex's pane is the one rozi types in (see
 * `delivery_text` in src/session/server/agent_requests.rs), with a request id
 * in its real shape; the states are the request states `agents request`
 * reports; the arrows are the open-request marks rozi puts in pane titles; and
 * light runs along the borders the way it does in rozi on each handoff,
 * outward from the pane that sends and inward into the pane that receives.
 *
 * Every line is always laid out and only shown or hidden, and the command
 * types over a transparent copy of itself, so the diagram is the same height
 * at every step and on every screen: nothing it does moves the page.
 */
const ID = "rq_4f1c9a2e07b3d518";
const ASK = 'rozi agents ask --target 4 --wait --timeout 30m --format text -- "Review the parser changes"';

type Line = { who: "user" | "agent" | "typed" | "cmd"; text: string };
const LEFT: Line[] = [
  { who: "user", text: "› Fix the parser bug, then get Codex to review it" },
  { who: "agent", text: "● Fixed. Asking Codex for a review:" },
  { who: "cmd", text: ASK },
  { who: "agent", text: "● Running that in the background; back to the tests." },
  { who: "agent", text: "● Codex says the fix holds, but an empty input still panics. Adding a test." },
];
const RIGHT: Line[] = [
  { who: "typed", text: `Request ${ID} from Claude Code in pane 2:` },
  { who: "typed", text: "Review the parser changes" },
  { who: "typed", text: `Answer with \`rozi agents reply ${ID} --format text --stdin\`` },
  { who: "agent", text: "• The fix holds. One gap: an empty input still panics." },
];

/** How many lines of each pane are showing, and how much of the command is typed. */
const left = ref(1);
const right = ref(0);
const typed = ref(0);
/** The open-request marks: Claude Code waits on one, Codex owes one. */
const asking = ref(false);
const owing = ref(false);
const state = ref("");
const fading = ref(false);

/** A line as words, each with the part typed so far and the part still to come. */
function words(line: Line, pane: number) {
  let start = 0;
  return line.text.split(" ").map((word) => {
    const from = start;
    start += word.length + 1;
    if (line.who !== "cmd" || pane !== 0) return { shown: word, ghost: "" };
    const cut = Math.max(0, Math.min(word.length, typed.value - from));
    return { shown: word.slice(0, cut), ghost: word.slice(cut) };
  });
}

const figure = ref<HTMLElement>();
const panes = ref<HTMLElement[]>([]);
const paths = ref<SVGPathElement[][]>([[], []]);

let timers: number[] = [];
let running = false;
const at = (ms: number, fn: () => void) => timers.push(window.setTimeout(fn, ms));

/** The light on a pane's border: two short dashes leaving its title in both
 * directions and meeting on the far side, or the same run reversed. */
function run(pane: 0 | 1, inward: boolean) {
  const [cw, ccw] = paths.value[pane];
  if (!cw || !ccw) return;
  const timing = { duration: 950, easing: "cubic-bezier(0.45, 0, 0.3, 1)", fill: "forwards" as const };
  const keys = (from: number, to: number) => [
    { strokeDashoffset: from, opacity: 0, offset: 0 },
    { opacity: 1, offset: 0.12 },
    { opacity: 1, offset: 0.8 },
    { strokeDashoffset: to, opacity: 0, offset: 1 },
  ];
  cw.animate(inward ? keys(-43, 0) : keys(0, -43), timing);
  ccw.animate(inward ? keys(57, 14) : keys(14, 57), timing);
  panes.value[pane]?.animate(
    [{ boxShadow: "0 0 0 0 transparent" }, { boxShadow: "0 0 26px -10px #fd4a80" }, { boxShadow: "0 0 0 0 transparent" }],
    { duration: 1300, delay: inward ? 500 : 0, easing: "ease-out" },
  );
}

function reset() {
  timers.forEach(clearTimeout);
  timers = [];
  left.value = 1;
  right.value = 0;
  typed.value = 0;
  asking.value = owing.value = fading.value = false;
  state.value = "";
}

function play() {
  reset();
  at(700, () => (left.value = 2));
  at(1200, () => (left.value = 3));
  for (let i = 1; i <= ASK.length; i++) at(1300 + i * 16, () => (typed.value = i));
  const asked = 1300 + ASK.length * 16 + 300;
  at(asked, () => {
    asking.value = true;
    state.value = "queued";
    run(0, false);
  });
  at(asked + 700, () => (left.value = 4));
  at(asked + 1500, () => {
    right.value = 3;
    owing.value = true;
    state.value = "active";
    run(1, true);
  });
  at(asked + 3600, () => {
    right.value = 4;
    owing.value = false;
    state.value = "answered";
    run(1, false);
  });
  at(asked + 4200, () => {
    asking.value = false;
    run(0, true);
  });
  at(asked + 4900, () => (left.value = 5));
  at(asked + 9500, () => (fading.value = true));
  at(asked + 10300, () => running && play());
}

function finished() {
  reset();
  left.value = LEFT.length;
  right.value = RIGHT.length;
  typed.value = ASK.length;
  state.value = "answered";
}

/** Each pane's border as a path that starts under its title, so a dash at
 * offset 0 sits there and one at 50 sits on the far side. */
function trace() {
  panes.value.forEach((pane, i) => {
    const w = pane.offsetWidth;
    const h = pane.offsetHeight;
    const r = 6;
    const s = 22;
    const d = `M${s} 0.5H${w - r}a${r - 0.5} ${r - 0.5} 0 0 1 ${r - 0.5} ${r - 0.5}V${h - r}a${r - 0.5} ${r - 0.5} 0 0 1 -${r - 0.5} ${r - 0.5}H${r}a${r - 0.5} ${r - 0.5} 0 0 1 -${r - 0.5} -${r - 0.5}V${r}a${r - 0.5} ${r - 0.5} 0 0 1 ${r - 0.5} -${r - 0.5}Z`;
    paths.value[i]?.forEach((path) => path.setAttribute("d", d));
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

const setPath = (pane: number, which: number) => (el: unknown) => {
  if (el) paths.value[pane][which] = el as SVGPathElement;
};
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
        v-for="(pane, p) in [LEFT, RIGHT]"
        :key="p"
        :ref="(el) => el && (panes[p] = el as HTMLElement)"
        class="at-pane"
      >
        <svg class="at-run" aria-hidden="true" preserveAspectRatio="none">
          <defs>
            <linearGradient :id="`at-grad-${p}`" x1="0" y1="0" x2="1" y2="1">
              <stop offset="0" stop-color="#fd4a80" />
              <stop offset="1" stop-color="#982bf2" />
            </linearGradient>
          </defs>
          <path :ref="setPath(p, 0)" pathLength="100" :stroke="`url(#at-grad-${p})`" />
          <path :ref="setPath(p, 1)" pathLength="100" :stroke="`url(#at-grad-${p})`" />
        </svg>
        <span class="hx-title at-title">
          {{ p === 0 ? "Claude Code" : "Codex" }}
          <i class="at-mark" :class="{ on: p === 0 ? asking : owing }">{{ p === 0 ? "→1" : "←1" }}</i>
        </span>
        <div class="at-body">
          <p
            v-for="(line, i) in pane"
            :key="i"
            class="at-line"
            :class="[line.who, { on: i < (p === 0 ? left : right) }]"
          >
            <!-- Word by word, so a line wraps only between words: a command
                 never breaks inside a flag. The command types over a
                 transparent copy of itself, so it wraps where it will end. -->
            <template v-for="(word, w) in words(line, p)" :key="w"
              ><span class="at-word"
                >{{ word.shown }}<span v-if="word.ghost" class="at-ghost">{{ word.ghost }}</span></span
              >{{ " " }}</template
            >
          </p>
        </div>
      </div>
    </div>
  </figure>
</template>
