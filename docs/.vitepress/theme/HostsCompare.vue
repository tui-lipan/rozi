<script setup lang="ts">
import { withBase } from "vitepress";
import { onBeforeUnmount, onMounted, ref, watch } from "vue";
import { installMode, showInstall, switchLikely } from "./installMode";

/**
 * "Bring your own terminal, or don't": rozi in a terminal beside rozi-desktop.
 *
 * The facts strip shows the numbers of whichever front end is picked; the
 * "See it work" cards pick it; and the diagram draws the path a pane takes as
 * rozi panes. Switching to the app is the one thing that really changes - the
 * terminal around rozi goes away - so that is the one thing that moves: it is
 * crushed, balled up, and thrown out, and the numbers fall as it goes.
 *
 * The cards are the page's front end choice (`installMode`), the same one the hero's install box
 * and the galleries' switches hold, so picking one here turns every picture to it and back.
 */
type Host = "terminal" | "app";
const host = ref<Host>("terminal");
/** The tab picked: the cards and the words follow it at once, the diagram
 * (`host`) when its animation gets there. */
const picked = ref<Host>("terminal");

/* ── The numbers ─────────────────────────────────────────────────────────
   Measured, not estimated. Release builds of rozi at 44bef7d8 and Ghostty 1.4
   with its default config, each in a 980x720 window on a headless 60 Hz sway
   output (Ryzen 7 9700X), attached to the same three-pane session while one
   pane printed about 485 lines a second. Memory is resident set size: Ghostty
   145 MiB + its rozi client 35, against rozi-desktop's 84. CPU is the share of
   one core over 30 s: 4.6% + 5.8% against 6.8%. The session server is the
   same for both and not counted. Two runs each agreed within 5 MiB and 0.1%.
   The footnote repeats the method; change it with the numbers. */
type Fact = { label: string; unit: string; digits: number; terminal: number; app: number; drop: string };
const FACTS: Fact[] = [
  { label: "memory*", unit: " MiB", digits: 0, terminal: 180, app: 84, drop: "−53%" },
  { label: "CPU on a busy pane*", unit: "%", digits: 1, terminal: 10.4, app: 6.8, drop: "−35%" },
  { label: "reads of every pane", unit: "×", digits: 0, terminal: 2, app: 1, drop: "once" },
  { label: "terminals in between", unit: "", digits: 0, terminal: 1, app: 0, drop: "gone" },
];
const shownFacts = ref(FACTS.map((fact) => fact.terminal));
/** Lit while the app is picked and its numbers have landed. */
const dropped = ref(false);
/** Lit for a moment as the numbers change. */
const ticking = ref(false);

/** Counts every figure from where it stands to the picked front end's value. */
function countTo(side: Host, epoch: number) {
  const from = [...shownFacts.value];
  const to = FACTS.map((fact) => fact[side]);
  const start = performance.now();
  const duration = 900;
  ticking.value = true;
  const step = (now: number) => {
    if (epoch !== run) return;
    const t = Math.min(1, (now - start) / duration);
    const eased = 1 - Math.pow(1 - t, 4);
    shownFacts.value = from.map((value, i) => value + (to[i] - value) * eased);
    if (t < 1) requestAnimationFrame(step);
    else {
      ticking.value = false;
      dropped.value = side === "app";
    }
  };
  requestAnimationFrame(step);
}
function format(value: number, fact: Fact) {
  return value.toFixed(fact.digits);
}

const tabs: {
  id: Host;
  label: string;
  title: string;
  blurb: string;
  lead: string;
  points: [string, string][];
  /** The button that takes the reader to the hero's install box. */
  action: string;
  link: string;
  linkText: string;
}[] = [
  {
    id: "terminal",
    label: "Terminal",
    title: "In your terminal",
    blurb: "rozi inside Ghostty, Kitty, WezTerm, Windows Terminal, or an SSH login.",
    lead: "rozi runs inside the terminal you already use, like any other program. It writes its screen as escape sequences, and your terminal reads them all over again.",
    points: [
      ["Keeps your terminal.", "Its font, theme, shaders, and shortcuts stay as they are."],
      ["Runs wherever a shell does.", "An SSH login or a server with no desktop: one binary, nothing else to install."],
      ["Uses what your terminal speaks.", "Images, the Kitty keyboard protocol, and clipboard writes pass through when it supports them."],
    ],
    action: "Install rozi",
    link: "/getting-started",
    linkText: "Get started",
  },
  {
    id: "app",
    label: "App",
    title: "As your terminal",
    blurb: "rozi-desktop, a native window for Linux, macOS, and Windows. Brings the rozi command too.",
    lead: "rozi-desktop is the same rozi with no terminal around it. It draws panes on the GPU itself, so each pane is read once and nothing turns rozi's screen into escape sequences.",
    points: [
      ["Every key reaches rozi.", "No outer terminal claims a shortcut first. Key releases, input methods, and macOS Option keys arrive as typed."],
      ["Motion moves surfaces.", "Workspaces, scratchpads, and popups slide as GPU layers; the program inside is resized once, when they stop."],
      ["A real desktop app.", "A launcher icon, native notifications, live font settings, and labels for screen readers."],
    ],
    action: "Download rozi-desktop",
    link: "/desktop",
    linkText: "About the app",
  },
];

/* ── The diagram ─────────────────────────────────────────────────────────
   Each pane sits in a numbered slot of a fixed-height stack, so the box is
   the same size on both tabs. The app's four panes spread over the height the
   terminal's five fill, so the first and last pane never move. */
type Layer = { key: string; title: string; body: string; step?: string; rozi?: boolean; only?: Host };
const layers: Layer[] = [
  { key: "program", title: "program", body: "nvim, htop, claude, a shell" },
  { key: "session", title: "rozi session", body: "Reads each pane into a screen", step: "read", rozi: true },
  { key: "client", title: "rozi", body: "", rozi: true },
  { key: "outer", title: "Ghostty", body: "Reads all of it again, then draws", step: "read again", only: "terminal" },
  { key: "screen", title: "screen", body: "Your display" },
];
/** rozi's client is there on both tabs; it changes role, not place. */
const ROLES: Record<Host, { body: string; step: string }> = {
  terminal: { body: "Writes panes and chrome as escape sequences", step: "write" },
  app: { body: "Draws panes and chrome on the GPU", step: "draw" },
};
const SIDES: Host[] = ["terminal", "app"];

function slot(layer: Layer): number {
  const side = layer.only ?? host.value;
  return layers.filter((l) => !l.only || l.only === side).indexOf(layer);
}
function spacing(layer: Layer): Host {
  return layer.only ?? host.value;
}

const pipe = ref<HTMLElement | null>(null);
const fx = ref<HTMLElement | null>(null);
const figure = ref<HTMLElement | null>(null);
/** The real terminal pane is hidden while a stand-in flies, and while gone. */
const ghostHidden = ref(false);
/** Which way the stack is moving, for the order of its transitions. */
const heading = ref<Host | null>(null);
let run = 0;

function ghostPane(): HTMLElement | null {
  return pipe.value?.querySelector<HTMLElement>(".pane-outer") ?? null;
}
function reducedMotion() {
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/** Picked from somewhere else on the page: nobody would see the throw, so skip it. */
function offScreen() {
  const box = figure.value?.getBoundingClientRect();
  return !box || box.bottom < 0 || box.top > window.innerHeight;
}
watch(installMode, (mode) => pick(mode === "app" ? "app" : "terminal"));

function pick(next: Host) {
  if (next === picked.value) return;
  picked.value = next;
  const epoch = ++run;
  clearEffects();
  heading.value = next;
  dropped.value = false;
  if (reducedMotion() || offScreen()) {
    host.value = next;
    ghostHidden.value = next === "app";
    shownFacts.value = FACTS.map((fact) => fact[next]);
    dropped.value = next === "app";
    return;
  }
  if (next === "app") throwGhost(epoch);
  else dropGhost(epoch);
}

/* ── Physics helpers ── */
const rand = (min: number, max: number) => min + Math.random() * (max - min);
function frames(epoch: number, tick: (dt: number, elapsed: number) => boolean) {
  let last = performance.now();
  const start = last;
  const loop = (now: number) => {
    if (epoch !== run) return;
    const dt = Math.min(0.033, (now - last) / 1000);
    last = now;
    if (tick(dt, now - start)) requestAnimationFrame(loop);
  };
  requestAnimationFrame(loop);
}
function clearEffects() {
  fx.value?.replaceChildren();
  const ghost = ghostPane();
  if (ghost) {
    ghost.style.transform = "";
    ghost.style.opacity = "";
    ghost.classList.remove("moving");
  }
}

/** Every visible character of a pane, with where it sits inside `fx`. */
function letters(pane: HTMLElement) {
  const base = fx.value!.getBoundingClientRect();
  const out: { ch: string; x: number; y: number; style: CSSStyleDeclaration }[] = [];
  const walker = document.createTreeWalker(pane, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
    const style = getComputedStyle(node.parentElement!);
    for (let i = 0; i < node.data.length; i++) {
      const ch = node.data[i];
      if (!ch.trim()) continue;
      const range = document.createRange();
      range.setStart(node, i);
      range.setEnd(node, i + 1);
      const r = range.getBoundingClientRect();
      if (!r.width) continue;
      out.push({ ch, x: r.left - base.left, y: r.top - base.top, style });
    }
  }
  return out;
}

/**
 * Out: the terminal shudders, is pressed flat, balled up, and thrown. Its
 * letters ride the squeeze and burst off as debris when it gives; the stack
 * closes behind it and the numbers fall as the ball leaves.
 */
function throwGhost(epoch: number) {
  const ghost = ghostPane();
  const layer = fx.value;
  if (!ghost || !layer) {
    host.value = "app";
    ghostHidden.value = true;
    return;
  }
  const base = layer.getBoundingClientRect();
  const rect = ghost.getBoundingClientRect();
  const cx = rect.left - base.left + rect.width / 2;
  const cy = rect.top - base.top + rect.height / 2;

  // A stand-in takes the pane's place, so the real one can leave the stack.
  const stand = ghost.cloneNode(true) as HTMLElement;
  stand.removeAttribute("style");
  stand.className = "hx-pane hx-stand";
  stand.style.borderColor = "rgba(255, 203, 107, 0.7)";
  Object.assign(stand.style, {
    left: `${rect.left - base.left}px`,
    top: `${rect.top - base.top}px`,
    width: `${rect.width}px`,
    height: `${rect.height}px`,
  });
  stand
    .querySelectorAll<HTMLElement>(".hx-title, .hx-body, .hx-step, .hx-extra")
    .forEach((el) => (el.style.visibility = "hidden"));
  const glyphs = letters(ghost).map((g) => {
    const el = document.createElement("span");
    el.className = "hx-glyph";
    el.textContent = g.ch;
    Object.assign(el.style, { left: `${g.x}px`, top: `${g.y}px`, font: g.style.font, color: g.style.color });
    layer.append(el);
    return { el, x0: g.x, y0: g.y, x: g.x, y: g.y, vx: 0, vy: 0, rot: 0, spin: 0, life: 0 };
  });
  layer.prepend(stand);
  ghostHidden.value = true;

  const SHAKE = 200;
  const PRESS = 520;
  const BALL = 700;
  let burst = false;
  let ball: { el: HTMLElement; x: number; y: number; vx: number; vy: number; rot: number; spin: number; age: number } | null =
    null;
  const sparks: { el: HTMLElement; x: number; y: number; vx: number; vy: number; age: number; ttl: number }[] = [];

  frames(epoch, (dt, t) => {
    // 1. Shudder, 2. press flat, 3. squeeze into a ball.
    if (!burst) {
      let sx = 1;
      let sy = 1;
      let dx = 0;
      if (t < SHAKE) {
        dx = Math.sin(t * 0.18) * 3.5 * (1 - t / SHAKE);
      } else if (t < PRESS) {
        const k = Math.pow((t - SHAKE) / (PRESS - SHAKE), 2.2);
        sy = 1 - 0.86 * k;
        sx = 1 + 0.05 * k;
      } else {
        const k = Math.pow(Math.min(1, (t - PRESS) / (BALL - PRESS)), 1.6);
        sy = 0.14 + 0.5 * k;
        sx = 1.05 - 0.96 * k;
      }
      const heat = Math.min(1, Math.max(0, (t - SHAKE) / (BALL - SHAKE)));
      stand.style.transform = `translateX(${dx}px) scale(${sx}, ${sy})`;
      stand.style.boxShadow = `0 0 ${8 + 30 * heat}px ${-4 + 6 * heat}px rgba(253, 74, 128, ${0.25 + 0.6 * heat})`;
      if (heat > 0.15) stand.style.borderColor = "#fd4a80";
      for (const g of glyphs) {
        g.x = cx + (g.x0 - cx) * sx + dx;
        g.y = cy + (g.y0 + 8 - cy) * sy - 8;
        g.el.style.transform = `translate(${g.x - g.x0}px, ${g.y - g.y0}px) scale(${Math.max(0.6, sy)})`;
      }
    }

    // 4. It gives: the panel jolts, the letters fly, a crumpled ball is thrown.
    if (!burst && t >= BALL) {
      burst = true;
      stand.remove();
      figure.value?.animate(
        [
          { transform: "translate(0, 0)" },
          { transform: "translate(-3px, 4px)" },
          { transform: "translate(3px, -2px)" },
          { transform: "translate(-1px, 1px)" },
          { transform: "translate(0, 0)" },
        ],
        { duration: 260, easing: "ease-out" },
      );
      for (const g of glyphs) {
        g.vx = (g.x - cx) * rand(1.6, 3.4) + rand(-140, 140);
        g.vy = rand(-620, -160);
        g.spin = rand(-900, 900);
      }
      const el = document.createElement("span");
      el.className = "hx-crumple";
      el.innerHTML = CRUMPLE;
      layer.append(el);
      ball = { el, x: cx, y: cy, vx: rand(-900, -780), vy: rand(-720, -620), rot: 0, spin: rand(-820, -620), age: 0 };
      // The stack closes behind it and the numbers fall as it goes.
      host.value = "app";
      countTo("app", epoch);
    }

    if (burst) {
      for (const g of glyphs) {
        g.life += dt;
        g.vy += 1900 * dt;
        g.vx *= 1 - 0.6 * dt;
        g.x += g.vx * dt;
        g.y += g.vy * dt;
        g.rot += g.spin * dt;
        g.el.style.transform = `translate(${g.x - g.x0}px, ${g.y - g.y0}px) rotate(${g.rot}deg)`;
        g.el.style.opacity = `${Math.max(0, 1 - g.life / 1.1)}`;
      }
      if (ball) {
        ball.age += dt;
        ball.vy += 2000 * dt;
        ball.x += ball.vx * dt;
        ball.y += ball.vy * dt;
        ball.rot += ball.spin * dt;
        // Squash and stretch along the direction of travel.
        const speed = Math.hypot(ball.vx, ball.vy);
        const stretch = 1 + Math.min(0.35, speed / 4000);
        const angle = (Math.atan2(ball.vy, ball.vx) * 180) / Math.PI;
        const grow = Math.min(1, ball.age / 0.12);
        ball.el.style.transform = `translate(${ball.x}px, ${ball.y}px) translate(-50%, -50%) rotate(${angle}deg) scale(${stretch * grow}, ${grow / stretch}) rotate(${ball.rot - angle}deg)`;
        ball.el.style.opacity = `${Math.max(0, 1 - Math.max(0, ball.age - 0.7) / 0.5)}`;
        if (Math.random() < 0.9) {
          const spark = document.createElement("i");
          spark.className = "hx-spark";
          layer.append(spark);
          sparks.push({
            el: spark,
            x: ball.x + rand(-6, 6),
            y: ball.y + rand(-6, 6),
            vx: rand(-40, 80) - ball.vx * 0.12,
            vy: rand(-60, 60),
            age: 0,
            ttl: rand(0.35, 0.6),
          });
        }
        if (ball.age > 1.3) {
          ball.el.remove();
          ball = null;
        }
      }
      for (const s of sparks) {
        s.age += dt;
        s.vy += 500 * dt;
        s.x += s.vx * dt;
        s.y += s.vy * dt;
        const k = Math.max(0, 1 - s.age / s.ttl);
        s.el.style.transform = `translate(${s.x}px, ${s.y}px) scale(${k})`;
        s.el.style.opacity = `${k}`;
      }
      for (let i = sparks.length - 1; i >= 0; i--) {
        if (sparks[i].age > sparks[i].ttl) {
          sparks[i].el.remove();
          sparks.splice(i, 1);
        }
      }
      if (!glyphs.some((g) => g.life < 1.1) && !ball && !sparks.length) {
        layer.replaceChildren();
        return false;
      }
    }
    return true;
  });
}

/**
 * Back: the stack opens, and the terminal falls into the gap under gravity,
 * squashes as it lands, bounces, and kicks up a little dust.
 */
function dropGhost(epoch: number) {
  host.value = "terminal";
  ghostHidden.value = false;
  const layer = fx.value;
  requestAnimationFrame(() => {
    const ghost = ghostPane();
    if (!ghost || !layer || epoch !== run) return;
    let y = -260;
    let vy = 0;
    let rot = -9;
    let bounces = 0;
    let squash = 0;
    let wait = 0.16;
    ghost.classList.add("moving");
    ghost.style.transformOrigin = "50% 100%";
    ghost.style.transform = `translateY(${y}px) rotate(${rot}deg)`;
    ghost.style.opacity = "0";
    frames(epoch, (dt) => {
      if (wait > 0) {
        wait -= dt;
        return true;
      }
      vy += 2900 * dt;
      y += vy * dt;
      if (y >= 0 && vy > 0) {
        y = 0;
        if (bounces === 0) {
          dust(ghost, layer, epoch);
          countTo("terminal", epoch);
          rot = 0;
        }
        bounces += 1;
        squash = Math.min(0.24, vy / 5200);
        vy = -vy * 0.34;
        if (Math.abs(vy) < 90 || bounces > 3) {
          ghost.style.transform = "";
          ghost.style.opacity = "";
          ghost.style.transformOrigin = "";
          ghost.classList.remove("moving");
          return false;
        }
      }
      squash *= Math.pow(0.0005, dt);
      rot *= Math.pow(0.02, dt);
      ghost.style.opacity = `${Math.min(1, (y + 260) / 120)}`;
      ghost.style.transform = `translateY(${y}px) rotate(${rot}deg) scale(${1 + squash * 0.4}, ${1 - squash})`;
      return true;
    });
  });
}

function dust(pane: HTMLElement, layer: HTMLElement, epoch: number) {
  const base = layer.getBoundingClientRect();
  const r = pane.getBoundingClientRect();
  const puffs = Array.from({ length: 18 }, (_, i) => {
    const left = i % 2 === 0;
    const el = document.createElement("i");
    el.className = "hx-dust";
    layer.append(el);
    return {
      el,
      x: (left ? r.left : r.right) - base.left + rand(-4, 4),
      y: r.bottom - base.top - rand(0, 6),
      vx: (left ? -1 : 1) * rand(60, 260),
      vy: rand(-140, -20),
      age: 0,
      ttl: rand(0.4, 0.75),
    };
  });
  frames(epoch, (dt) => {
    for (const p of puffs) {
      p.age += dt;
      p.vx *= 1 - 3 * dt;
      p.vy += 180 * dt;
      p.x += p.vx * dt;
      p.y += p.vy * dt;
      const k = Math.max(0, 1 - p.age / p.ttl);
      p.el.style.transform = `translate(${p.x}px, ${p.y}px) scale(${0.6 + (1 - k) * 1.4})`;
      p.el.style.opacity = `${k * 0.8}`;
    }
    if (puffs.every((p) => p.age > p.ttl)) {
      puffs.forEach((p) => p.el.remove());
      return false;
    }
    return true;
  });
}

/** A crumpled pane: an irregular outline with a few creases, in rozi's frame. */
const CRUMPLE = `<svg viewBox="-26 -26 52 52" width="46" height="46" aria-hidden="true">
  <polygon points="2,-23 11,-17 20,-19 19,-8 25,1 18,9 21,19 9,18 1,25 -8,19 -19,21 -18,10 -25,2 -19,-7 -21,-18 -10,-17"
    fill="#0b0d1c" stroke="#fd4a80" stroke-width="1.5" stroke-linejoin="round"/>
  <path d="M-14,-9 L-2,-2 L6,-12 M-2,-2 L3,9 L15,4 M3,9 L-6,15 M-2,-2 L-15,6"
    fill="none" stroke="#a3a8c6" stroke-opacity=".45" stroke-width="1"/>
  <path d="M-12,-3 h9 M-9,3 h6 M4,-5 h10" stroke="#a3a8c6" stroke-opacity=".5" stroke-width="1.2" stroke-linecap="round"/>
</svg>`;

/* ── Easter eggs ─────────────────────────────────────────────────────────
   None of them changes what the section says when left alone. */

/** "Ghostty" stands for any terminal: click its title to cycle. */
const TERMINALS = ["Ghostty", "Kitty", "WezTerm", "foot", "Alacritty", "Windows Terminal", "a VT100"];
const term = ref(0);
function nextTerminal() {
  term.value = (term.value + 1) % TERMINALS.length;
  if (TERMINALS[term.value] === "a VT100") say("rozi would love that. Your eyes, less so.");
}

const toast = ref("");
let toastTimer = 0;
function say(text: string) {
  toast.value = text;
  window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => (toast.value = ""), 3600);
}

/** Konami for a party; a few words typed anywhere get an answer. */
const KONAMI = ["ArrowUp", "ArrowUp", "ArrowDown", "ArrowDown", "ArrowLeft", "ArrowRight", "ArrowLeft", "ArrowRight", "b", "a"];
const WORDS: Record<string, string> = {
  ghostty: "Ghostty draws the window. rozi runs the panes.",
  exit: "No need. Ctrl+B d detaches, and a named session keeps running.",
  tmux: "Muscle memory? Ctrl+B works here too.",
};
let keys: string[] = [];
function setParty(on: boolean) {
  document.documentElement.classList.toggle("rz-party", on);
}
function onKey(event: KeyboardEvent) {
  const target = event.target as HTMLElement | null;
  if (target?.closest("input, textarea, [contenteditable]")) return;
  if (event.key === "Escape" && document.documentElement.classList.contains("rz-party")) {
    setParty(false);
    return;
  }
  keys = [...keys, event.key.length === 1 ? event.key.toLowerCase() : event.key].slice(-10);
  if (KONAMI.every((key, i) => keys[i] === key)) {
    keys = [];
    setParty(true);
    say("Party mode. Esc to calm down.");
    return;
  }
  const typed = keys.join("");
  for (const [word, line] of Object.entries(WORDS)) {
    if (typed.endsWith(word)) {
      keys = [];
      say(line);
    }
  }
}

onMounted(() => {
  window.addEventListener("keydown", onKey);
  pick(installMode.value === "app" ? "app" : "terminal");
});
onBeforeUnmount(() => {
  run += 1;
  window.removeEventListener("keydown", onKey);
  window.clearTimeout(toastTimer);
  setParty(false);
});
</script>

<template>
  <section id="run-it" class="lp-section">
    <header class="lp-head">
      <h2>Bring your own terminal, or don't</h2>
      <p class="lp-head-note">Same sessions · same config · same keys</p>
    </header>

    <!-- The same cards as "See it work", each above the column it leads. -->
    <div
      class="lp-spot-tabs hx-tabs"
      role="tablist"
      aria-label="Where rozi runs"
      @pointerenter="switchLikely = true"
      @focusin="switchLikely = true"
    >
      <button
        v-for="tab in tabs"
        :key="tab.id"
        type="button"
        role="tab"
        class="lp-spot-tab"
        :class="{ active: picked === tab.id, 'rz-glint': tab.id === 'app' }"
        :aria-selected="picked === tab.id"
        @click="installMode = tab.id === 'app' ? 'app' : 'cli'"
      >
        <span class="lp-spot-label">{{ tab.label }}</span>
        <b>{{ tab.title }}</b>
        <span class="lp-spot-blurb">{{ tab.blurb }}</span>
      </button>
    </div>

    <div class="lp-two hx-band">
      <figure ref="figure" class="hx-diagram">
        <figcaption>
          <span># how a pane reaches the screen</span>
          <span class="hx-count">read <b>{{ host === "app" ? 1 : 2 }}×</b></span>
        </figcaption>
        <div ref="pipe" class="hx-pipe" :class="heading ? `to-${heading}` : undefined">
          <!-- One wire behind every pane: the panes are opaque, so it shows only
               in the gaps and always meets each frame. -->
          <span class="hx-spine" aria-hidden="true"><i></i><i></i><i></i></span>
          <div
            v-for="layer in layers"
            :key="layer.key"
            class="hx-pane"
            :class="[
              `gap-${spacing(layer)}`,
              `pane-${layer.key}`,
              {
                rozi: layer.rozi,
                edge: !layer.step && layer.key !== 'client',
                away: layer.only && ghostHidden,
                desktop: layer.key === 'client' && host === 'app',
              },
            ]"
            :style="{ '--slot': slot(layer) }"
            :aria-hidden="layer.only && host !== layer.only ? 'true' : undefined"
          >
            <button
              v-if="layer.key === 'outer'"
              type="button"
              class="hx-title"
              title="Any terminal will do"
              :tabindex="host === 'terminal' ? 0 : -1"
              @click="nextTerminal"
            >
              {{ TERMINALS[term] }}
            </button>
            <span v-if="layer.key === 'outer'" class="hx-extra">+1 layer</span>
            <!-- rozi's title grows its "-desktop" rather than being replaced. -->
            <span v-else-if="layer.key === 'client'" class="hx-title"
              >rozi<span class="hx-suffix">-desktop</span></span
            >
            <span v-else class="hx-title">{{ layer.title }}</span>

            <span v-if="layer.key === 'client'" class="hx-body hx-morph">
              <span
                v-for="side in SIDES"
                :key="side"
                :class="{ on: host === side }"
                :aria-hidden="host !== side"
                >{{ ROLES[side].body }}</span
              >
            </span>
            <span v-else class="hx-body">{{ layer.body }}</span>

            <span v-if="layer.key === 'client'" class="hx-step hx-morph">
              <span
                v-for="side in SIDES"
                :key="side"
                :class="{ on: host === side }"
                :aria-hidden="host !== side"
                >{{ ROLES[side].step }}</span
              >
            </span>
            <span v-else-if="layer.step" class="hx-step">{{ layer.step }}</span>
          </div>
          <!-- Effects live here, outside what Vue renders: the stand-in, the
               letters, the ball, sparks, and dust. -->
          <div ref="fx" class="hx-fx" aria-hidden="true"></div>
        </div>
      </figure>

      <!-- Both tabs' text in one .rz-swap cell, so the taller sets the height
           and switching never moves the page below. -->
      <div class="rz-swap">
        <div
          v-for="tab in tabs"
          :key="tab.id"
          :class="{ active: picked === tab.id }"
          :aria-hidden="picked !== tab.id"
        >
          <p class="lp-lead">{{ tab.lead }}</p>
          <ul class="lp-points">
            <li v-for="[head, rest] in tab.points" :key="head">
              <b>{{ head }}</b> {{ rest }}
            </li>
          </ul>
          <!-- Up to the hero's install box, switched to this front end. -->
          <div class="lp-cta hx-cta">
            <button
              type="button"
              class="lp-cta-btn primary"
              :class="{ 'rz-glint': tab.id === 'app' }"
              :tabindex="picked === tab.id ? 0 : -1"
              @click="showInstall(tab.id === 'app' ? 'app' : 'cli')"
            >
              {{ tab.action }} ↑
            </button>
            <a class="lp-cta-btn" :href="withBase(tab.link)" :tabindex="picked === tab.id ? 0 : -1">{{
              tab.linkText
            }}</a>
          </div>
        </div>
      </div>
    </div>

    <!-- The picked front end's numbers; under the diagram, so they
         change in view as the terminal goes. -->
    <ul class="hx-facts" :class="{ dropped, ticking }">
      <li v-for="(fact, i) in FACTS" :key="fact.label">
        <b
          >{{ format(shownFacts[i], fact) }}<small>{{ fact.unit }}</small></b
        >
        <span>{{ fact.label }}</span>
        <em class="hx-drop" aria-hidden="true">{{ fact.drop }}</em>
      </li>
    </ul>

    <p class="hx-shared">
      Both attach to the same sessions and read the same
      <code>config.toml</code>. Close the window and your panes keep running;
      reattach from any terminal.
      <a :href="withBase('/sessions')">Sessions →</a>
    </p>
    <p class="hx-note">
      * rozi-desktop against Ghostty 1.4 (default config) running rozi: 84 MiB
      against 180 MiB resident, 6.8% against 10.4% of one core. Release builds in
      a 980×720 window on Linux (Wayland), one of three panes printing about 485
      lines a second. The session server is the same for both and not counted.
    </p>

    <Teleport to="body">
      <Transition name="hx-toast">
        <div v-if="toast" class="hx-toast" role="status">{{ toast }}</div>
      </Transition>
    </Teleport>
  </section>
</template>

<style>
/* ── Bring your own terminal, or don't ───────────────────────────────── */

/* The facts strip: gradient figures between hairlines, in the wordmark's
   colours. Ruled, not boxed - none of them is a control. */
.hx-facts {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    list-style: none;
    margin: 40px 0 0;
    padding: 0;
    border-block: 1px solid var(--vp-c-divider);
}
.hx-facts li {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 22px 24px 20px;
}
.hx-facts li + li {
    border-left: 1px solid var(--vp-c-divider);
}
.hx-facts b {
    font-family: var(--rozi-font-display);
    font-size: 46px;
    font-weight: 700;
    line-height: 1;
    letter-spacing: -0.04em;
    font-variant-numeric: tabular-nums;
    background: var(--rozi-gradient);
    -webkit-background-clip: text;
    background-clip: text;
    color: transparent;
    transition: filter 0.3s;
}
.hx-facts small {
    margin-left: 2px;
    font-size: 0.5em;
    letter-spacing: 0;
}
.hx-facts.ticking b {
    filter: brightness(1.5) drop-shadow(0 0 12px rgba(253, 74, 128, 0.45));
}
.hx-facts span {
    font-size: 13.5px;
    color: var(--vp-c-text-3);
}
/* What the app saves, popped in beside the figure once it has landed. */
.hx-drop {
    position: absolute;
    top: 20px;
    right: 18px;
    padding: 2px 8px;
    font: 600 12px/1.5 var(--vp-font-family-mono);
    font-style: normal;
    color: var(--vp-c-brand-1);
    background: var(--vp-c-brand-soft);
    border: 1px solid var(--rz-ring);
    border-radius: 999px;
    opacity: 0;
    transform: translateY(6px) scale(0.6);
    transition:
        opacity 0.2s ease,
        transform 0.2s ease;
}
.hx-facts.dropped .hx-drop {
    opacity: 1;
    transform: none;
    transition:
        opacity 0.25s ease,
        transform 0.45s cubic-bezier(0.3, 1.8, 0.5, 1);
}
.hx-facts.dropped li:nth-child(2) .hx-drop {
    transition-delay: 0.06s;
}
.hx-facts.dropped li:nth-child(3) .hx-drop {
    transition-delay: 0.12s;
}
.hx-facts.dropped li:nth-child(4) .hx-drop {
    transition-delay: 0.18s;
}

/* Two cards, on the columns and gap of the band under them. */
.lp-spot-tabs.hx-tabs {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 48px;
    margin: 0 0 28px;
}

/* ── The diagram: each layer drawn as a rozi pane ── */
.hx-diagram {
    margin: 0;
    padding: 16px 20px 20px;
    background: var(--vp-code-block-bg);
    border: 1px solid var(--vp-c-border);
    border-radius: var(--rz-radius);
}
.hx-diagram figcaption {
    display: flex;
    justify-content: space-between;
    margin-bottom: 18px;
    font-family: var(--vp-font-family-mono);
    font-size: 12px;
    color: #637777;
    font-style: italic;
}
.hx-count {
    font-style: normal;
    color: var(--vp-c-text-3);
}
.hx-count b {
    color: var(--vp-c-brand-1);
}

/* The stack. Five slots of --pane on the terminal tab, four on the app tab
   spread over the same height, so the box never changes size. */
.hx-pipe {
    --pane: 48px;
    --gap-terminal: 22px;
    --gap-app: calc((var(--pane) + 4 * var(--gap-terminal)) / 3);
    position: relative;
    height: calc(5 * var(--pane) + 4 * var(--gap-terminal) + 8px);
}
.hx-spine {
    position: absolute;
    left: 28px;
    top: calc(8px + var(--pane) / 2);
    bottom: calc(var(--pane) / 2);
    width: 1px;
    background: var(--vp-c-border);
}
/* Pulses run the whole length; the panes hide them, so they show only as
   they cross a gap - data moving from one layer to the next. */
.hx-spine i {
    position: absolute;
    left: -2.5px;
    top: 0;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--vp-c-brand-1);
    box-shadow: 0 0 8px var(--vp-c-brand-1);
    animation: hx-flow 2.4s linear infinite;
}
.hx-spine i:nth-child(2) {
    animation-delay: -0.8s;
}
.hx-spine i:nth-child(3) {
    animation-delay: -1.6s;
}
@keyframes hx-flow {
    from {
        top: 0;
    }
    to {
        top: 100%;
    }
}

/* A pane frame with its title on the top border, the way rozi draws one. */
.hx-pane {
    --gap: var(--gap-terminal);
    position: absolute;
    left: 0;
    right: 0;
    top: calc(8px + var(--slot) * (var(--pane) + var(--gap)));
    z-index: 1;
    display: flex;
    align-items: center;
    gap: 12px;
    height: var(--pane);
    padding: 2px 14px 0;
    background: var(--vp-code-block-bg);
    border: 1px solid var(--vp-c-border);
    border-radius: 6px;
    transition: top 0.6s cubic-bezier(0.34, 1.45, 0.5, 1);
}
/* Out: the stack closes only once the terminal is crushed. Back: it opens at
   once, so the gap is there before the terminal falls into it. */
.hx-pipe.to-app .hx-pane {
    transition-delay: 0.05s;
}
.hx-pane.gap-app {
    --gap: var(--gap-app);
}
.hx-pane.edge {
    border-style: dashed;
}
.hx-pane.away {
    visibility: hidden;
}
.hx-title {
    position: absolute;
    top: -9px;
    left: 10px;
    display: inline-flex;
    padding: 0 6px;
    font: 600 11.5px/16px var(--vp-font-family-mono);
    color: var(--vp-c-text-2);
    white-space: nowrap;
    background: var(--vp-code-block-bg);
    border: 0;
    border-radius: 2px;
}
button.hx-title {
    cursor: pointer;
}
button.hx-title:hover {
    color: var(--vp-c-text-1);
}
/* rozi's own layers wear its focused pane: the pink frame and title bar. */
.hx-pane.rozi {
    border-color: var(--vp-c-brand-1);
    box-shadow: 0 0 24px -12px var(--vp-c-brand-1);
}
.hx-pane.rozi .hx-title {
    color: var(--vp-code-block-bg);
    background: var(--vp-c-brand-1);
}
/* The terminal is the layer the app removes, so it is the one to look at:
   a caution frame that is not quite steady. Most of the time it holds still;
   every few seconds it twitches a pixel and flickers, like a layer about to
   give. */
.hx-pane.pane-outer {
    --warn: #ffcb6b;
    border-color: rgba(255, 203, 107, 0.7);
    animation: hx-unstable 5.2s linear infinite;
}
.hx-pane.pane-outer .hx-title {
    color: var(--vp-code-block-bg);
    background: var(--warn);
    animation: hx-flicker 5.2s linear infinite;
}
.hx-pane.pane-outer .hx-step {
    color: var(--warn);
}
.hx-extra {
    position: absolute;
    top: -9px;
    right: 10px;
    padding: 0 6px;
    font: 600 11px/16px var(--vp-font-family-mono);
    color: var(--warn);
    background: var(--vp-code-block-bg);
    border: 1px solid rgba(255, 203, 107, 0.6);
    border-radius: 999px;
}
@keyframes hx-unstable {
    0%,
    86%,
    100% {
        transform: none;
        box-shadow: none;
    }
    87% {
        transform: translate(1px, 0) rotate(0.25deg);
        box-shadow: 0 0 14px -4px rgba(255, 203, 107, 0.5);
    }
    88% {
        transform: translate(-1px, 0.5px) rotate(-0.2deg);
    }
    89% {
        transform: translate(0.5px, -0.5px);
        box-shadow: 0 0 10px -4px rgba(255, 203, 107, 0.35);
    }
    90% {
        transform: none;
        box-shadow: none;
    }
    95% {
        transform: none;
    }
    95.6% {
        transform: translate(-0.5px, 0);
    }
    96.2% {
        transform: none;
    }
}
@keyframes hx-flicker {
    0%,
    86.5%,
    88.5%,
    95%,
    96%,
    100% {
        opacity: 1;
    }
    87.2% {
        opacity: 0.45;
    }
    95.5% {
        opacity: 0.7;
    }
}
/* While the physics moves it, it is held still by script, not by keyframes. */
.hx-pane.pane-outer.moving,
.hx-pane.pane-outer.moving .hx-title {
    animation: none;
}

/* "rozi" grows into "rozi-desktop", a letter at a time, as if typed. */
.hx-suffix {
    display: inline-block;
    max-width: 0;
    overflow: hidden;
    vertical-align: top;
    transition: max-width 0.35s steps(8, jump-none);
}
.hx-pane.desktop .hx-suffix {
    max-width: 8ch;
    transition: max-width 0.5s steps(8, jump-end) 0.2s;
}
.hx-body {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    font-size: 13.5px;
    line-height: 1.4;
    color: var(--vp-c-text-2);
    white-space: nowrap;
    text-overflow: ellipsis;
}
.hx-pane.edge .hx-body {
    color: var(--vp-c-text-3);
}
.hx-step {
    flex: none;
    font-family: var(--vp-font-family-mono);
    font-size: 11.5px;
    color: var(--vp-c-text-3);
}
.hx-pane.rozi .hx-step {
    color: #c792ea;
}
/* rozi's new role fades in over the old one, through a blur, in place. */
.hx-morph {
    display: grid;
    align-items: center;
}
.hx-morph > span {
    grid-area: 1 / 1;
    overflow: hidden;
    text-overflow: ellipsis;
    opacity: 0;
    filter: blur(6px);
    transform: translateY(-6px);
    transition:
        opacity 0.3s ease,
        filter 0.3s ease,
        transform 0.3s ease;
}
.hx-morph > span.on {
    opacity: 1;
    filter: none;
    transform: none;
    transition:
        opacity 0.45s ease 0.25s,
        filter 0.45s ease 0.25s,
        transform 0.5s cubic-bezier(0.3, 1.4, 0.5, 1) 0.25s;
}
.hx-step.hx-morph > span {
    text-align: right;
}

/* ── Effects ── */
.hx-fx {
    position: absolute;
    inset: 0;
    z-index: 3;
    pointer-events: none;
}
.hx-fx .hx-stand {
    position: absolute;
    right: auto;
    transform-origin: 50% 50%;
    transition: none;
    will-change: transform;
}
.hx-glyph {
    position: absolute;
    white-space: pre;
    will-change: transform, opacity;
}
.hx-crumple {
    position: absolute;
    left: 0;
    top: 0;
    width: 46px;
    height: 46px;
    filter: drop-shadow(0 0 10px rgba(253, 74, 128, 0.55));
    will-change: transform, opacity;
}
.hx-crumple svg {
    display: block;
}
.hx-spark {
    position: absolute;
    left: -2px;
    top: -2px;
    width: 4px;
    height: 4px;
    border-radius: 50%;
    background: #fd4a80;
    box-shadow: 0 0 6px #fd4a80;
    will-change: transform, opacity;
}
.hx-dust {
    position: absolute;
    left: -3px;
    top: -3px;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--vp-c-text-3);
    filter: blur(1px);
    will-change: transform, opacity;
}

/* ── The words beside it ── */
.hx-band .hx-cta {
    margin-top: 22px;
}
/* rozi-desktop's card and button catch the light now and then, on
   different beats. */
.lp-spot-tab.rz-glint {
    --glint-every: 12s;
    --glint-delay: 5s;
    --glint-alpha: 0.07;
}
.hx-cta .lp-cta-btn.rz-glint {
    --glint-every: 9s;
    --glint-delay: 2.5s;
    --glint-alpha: 0.4;
}
.hx-cta button.lp-cta-btn {
    font-family: inherit;
    border: 0;
    cursor: pointer;
}

/* Right under the numbers, whose bottom rule it shares. */
.hx-shared {
    margin: 0;
    padding-top: 20px;
    font-size: 15.5px;
    line-height: 1.7;
    color: var(--vp-c-text-2);
}
.hx-shared code {
    font-family: var(--vp-font-family-mono);
    font-size: 13px;
    color: #b98cf5;
    background: var(--vp-c-bg);
    border: 1px solid var(--vp-c-border);
    border-radius: 2px;
    padding: 1px 5px;
}
.hx-shared a {
    margin-left: 4px;
    color: var(--vp-c-brand-1);
    text-decoration: none;
    white-space: nowrap;
}
.hx-shared a:hover {
    text-decoration: underline;
}
/* The section's last line, so nothing after it adds to the gap below. */
.hx-note {
    margin: 10px 0 0;
    font-size: 12.5px;
    line-height: 1.6;
    color: var(--vp-c-text-3);
}

/* Shaped like the page's code panels. */
.hx-toast {
    position: fixed;
    left: 50%;
    bottom: 28px;
    z-index: 100;
    max-width: calc(100vw - 32px);
    padding: 10px 16px;
    font-family: var(--vp-font-family-mono);
    font-size: 12.5px;
    color: var(--vp-c-text-1);
    background: var(--vp-code-block-bg);
    border: 1px solid var(--vp-c-border);
    border-radius: var(--rz-radius);
    box-shadow: 0 12px 40px rgba(0, 0, 0, 0.5);
    transform: translateX(-50%);
}
.hx-toast-enter-active,
.hx-toast-leave-active {
    transition:
        opacity 0.25s ease,
        transform 0.25s ease;
}
.hx-toast-enter-from,
.hx-toast-leave-to {
    opacity: 0;
    transform: translate(-50%, 12px);
}

/* Party mode: the page's own colour field cycles and the mark spins. */
.rz-party .lp-bg {
    animation: rz-hue 3s linear infinite;
}
.rz-party .lp-mark {
    animation: rz-spin 1.2s cubic-bezier(0.5, 0, 0.5, 1) infinite;
}
@keyframes rz-hue {
    to {
        filter: hue-rotate(360deg);
    }
}
@keyframes rz-spin {
    to {
        transform: rotate(360deg);
    }
}

@media (max-width: 960px) {
    .hx-facts {
        grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    .hx-facts li:nth-child(3) {
        border-left: 0;
    }
    .hx-facts li:nth-child(n + 3) {
        border-top: 1px solid var(--vp-c-divider);
    }
}
@media (max-width: 760px) {
    .lp-spot-tabs.hx-tabs {
        gap: 6px;
    }
    .hx-facts li {
        padding: 16px 14px 14px;
    }
    .hx-facts b {
        font-size: 34px;
    }
    .hx-drop {
        top: auto;
        bottom: 14px;
        right: 12px;
    }
    /* Two lines of description on a phone, in a taller pane. */
    .hx-pipe {
        --pane: 64px;
        --gap-terminal: 20px;
    }
    .hx-body {
        display: -webkit-box;
        -webkit-box-orient: vertical;
        -webkit-line-clamp: 2;
        white-space: normal;
    }
    /* The phone's two-line clamp goes on each role, not on the cell holding
       both, which must stay a grid so they overlap. */
    .hx-body.hx-morph {
        display: grid;
    }
    .hx-morph > span {
        display: -webkit-box;
        -webkit-box-orient: vertical;
        -webkit-line-clamp: 2;
    }
}
@media (prefers-reduced-motion: reduce) {
    .hx-spine i,
    .hx-pane.pane-outer,
    .hx-pane.pane-outer .hx-title,
    .rz-party .lp-bg,
    .rz-party .lp-mark {
        animation: none;
    }
    .hx-pane,
    .hx-suffix,
    .hx-pane.desktop .hx-suffix,
    .hx-morph > span,
    .hx-morph > span.on {
        transition: none;
    }
}
</style>
