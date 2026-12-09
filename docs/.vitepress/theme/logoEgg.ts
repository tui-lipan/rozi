/**
 * The hero logo's easter egg. Every click charges it: a harder bounce, a
 * brighter glow, a ring, and more sparks; from the fourth the hero shakes,
 * from the fifth the logo trembles on its own. The eighth click is the big
 * one: the logo implodes, the screen flashes, a shockwave and a burst of
 * small marks cross the whole viewport, every mark in the margins is blown
 * away (`rozi:supernova`, see DriftMarks.vue), and the page is gone until
 * the logo is carried back home (`wreckage`). Left alone, the charge drains.
 *
 * Each burst comes from the point clicked. Effects are drawn in a fixed layer on `body`, so they can cross the whole
 * screen; it takes no pointer and is gone when they are.
 */
const BIG = 8;
const BASE_GLOW = "drop-shadow(0 16px 38px rgba(152, 43, 242, 0.38))";
const rand = (min: number, max: number) => min + Math.random() * (max - min);

let charge = 0;
/** How many times it has been blown up since the page loaded. */
let blasts = 0;

/**
 * What the narrator says, by how many times the logo has been blown up: the
 * first, the second, and every one after (the last script repeats). `intro`
 * runs on the clock, `floor` only while nobody has touched anything yet.
 * `end` is the calm last line; after a quiet beat, `sting` snaps in. From the
 * second, the logo is not dropped where anybody can see it: it hides in the
 * dark, and `hunt` is what the narrator says while you look.
 */
type Hunt = {
  /** Said as the logo falls out of sight. */
  gone: string;
  /** The first move, which lights the torch. */
  light: string;
  /** The first time it glints in the dark. */
  blink: string;
  hot: string;
  warm: string;
  cold: string[];
  freezing: string;
  /** Found, it runs: one line for each time it gets away. */
  flee: string[];
  /** The torch's radius, smaller is harder; 104px if not given. */
  torch?: number;
  /** Found once more than it can run: it gives up. */
  caught: string;
};
type Script = {
  intro: [number, string][];
  fall: number;
  falling: string;
  floor: [number, string][];
  wake: string;
  near: string;
  grab: string;
  end: string;
  sting: string;
  escape: string;
  hunt?: Hunt;
};
const SCRIPTS: Script[] = [
  {
    intro: [
      [1400, "Oh."],
      [2800, "You broke it."],
      [4600, "Of course you did. You saw something shiny and just kept clicking."],
      [8600, "It's a logo. It never once said it was a button."],
    ],
    fall: 11400,
    falling: "Waaait… what is that?",
    floor: [
      [700, "Oh, great. Now it's on the floor."],
      [3400, "Well? It's not going to fix itself."],
      [9000, "Hello? Move something. Anything."],
    ],
    wake: "It's still flickering. No thanks to you.",
    near: "Go on. Pick it up. Gently, this time.",
    grab: "Careful. Put it back where you found it.",
    end: "Good as new. Don't touch it again.",
    sting: "…I'm watching you.",
    escape: "Fine. I'll do it myself. As usual.",
  },
  {
    intro: [
      [1200, "Again?"],
      [2600, "You did that on purpose."],
      [4400, "No. I'm not doing the speech again. You know what? I'm hiding it."],
      [8400, "Let's see how much you want it back."],
    ],
    fall: 10400,
    falling: "",
    floor: [
      [1400, "Well? Move. The dark won't search itself."],
      [8000, "Still here. Still dark. Still your fault."],
    ],
    wake: "",
    near: "That's it. Pick it up. Before it changes its mind.",
    grab: "Got it. Now the top of the page. You know where.",
    end: "Back where it belongs. For now.",
    sting: "…I'll hide it better next time.",
    escape: "Fine. I'll fetch it. I know where I put it.",
    hunt: {
      gone: "Where did it go? …Oh, I know where it is. You don't.",
      light: "Here. A torch. Don't say I never gave you anything.",
      blink: "See that? It blinked. Blink and you'll miss it.",
      hot: "Very warm. Embarrassingly warm.",
      warm: "Warmer.",
      cold: ["Colder.", "Colder. Like my heart.", "Nope. Cold."],
      freezing: "Freezing. Wrong half of the screen.",
      flee: ["Oh, it saw you. It's shy now.", "And again. It really doesn't want to go back. Can't imagine why."],
      caught: "Fine. It's tired. So am I. Pick it up.",
    },
  },
  {
    intro: [
      [1200, "Seriously?"],
      [2800, "Hide and seek it is, then."],
      [5400, "It's been practising. So have I."],
    ],
    fall: 7400,
    falling: "",
    floor: [
      [1400, "Go on. Count to ten if it helps."],
      [8000, "It's not under the footer. I checked."],
    ],
    wake: "",
    near: "There. Grab it before it bolts.",
    grab: "Top of the page. Like every other time.",
    end: "Fixed. Again. Go read the docs or something.",
    sting: "…I never stop watching.",
    escape: "Fine. I'll fix it. I always fix it.",
    hunt: {
      gone: "And… it's gone. Off you go.",
      light: "Torch. You know how this works.",
      blink: "There. It blinked again. Show-off.",
      hot: "Hot. Very hot. Practically on it.",
      warm: "Warmer.",
      cold: ["Colder.", "Cold. Try the other way.", "That's not even close."],
      freezing: "Freezing. It's nowhere near there.",
      flee: ["And it's off. Faster this time.", "Ha. It's enjoying this. I'm not.", "Third time. It knows you now."],
      torch: 80,
      caught: "Got it. Don't let go this time.",
    },
  },
];
let busy = false;
let drain = 0;
let tremble: Animation | null = null;

function still() {
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

function overlay(): HTMLElement {
  let layer = document.querySelector<HTMLElement>(".rz-egg");
  if (!layer) {
    layer = document.createElement("div");
    layer.className = "rz-egg";
    layer.setAttribute("aria-hidden", "true");
    document.body.append(layer);
  }
  return layer;
}

function centre(el: HTMLElement) {
  const r = el.getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2, size: r.width };
}

/** The logo's glow, by charge: the violet bloom it always has, plus rose. */
function glow(logo: HTMLElement, level: number) {
  logo.style.filter =
    level > 0
      ? `${BASE_GLOW} drop-shadow(0 0 ${6 + level * 5}px rgba(253, 74, 128, ${Math.min(0.95, 0.15 + level * 0.11)}))`
      : "";
}

/** Trembles on its own once charged, faster and wider with every click. */
function setTremble(logo: HTMLElement, level: number) {
  tremble?.cancel();
  tremble = null;
  if (level < 5) return;
  const a = (level - 4) * 1.2;
  tremble = logo.animate(
    [
      { transform: "translate(0, 0) rotate(0)" },
      { transform: `translate(${a}px, ${-a / 2}px) rotate(${a / 2}deg)` },
      { transform: `translate(${-a}px, ${a / 3}px) rotate(${-a / 2}deg)` },
      { transform: `translate(${a / 2}px, ${a / 2}px) rotate(${a / 3}deg)` },
      { transform: "translate(0, 0) rotate(0)" },
    ],
    { duration: Math.max(90, 260 - level * 25), iterations: Infinity, composite: "add" },
  );
}

/** A ring that leaves the logo and fades as it grows. */
export function ring(at: { x: number; y: number; size: number }, scale: number, width: number, duration: number) {
  const el = document.createElement("span");
  el.className = "rz-egg-ring";
  Object.assign(el.style, {
    left: `${at.x}px`,
    top: `${at.y}px`,
    width: `${at.size}px`,
    height: `${at.size}px`,
    borderWidth: `${width}px`,
  });
  overlay().append(el);
  el.animate(
    [
      { transform: "translate(-50%, -50%) scale(0.8)", opacity: 0.9 },
      { transform: `translate(-50%, -50%) scale(${scale})`, opacity: 0 },
    ],
    { duration, easing: "cubic-bezier(0.2, 0.6, 0.3, 1)", fill: "forwards" },
  ).finished.then(() => el.remove());
}

/**
 * Particles out of a point under gravity: sparks, and from a few clicks on,
 * small marks among them. One frame loop for the whole burst.
 */
export function burst(at: { x: number; y: number }, count: number, speed: number, marks: number) {
  const layer = overlay();
  const parts = Array.from({ length: count }, (_, i) => {
    const el = document.createElement("i");
    const mark = i < marks;
    el.className = mark ? "rz-egg-mark" : "rz-egg-spark";
    if (mark) el.style.setProperty("--s", `${Math.round(rand(14, 34))}px`);
    layer.append(el);
    const angle = rand(0, Math.PI * 2);
    const v = rand(0.35, 1) * speed;
    return {
      el,
      x: at.x,
      y: at.y,
      vx: Math.cos(angle) * v,
      vy: Math.sin(angle) * v - speed * 0.25,
      rot: rand(0, 360),
      spin: rand(-720, 720),
      age: 0,
      ttl: rand(0.7, 1.4) * (mark ? 1.5 : 1),
    };
  });
  let last = performance.now();
  const step = (now: number) => {
    const dt = Math.min(0.033, (now - last) / 1000);
    last = now;
    for (const p of parts) {
      p.age += dt;
      p.vy += 900 * dt;
      p.vx *= 1 - 0.8 * dt;
      p.x += p.vx * dt;
      p.y += p.vy * dt;
      p.rot += p.spin * dt;
      const k = Math.max(0, 1 - p.age / p.ttl);
      p.el.style.transform = `translate(${p.x}px, ${p.y}px) translate(-50%, -50%) rotate(${p.rot}deg) scale(${0.4 + k * 0.6})`;
      p.el.style.opacity = `${k}`;
    }
    if (parts.some((p) => p.age < p.ttl)) requestAnimationFrame(step);
    else parts.forEach((p) => p.el.remove());
  };
  requestAnimationFrame(step);
}

function shake(el: HTMLElement | null, amount: number, duration: number) {
  if (!el) return;
  const a = amount;
  el.animate(
    [
      { transform: "translate(0, 0)" },
      { transform: `translate(${-a}px, ${a * 0.6}px)` },
      { transform: `translate(${a}px, ${-a * 0.4}px)` },
      { transform: `translate(${-a * 0.6}px, ${-a * 0.5}px)` },
      { transform: `translate(${a * 0.4}px, ${a * 0.3}px)` },
      { transform: "translate(0, 0)" },
    ],
    { duration, easing: "ease-out" },
  );
}

/** Left alone, the charge drains one level at a time. */
function scheduleDrain(logo: HTMLElement) {
  window.clearTimeout(drain);
  drain = window.setTimeout(function fall() {
    if (busy || charge === 0) return;
    charge -= 1;
    glow(logo, charge);
    setTremble(logo, charge);
    if (charge > 0) drain = window.setTimeout(fall, 650);
  }, 1800);
}

export function chargeLogo(event: MouseEvent) {
  const logo = event.currentTarget as HTMLElement;
  if (busy) return;
  if (still()) return;
  charge += 1;
  // Everything bursts from where it was clicked (its middle, from a keyboard).
  const mid = centre(logo);
  const at = event.detail > 0 ? { x: event.clientX, y: event.clientY, size: mid.size } : mid;
  if (charge >= BIG) {
    supernova(logo, at);
    return;
  }
  const n = charge;
  // Squash and stretch, harder each time; added to any tremble.
  logo.animate(
    [
      { transform: "scale(1) rotate(0)" },
      { transform: `scale(${1 + 0.05 * n}, ${1 - 0.05 * n}) rotate(${(n % 2 ? 1 : -1) * n * 3}deg)`, offset: 0.25 },
      { transform: `scale(${1 - 0.03 * n}, ${1 + 0.06 * n})`, offset: 0.55 },
      { transform: "scale(1) rotate(0)" },
    ],
    { duration: 420, easing: "cubic-bezier(0.3, 1.4, 0.5, 1)", composite: "add" },
  );
  glow(logo, n);
  setTremble(logo, n);
  ring(at, 1.6 + n * 0.35, 2 + n * 0.4, 500 + n * 60);
  burst(at, 4 + n * 4, 260 + n * 70, n >= 3 ? n - 2 : 0);
  if (n >= 4) shake(document.querySelector<HTMLElement>(".lp-hero"), (n - 3) * 1.6, 260 + n * 30);
  scheduleDrain(logo);
}

function supernova(logo: HTMLElement, at: { x: number; y: number; size: number }) {
  busy = true;
  window.clearTimeout(drain);
  tremble?.cancel();
  // 1. It draws in on itself, white-hot.
  logo.style.filter = `${BASE_GLOW} drop-shadow(0 0 40px #fff) drop-shadow(0 0 70px #fd4a80)`;
  const implode = logo.animate(
    [
      { transform: "scale(1) rotate(0)" },
      { transform: "scale(0.55) rotate(-30deg)", offset: 0.8 },
      { transform: "scale(0.5) rotate(-40deg)" },
    ],
    { duration: 420, easing: "cubic-bezier(0.6, 0, 0.9, 0.4)", fill: "forwards" },
  );
  void implode.finished.then(() => {
    // 2. It goes: a flash, a shockwave, a sea of marks, a jolt.
    logo.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 120, fill: "forwards" });
    const flash = document.createElement("span");
    flash.className = "rz-egg-flash";
    flash.style.setProperty("--x", `${at.x}px`);
    flash.style.setProperty("--y", `${at.y}px`);
    overlay().append(flash);
    flash
      .animate([{ opacity: 0.95 }, { opacity: 0 }], { duration: 900, easing: "ease-out", fill: "forwards" })
      .finished.then(() => flash.remove());
    const reach = (Math.hypot(innerWidth, innerHeight) / at.size) * 2.2;
    ring(at, reach, 6, 1100);
    window.setTimeout(() => ring(at, reach * 0.8, 3, 1300), 120);
    burst(at, 90, 1500, 34);
    window.setTimeout(() => burst(at, 40, 900, 10), 160);
    shake(document.querySelector<HTMLElement>(".lp"), 9, 600);
    window.dispatchEvent(new CustomEvent("rozi:supernova", { detail: { x: at.x, y: at.y } }));
    // 3. And then there is nothing.
    blasts += 1;
    wreckage(logo, at, SCRIPTS[Math.min(blasts, SCRIPTS.length) - 1]);
  });
}

/**
 * After the blast: the page is gone, a narrator has opinions, and the logo
 * lies at the bottom of the screen. Moving the pointer wakes it (it glitches,
 * and glows as the pointer nears); it can be picked up, which lets the page
 * show through a little, more as it nears home; dropped home, the page comes
 * back. Dropped anywhere else, it falls again. Escape puts it all back.
 */
function wreckage(logo: HTMLElement, blast: { x: number; y: number }, lines: Script) {
  const layer = overlay();
  // Its layout size, not its box: the logo is mid-implode, shrunk and turned.
  // Its centre holds through that, as it scales and turns about it.
  const S = logo.offsetWidth || 120;
  const home = () => centre(logo);
  // How far the slot pulls: from here in, the logo drifts toward home.
  const PULL = S * 2.6;
  /** From the second blast: hide and seek. */
  const hunt = lines.hunt;

  const veil = document.createElement("div");
  veil.className = "rz-egg-veil";
  layer.prepend(veil);
  // The dark spreads out of the blast and swallows the page.
  veil.classList.add("spread");
  veil.style.opacity = "1";
  veil.style.setProperty("--sx", `${blast.x}px`);
  veil.style.setProperty("--sy", `${blast.y}px`);
  const full = Math.hypot(Math.max(blast.x, innerWidth - blast.x), Math.max(blast.y, innerHeight - blast.y)) / 0.7;
  const spreadFrom = performance.now();
  requestAnimationFrame(function grow(now) {
    const k = Math.min(1, (now - spreadFrom) / 1300);
    const eased = 1 - Math.pow(1 - k, 3);
    veil.style.setProperty("--sr", `${(eased * full).toFixed(1)}px`);
    if (k < 1) requestAnimationFrame(grow);
    else veil.classList.remove("spread");
  });

  // A narrator still signing off from the last time makes way.
  layer.querySelectorAll(".rz-egg-say").forEach((old) => old.remove());
  const voice = document.createElement("p");
  voice.className = "rz-egg-say";
  layer.append(voice);
  // A jolt: the line splits and a torn slice of it slides sideways, for a
  // frame or two. Typing jolts often; idle, it twitches in uneven bursts.
  const jolt = (ms = rand(50, 110)) => {
    // A slice through the text, never only the panel's padding.
    const top = rand(22, 58);
    voice.style.setProperty("--gt", `${top}%`);
    voice.style.setProperty("--gb", `${Math.max(18, 100 - top - rand(12, 30))}%`);
    voice.style.setProperty("--gs", `${rand(-14, 14).toFixed(1)}px`);
    voice.style.setProperty("--gx", `${rand(-4, 4).toFixed(1)}px`);
    voice.style.setProperty("--gk", `${rand(-6, 6).toFixed(1)}deg`);
    voice.classList.add("jolt");
    window.setTimeout(() => voice.classList.remove("jolt"), ms);
  };
  let twitch = 0;
  const idle = () => {
    twitch = window.setTimeout(
      () => {
        if (!voice.isConnected) return;
        const n = Math.floor(rand(1, 4));
        for (let k = 0; k < n; k++) window.setTimeout(() => jolt(rand(40, 90)), k * rand(90, 140));
        idle();
      },
      rand(1400, 4200),
    );
  };
  idle();

  // One line at a time: a newer line cancels one still waiting or typing.
  // Each character decodes out of noise before it settles.
  const NOISE = "▓▒░█#%&@$*/\\<>_-=+?!";
  const show = (text: string) => {
    voice.textContent = text;
    voice.dataset.text = text;
  };
  let line = "";
  let said = 0;
  /* A line still printing, or only just printed, is let finish: the next
     waits for it and a moment to read it. When several pile up, only the
     newest is said, so the voice never falls behind what is happening. */
  const READ = 550;
  let freeAt = 0;
  let queued = "";
  let waiting = 0;
  const say = (text: string, instant = false) => {
    if (text === line || text === queued) return;
    const wait = freeAt - performance.now();
    if (!instant && wait > 0) {
      window.clearTimeout(waiting);
      queued = text;
      const gen = said;
      waiting = window.setTimeout(() => {
        queued = "";
        if (said === gen) speak(text);
      }, wait);
      return;
    }
    speak(text, instant);
  };
  /** Nothing printing and nothing waiting: room for a passing remark. */
  const quiet = () => !queued && performance.now() > freeAt;
  const speak = (text: string, instant = false) => {
    window.clearTimeout(waiting);
    queued = "";
    if (text === line) return;
    line = text;
    const id = ++said;
    freeAt = performance.now() + (instant ? 0 : 240 + text.length * 38) + READ;
    if (instant) {
      // No typing: it is just there, torn, as if it had always been.
      show(text);
      voice.classList.remove("out");
      jolt(180);
      window.setTimeout(() => id === said && jolt(90), 260);
      return;
    }
    jolt(120);
    window.setTimeout(() => voice.classList.add("out"), 60);
    window.setTimeout(() => {
      if (id !== said) return;
      show("");
      voice.classList.remove("out");
      let n = 0;
      const type = () => {
        if (id !== said) return;
        n += 1;
        const tail = n < text.length ? Array.from({ length: Math.min(3, text.length - n) }, () => NOISE[Math.floor(Math.random() * NOISE.length)]).join("") : "";
        show(text.slice(0, n) + tail);
        if (Math.random() < 0.09) jolt();
        if (n < text.length) window.setTimeout(type, 38);
        else jolt(70);
      };
      type();
    }, 240);
  };

  /**
   * The narrator leaves the way it talks: jolts come faster and harder, the
   * line rots into noise a character at a time, and the panel collapses like
   * an old screen switching off, to a bright line and then nothing.
   */
  const glitchOut = (text: string) => {
    if (!voice.isConnected) return;
    const id = ++said;
    window.clearTimeout(twitch);
    const chars = [...text];
    const order = chars.map((_, i) => i).sort(() => Math.random() - 0.5);
    const steps = 14;
    for (let k = 1; k <= steps; k++) {
      window.setTimeout(
        () => {
          if (id !== said) return;
          const rot = order.slice(0, Math.ceil((order.length * k) / steps));
          show(chars.map((c, i) => (rot.includes(i) && c !== " " ? NOISE[Math.floor(Math.random() * NOISE.length)] : c)).join(""));
          jolt(rand(40, 70) + k * 4);
        },
        // Faster and faster.
        700 * Math.pow(k / steps, 0.7),
      );
    }
    window.setTimeout(() => {
      if (id !== said) return;
      voice.classList.remove("jolt");
      voice
        .animate(
          [
            { transform: "translate(-50%, -50%) scale(1, 1)", filter: "brightness(1)", opacity: 1 },
            { transform: "translate(-50%, -50%) scale(1.08, 0.04)", filter: "brightness(3)", opacity: 1, offset: 0.55 },
            { transform: "translate(-50%, -50%) scale(0.002, 0.02)", filter: "brightness(4)", opacity: 0 },
          ],
          { duration: 360, easing: "cubic-bezier(0.6, 0, 0.9, 0.5)", fill: "forwards" },
        )
        .finished.then(() => voice.remove());
    }, 760);
  };

  const slot = document.createElement("span");
  slot.className = "rz-egg-slot";
  layer.append(slot);
  // The torch for hide and seek: a soft light that follows the pointer.
  const torch = document.createElement("span");
  torch.className = "rz-egg-torch";
  torch.style.width = torch.style.height = `${(lines.hunt?.torch ?? 104) * 2}px`;
  layer.append(torch);

  const fallen = document.createElement("div");
  fallen.className = "rz-egg-fallen";
  fallen.style.width = fallen.style.height = `${S}px`;
  const img = document.createElement("img");
  img.src = (logo as HTMLImageElement).src;
  img.alt = "";
  img.draggable = false;
  fallen.append(img);
  /* Cracks, drawn in as it takes damage: three jagged lines from a point
     near the middle, each shown once the damage passes its share. */
  const SVG = "http://www.w3.org/2000/svg";
  const cracks = document.createElementNS(SVG, "svg");
  cracks.setAttribute("viewBox", "0 0 100 100");
  cracks.setAttribute("class", "rz-egg-cracks");
  const crackLines: SVGPolylineElement[] = [];
  {
    const ox = rand(42, 58);
    const oy = rand(40, 56);
    for (let k = 0; k < 3; k++) {
      const a = rand(0, Math.PI * 2 / 3) + (k * Math.PI * 2) / 3;
      const pts = [[ox, oy]];
      let [cx, cy] = [ox, oy];
      for (let j = 1; j <= 4; j++) {
        const turn = a + rand(-0.5, 0.5);
        cx += Math.cos(turn) * rand(7, 11);
        cy += Math.sin(turn) * rand(7, 11);
        pts.push([Math.max(10, Math.min(90, cx)), Math.max(10, Math.min(90, cy))]);
      }
      const line = document.createElementNS(SVG, "polyline");
      line.setAttribute("points", pts.map(([u, w]) => `${u.toFixed(1)},${w.toFixed(1)}`).join(" "));
      line.setAttribute("pathLength", "1");
      cracks.append(line);
      crackLines.push(line);
    }
  }
  fallen.append(cracks);
  layer.append(fallen);

  // The page underneath stays put: no scrolling while it is gone.
  const block = (e: Event) => e.preventDefault();
  const keys = (e: KeyboardEvent) => {
    if (e.key === "Escape") giveUp();
    else if ([" ", "ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End"].includes(e.key)) e.preventDefault();
  };
  window.addEventListener("wheel", block, { passive: false });
  window.addEventListener("touchmove", block, { passive: false });
  window.addEventListener("keydown", keys);

  type Mode = "intro" | "fall" | "rest" | "drag" | "snap" | "done" | "pieces" | "hide" | "flee";
  let mode: Mode = "intro";
  let x = innerWidth * rand(0.3, 0.7);
  let y = -S;
  let vx = rand(-160, 160);
  let vy = 0;
  let rot = rand(-40, 40);
  let vr = rand(-260, 260);
  const lie = (Math.random() < 0.5 ? -1 : 1) * rand(84, 104);
  let near = 0;
  let lamp = 0;
  let awake = false;
  let landedOnce = false;
  let pointer: { x: number; y: number } | null = null;
  let grab = { x: 0, y: 0 };
  let hint = 0;
  let pressed = false;
  /** Until then, the "pick it up" line waits: the line before it gets heard. */
  let hush = 0;
  /** This flight has already bounced off the slot. */
  let rejected = false;
  const floor = () => innerHeight - S / 2 - 24;
  const timers: number[] = [];
  const later = (ms: number, fn: () => void) => timers.push(window.setTimeout(fn, ms));

  // The narrator. Not a fan.
  for (const [ms, text] of lines.intro) later(ms, () => say(text));
  if (hunt) {
    later(lines.fall, hide);
    later(lines.fall + 300, () => say(hunt.gone));
  } else {
    later(lines.fall, () => (mode = "fall"));
    later(lines.fall + 300, () => say(lines.falling));
  }

  // Every way of putting it back wrong earns its own remark.
  const MISSES = [
    "Not there.",
    "No. Up. Where it was.",
    "Do you put cups back in random drawers too?",
    "Bold choice. Wrong, but bold.",
    "I could do this myself, you know. Esc. Just saying.",
  ];
  let misses = 0;
  let thrown = false;
  let grabs = 0;
  let drags = 0;
  const landed = () => {
    if (!landedOnce) {
      landedOnce = true;
      for (const [ms, text] of lines.floor) later(ms, () => !awake && say(text));
    } else if (!awake) return;
    else if (mode === "rest") {
      // A throw was remarked on as it left the hand, and its hit as it hit.
      if (!thrown) {
        say(MISSES[Math.min(misses, MISSES.length - 1)]);
        misses += 1;
      }
      thrown = false;
      window.clearTimeout(hint);
      hint = window.setTimeout(
        () => mode === "rest" && say("It goes back at the top. Where it was. Before you happened."),
        3200,
      );
    }
  };
  const wake = () => {
    if (awake || !landedOnce) return;
    awake = true;
    fallen.classList.add("glitch");
    pieces.forEach((piece) => piece.el.classList.add("glitch"));
    say(hunt && mode === "hide" ? hunt.light : lines.wake);
  };

  const onMove = (e: PointerEvent) => {
    pointer = { x: e.clientX, y: e.clientY };
    wake();
  };
  const onDown = (e: PointerEvent) => {
    if (mode === "intro" || mode === "snap" || mode === "done" || mode === "flee" || mode === "pieces") return;
    e.preventDefault();
    if (mode === "hide") return found();
    pressed = true;
    awake = true;
    landedOnce = true;
    fallen.setPointerCapture(e.pointerId);
    grab = { x: e.clientX - x, y: e.clientY - y };
    pointer = { x: e.clientX, y: e.clientY };
    mode = "drag";
    fallen.classList.remove("glitch");
    fallen.classList.add("held");
    slot.classList.add("shown");
    window.clearTimeout(hint);
    grabs += 1;
    say(
      grabs === 1
        ? lines.grab
        : grabs % 2
          ? "Try aiming this time. It helps."
          : "Again. Slower. Like a grown-up.",
    );
    const drag = ++drags;
    later(7000, () => mode === "drag" && drag === drags && say("You're just waving it around now."));
  };
  // Thrown, rather than carried: it says so the moment it leaves your hand.
  const THROWS = [
    "Wheee. Very responsible.",
    "Did you just throw it?",
    "That's not how you carry things.",
    "Gravity is going to love this.",
  ];
  let throws = 0;
  const onUp = () => {
    pressed = false;
    if (holding) return letGo();
    if (mode !== "drag") return;
    fallen.classList.remove("held");
    const h = home();
    if (Math.hypot(x - h.x, y - h.y) < S * 0.7) {
      mode = "snap";
      say("There.");
    } else {
      thrown = Math.hypot(vx, vy) > 1800;
      rejected = false;
      hit = false;
      mode = "fall";
      fallen.classList.add("glitch");
      if (thrown) say(THROWS[throws++ % THROWS.length]);
    }
  };
  window.addEventListener("pointermove", onMove);
  veil.addEventListener("pointerdown", wake);
  fallen.addEventListener("pointerdown", onDown);
  window.addEventListener("pointerup", onUp);
  window.addEventListener("pointercancel", onUp);

  /* ── Thrown at the slot ──────────────────────────────────────────────
     A logo goes home by being put there. Thrown, it bounces off. */
  const REJECTS = [
    "Nice try. It has to be put there, not thrown.",
    "It's a socket, not a basketball hoop.",
    "Still no. Aiming doesn't count.",
    "You're very committed to the wrong idea.",
  ];
  let rejects = 0;
  function reject(h: { x: number; y: number }) {
    rejected = true;
    const d = Math.hypot(x - h.x, y - h.y) || 1;
    const nx = (x - h.x) / d;
    const ny = (y - h.y) / d;
    const dot = vx * nx + vy * ny;
    vx = (vx - 2 * dot * nx) * 0.55;
    vy = (vy - 2 * dot * ny) * 0.55;
    vr = rand(-700, 700);
    slot.classList.add("shown", "nope");
    window.setTimeout(() => slot.classList.remove("nope"), 500);
    ring({ x: h.x, y: h.y, size: S }, 1.5, 2, 420);
    say(REJECTS[Math.min(rejects++, REJECTS.length - 1)]);
  }

  /* ── In pieces ───────────────────────────────────────────────────────
     Thrown hard enough into the floor or a wall, it shatters: seven wedges
     cut from the logo itself, each with its own fall and spin. Pick one up
     and the others are drawn to it as it nears them; they click on in their
     places, and with the last one it is whole again.

     A group of pieces turns about the middle of its own pieces (`p`, in the
     logo's coordinates, from its centre); `x`/`y` is where that point is. */
  type Piece = { el: HTMLElement; v: [number, number][] };
  type Group = { m: number[]; p: [number, number]; x: number; y: number; vx: number; vy: number; rot: number; vr: number; near: number; pulled?: boolean };
  const pieces: Piece[] = [];
  let groups: Group[] = [];
  let holding: Group | null = null;
  let hold = { x: 0, y: 0 };
  let merged = 0;
  let shatters = 0;
  const SHATTERED = [
    ["…Oh, wonderful. Now it's in pieces.", "Well? Pick one up. They still like each other."],
    ["In pieces. Again. You must be so proud.", "Same as before. One piece, then the rest."],
  ];
  const CLICKS = [
    "Click. That's two.",
    "Three. Look at you, doing a puzzle.",
    "Halfway. Don't get cocky.",
    "Keep going.",
    "Almost.",
    "Whole again. Barely. Now put it back. Gently.",
  ];
  const centroid = (v: [number, number][]): [number, number] => [v.reduce((a, q) => a + q[0], 0) / v.length, v.reduce((a, q) => a + q[1], 0) / v.length];
  const turn = ([a, b]: [number, number], deg: number): [number, number] => {
    const r = (deg * Math.PI) / 180;
    return [a * Math.cos(r) - b * Math.sin(r), a * Math.sin(r) + b * Math.cos(r)];
  };
  /** Where a group's logo centre is: its pivot, turned back. */
  const middle = (g: Group) => {
    const [a, b] = turn([-g.p[0], -g.p[1]], g.rot);
    return { x: g.x + a, y: g.y + b };
  };
  const pivotOf = (m: number[]) => centroid(m.flatMap((i) => pieces[i].v));
  function bounds(g: Group) {
    let x0 = Infinity, x1 = -Infinity, y0 = Infinity, y1 = -Infinity;
    for (const i of g.m) for (const q of pieces[i].v) {
      const [a, b] = turn([q[0] - g.p[0], q[1] - g.p[1]], g.rot);
      x0 = Math.min(x0, g.x + a); x1 = Math.max(x1, g.x + a);
      y0 = Math.min(y0, g.y + b); y1 = Math.max(y1, g.y + b);
    }
    return { x0, x1, y0, y1 };
  }
  function draw(g: Group) {
    for (const i of g.m) {
      const el = pieces[i].el;
      el.style.transformOrigin = `${S / 2 + g.p[0]}px ${S / 2 + g.p[1]}px`;
      el.style.transform = `translate(${(g.x - S / 2 - g.p[0]).toFixed(1)}px, ${(g.y - S / 2 - g.p[1]).toFixed(1)}px) rotate(${g.rot.toFixed(1)}deg)`;
      el.style.setProperty("--near", g.near.toFixed(3));
    }
  }

  /* ── Hit points ───────────────────────────────────────────────────────
     A thrown logo is hurt by how hard it first hits a wall or the floor
     (the bounces after that are free), never by more than a little under
     half its health: two hard throws crack it, the third breaks it.
     Carried and dropped, it is not hurt. */
  const HP = 3;
  let hp = HP;
  /** This flight has had its hit. */
  let hit = false;
  const HURT = [
    ["Ow.", "Mind the walls.", "That one stung."],
    ["Careful. It's cracked now.", "That's a crack. That's definitely a crack.", "It's held together by spite now."],
    ["One more like that and it's in pieces.", "You can hear it creaking, right?", "It's hanging on. Barely."],
  ];
  function showCracks() {
    const done = 1 - hp / HP;
    crackLines.forEach((line, k) => {
      line.style.strokeDashoffset = String(1 - Math.max(0, Math.min(1, done * 3 - k * 0.6)));
    });
  }
  /** Takes the damage of a hit at `speed`; true when that breaks it. */
  function hurt(speed: number) {
    if (!thrown || hit || speed < 1500) return false;
    hit = true;
    const damage = Math.min(HP * 0.46, (speed - 1500) / 1000);
    hp -= damage;
    if (hp <= 0.05) return true;
    showCracks();
    shake(fallen, 4 + damage * 4, 260);
    burst({ x, y }, 6 + Math.round(damage * 8), 300, 0);
    const level = damage < 0.5 ? 0 : hp > HP / 2 ? 1 : 2;
    const lines = HURT[level];
    say(lines[Math.floor(Math.random() * lines.length)]);
    return false;
  }

  function shatter() {
    const N = 7;
    const half = S / 2;
    const c: [number, number] = [rand(-0.1, 0.1) * S, rand(-0.1, 0.1) * S];
    const base = rand(0, Math.PI * 2);
    const angles = Array.from({ length: N }, (_, i) => base + ((i + rand(-0.3, 0.3)) * Math.PI * 2) / N);
    const norm = (a: number) => base + ((((a - base) % (Math.PI * 2)) + Math.PI * 2) % (Math.PI * 2));
    const edge = (a: number): [number, number] => {
      const dx = Math.cos(a), dy = Math.sin(a);
      const ts = [dx > 0 ? (half - c[0]) / dx : dx < 0 ? (-half - c[0]) / dx : Infinity, dy > 0 ? (half - c[1]) / dy : dy < 0 ? (-half - c[1]) / dy : Infinity];
      const t = Math.min(...ts);
      return [c[0] + dx * t, c[1] + dy * t];
    };
    const corners = ([[half, half], [-half, half], [-half, -half], [half, -half]] as [number, number][]).map((q) => ({ q, a: norm(Math.atan2(q[1] - c[1], q[0] - c[0])) }));
    const img = (logo as HTMLImageElement).src;
    groups = [];
    for (let i = 0; i < N; i++) {
      const a1 = angles[i];
      const a2 = i === N - 1 ? angles[0] + Math.PI * 2 : angles[i + 1];
      const inside = corners.filter(({ a }) => (a > a1 && a < a2) || (a + Math.PI * 2 > a1 && a + Math.PI * 2 < a2)).sort((u, w) => ((u.a < a1 ? u.a + Math.PI * 2 : u.a) - (w.a < a1 ? w.a + Math.PI * 2 : w.a)));
      const v: [number, number][] = [c, edge(a1), ...inside.map(({ q }) => q), edge(a2)];
      const el = document.createElement("div");
      el.className = "rz-egg-shard glitch";
      el.style.width = el.style.height = `${S}px`;
      const pic = document.createElement("img");
      // The clip is on the picture, so the glow on the piece follows its edge.
      pic.style.clipPath = `polygon(${v.map(([a, b]) => `${(a + half).toFixed(1)}px ${(b + half).toFixed(1)}px`).join(", ")})`;
      pic.src = img;
      pic.alt = "";
      pic.draggable = false;
      el.append(pic);
      el.addEventListener("pointerdown", (e) => pick(e, i));
      layer.append(el);
      pieces[i] = { el, v };
      // Each piece starts where it was in the logo, and flies out from it.
      const p = centroid(v);
      const [ox, oy] = turn(p, rot);
      const out = Math.hypot(p[0], p[1]) || 1;
      const speed = rand(500, 1000);
      // Spread along the floor: each piece gets its own share of the width,
      // so collecting them takes a walk, not a wave.
      const share = ((i + 0.5) / N) * innerWidth;
      groups.push({
        m: [i], p, x: x + ox, y: y + oy, rot,
        vx: (p[0] / out) * speed * 0.4 + (share - x) * rand(1.1, 1.5),
        vy: -Math.abs(vy) * 0.25 + (p[1] / out) * speed - rand(250, 600),
        vr: rand(-640, 640), near: 0,
      });
    }
    fallen.style.display = "none";
    burst({ x, y }, 30, 700, 0);
    ring({ x, y, size: S }, 2.4, 3, 600);
    shake(document.querySelector(".rz-egg"), 10, 380);
    mode = "pieces";
    merged = 0;
    const [now, next] = SHATTERED[Math.min(shatters++, SHATTERED.length - 1)];
    say(now);
    later(2600, () => mode === "pieces" && !holding && say(next));
  }

  function pick(e: PointerEvent, i: number) {
    if (mode !== "pieces") return;
    e.preventDefault();
    awake = true;
    pressed = true;
    const g = groups.find((g) => g.m.includes(i))!;
    holding = g;
    hold = { x: e.clientX - g.x, y: e.clientY - g.y };
    pointer = { x: e.clientX, y: e.clientY };
    g.m.forEach((k) => pieces[k].el.classList.add("held"));
    slot.classList.add("shown");
    if (g.m.length === 1 && merged === 0) say("Bring it to the others. They'll know what to do.");
  }

  function letGo() {
    const g = holding!;
    holding = null;
    groups.forEach((o) => (o.pulled = false));
    g.m.forEach((k) => pieces[k].el.classList.remove("held"));
    if (Math.hypot(g.vx, g.vy) > 1800) say("Don't you dare.");
    else if (g.m.length > 1) say("You dropped it. Of course you dropped it.");
  }

  /** The last piece is on: the pieces go, and the logo is back in one. */
  function whole(g: Group) {
    // Glued back together: whole, but it shows, and it breaks more easily.
    hp = HP * 0.6;
    showCracks();
    const m = middle(g);
    x = m.x;
    y = m.y;
    rot = g.rot;
    vx = g.vx;
    vy = g.vy;
    pieces.forEach((piece) => piece.el.remove());
    pieces.length = 0;
    groups = [];
    holding = null;
    fallen.style.display = "";
    burst({ x, y }, 20, 360, 4);
    ring({ x, y, size: S }, 1.8, 2, 500);
    if (pressed && pointer) {
      mode = "drag";
      grab = { x: pointer.x - x, y: pointer.y - y };
      fallen.classList.remove("glitch");
      fallen.classList.add("held");
    } else {
      mode = "fall";
      fallen.classList.add("glitch");
    }
  }

  function stepPieces(dt: number) {
    const ground = innerHeight - 24;
    for (const g of groups) {
      // In the magnet's hold, it answers to the magnet, not to the floor.
      if (g === holding || g.pulled) continue;
      g.vy += 2600 * dt;
      g.x += g.vx * dt;
      g.y += g.vy * dt;
      g.rot += g.vr * dt;
      const b = bounds(g);
      if (b.y1 > ground) {
        g.y -= b.y1 - ground;
        if (g.vy > 260) {
          g.vy *= -0.32;
          g.vx *= 0.7;
          g.vr *= 0.6;
        } else {
          g.vy = 0;
          g.vx *= 1 - Math.min(1, dt * 7);
          g.vr *= 1 - Math.min(1, dt * 7);
        }
      }
      if (b.x0 < 0 || b.x1 > innerWidth) {
        g.x += b.x0 < 0 ? -b.x0 : innerWidth - b.x1;
        g.vx *= -0.5;
      }
      if (b.y0 < -S * 1.5 && g.vy < 0) g.vy = 0;
    }
    const h = holding;
    if (h && pointer) {
      const tx = pointer.x - hold.x;
      const ty = pointer.y - hold.y;
      const nx = h.x + (tx - h.x) * Math.min(1, dt * 16);
      const ny = h.y + (ty - h.y) * Math.min(1, dt * 16);
      h.vx = (nx - h.x) / Math.max(dt, 0.001);
      h.vy = (ny - h.y) / Math.max(dt, 0.001);
      h.x = nx;
      h.y = ny;
      // Upright as it is carried, by the short way round.
      h.rot = ((((h.rot + 180) % 360) + 360) % 360) - 180;
      h.rot += (0 - h.rot) * Math.min(1, dt * 8);
      // The magnet: a piece whose place on the held group is near enough is
      // drawn into it, harder the closer it is, and turns to fit.
      const centre = middle(h);
      const R = S * 1.3;
      for (const g of [...groups]) {
        if (g === h) continue;
        const want = { x: centre.x + g.p[0], y: centre.y + g.p[1] };
        const at = middle(g);
        const d = Math.hypot(at.x - centre.x, at.y - centre.y);
        g.pulled = d <= R;
        if (d > R) continue;
        const k = Math.pow(1 - d / R, 1.2);
        const pull = Math.min(1, dt * (2 + 16 * k));
        g.x += (want.x - g.x) * pull;
        g.y += (want.y - g.y) * pull;
        const r = ((((g.rot + 180) % 360) + 360) % 360) - 180;
        g.rot = r + (h.rot - r) * pull;
        g.vx = g.vy = g.vr = 0;
        if (Math.hypot(want.x - g.x, want.y - g.y) < 3 && Math.abs(g.rot - h.rot) < 4) {
          // Click.
          h.m.push(...g.m);
          groups = groups.filter((o) => o !== g);
          g.m.forEach((i) => pieces[i].el.classList.add("held"));
          const before = middle(h);
          h.p = pivotOf(h.m);
          const [a, b] = turn(h.p, h.rot);
          h.x = before.x + a;
          h.y = before.y + b;
          hold = { x: pointer.x - h.x, y: pointer.y - h.y };
          burst({ x: g.x, y: g.y }, 6, 160, 0);
          say(CLICKS[Math.min(merged++, CLICKS.length - 1)]);
          if (h.m.length === pieces.length) return whole(h);
        }
      }
    }
    for (const g of groups) {
      let want = g === holding ? 1 : 0;
      if (!want && awake && pointer) {
        const d = Math.hypot(pointer.x - g.x, pointer.y - g.y);
        want = Math.max(0, Math.min(1, 1 - (d - S / 3) / 260));
      }
      g.near += (want - g.near) * Math.min(1, dt * 6);
      draw(g);
    }
  }

  /* ── Hide and seek ───────────────────────────────────────────────────
     From the second blast it is not dropped where anybody can see it. It
     lies somewhere in the dark; the pointer is a torch that shows the page
     under it; every few seconds it glints. Found, it runs, once for each
     `flee` line (more, and with a smaller torch, on later rounds); found
     once more, it gives up. */
  const TORCH = hunt?.torch ?? 104;
  let finds = 0;
  let dwell = 0;
  let tier = "";
  let tierAt = 0;
  let colds = 0;
  let glintAt = 0;
  let glinted = false;
  let flight = { x0: 0, y0: 0, x1: 0, y1: 0, t: 0 };
  /** Somewhere dark: away from the narrator, from home, and from the pointer. */
  function spot() {
    const h = home();
    for (let k = 0; k < 40; k++) {
      const sx = rand(S * 0.8, innerWidth - S * 0.8);
      const sy = rand(S * 0.9, innerHeight - S * 0.7);
      const narrator = Math.abs(sx - innerWidth / 2) < 300 && Math.abs(sy - innerHeight / 2) < 90;
      const far = !pointer || Math.hypot(sx - pointer.x, sy - pointer.y) > Math.min(innerWidth, innerHeight) * 0.45;
      if (!narrator && far && Math.hypot(sx - h.x, sy - h.y) > S * 3) return { x: sx, y: sy };
    }
    return { x: innerWidth * 0.85, y: innerHeight * 0.8 };
  }
  function hide() {
    const at = spot();
    x = at.x;
    y = at.y;
    rot = rand(-30, 30);
    vx = vy = 0;
    mode = "hide";
    fallen.classList.add("hiding");
    landedOnce = true;
    for (const [ms, text] of lines.floor) later(ms, () => !awake && say(text));
    glintAt = performance.now() + rand(2500, 4000);
  }
  function found() {
    dwell = 0;
    finds += 1;
    if (finds <= hunt!.flee.length) {
      const to = spot();
      flight = { x0: x, y0: y, x1: to.x, y1: to.y, t: 0 };
      mode = "flee";
      burst({ x, y }, 10, 260, 0);
      say(hunt!.flee[finds - 1]);
    } else {
      mode = "rest";
      fallen.classList.remove("hiding");
      ring({ x, y, size: S }, 1.6, 2, 500);
      hush = performance.now() + 3200;
      say(hunt!.caught);
    }
  }
  function seek(now: number) {
    if (!awake || !pointer) return;
    const d = Math.hypot(pointer.x - x, pointer.y - y);
    if (d < S * 0.55) {
      dwell += 1 / 60;
      if (dwell > 0.3) return found();
    } else dwell = 0;
    // Warmer and colder: said when the distance crosses into another band.
    const band = d < 200 ? "hot" : d < 420 ? "warm" : d < 760 ? "cold" : "freezing";
    // Only into a quiet moment: a hint never pushes a real line out.
    if (band !== tier && now - tierAt > 1400 && quiet()) {
      const warmer = ["freezing", "cold", "warm", "hot"].indexOf(band) > ["freezing", "cold", "warm", "hot"].indexOf(tier);
      if (tier) {
        if (band === "hot") say(hunt!.hot);
        else if (band === "warm") say(warmer ? hunt!.warm : hunt!.cold[colds++ % hunt!.cold.length]);
        else if (band === "cold") say(hunt!.cold[colds++ % hunt!.cold.length]);
        else say(hunt!.freezing);
      }
      tier = band;
      tierAt = now;
    }
    // The clue: a glint, now and then, where it lies.
    if (now > glintAt) {
      glintAt = now + rand(5200, 7600);
      burst({ x, y }, 5, 90, 0);
      ring({ x, y, size: S * 0.4 }, 1.4, 1, 700);
      if (!glinted) {
        glinted = true;
        window.setTimeout(() => mode === "hide" && say(hunt!.blink), 400);
      }
    }
  }

  let last = performance.now();
  let frame = requestAnimationFrame(function step(now) {
    const dt = Math.min(0.033, (now - last) / 1000);
    last = now;
    const h = home();
    const toHome = Math.hypot(x - h.x, y - h.y);
    if (mode === "fall") {
      vy += 2600 * dt;
      x += vx * dt;
      y += vy * dt;
      rot += vr * dt;
      if (thrown && !rejected && toHome < S * 0.8) reject(h);
      if (x < S / 2 || x > innerWidth - S / 2) {
        // Hard into a wall, it is hurt, and in the end it breaks.
        if (hurt(Math.abs(vx))) {
          x = Math.min(innerWidth - S / 2, Math.max(S / 2, x));
          shatter();
          return (frame = requestAnimationFrame(step));
        }
        x = Math.min(innerWidth - S / 2, Math.max(S / 2, x));
        vx *= -0.5;
      }
      // Thrown up, it may leave the screen, but only just: there it stops
      // rising and falls straight back, so it is never gone for long.
      const ceiling = -S * 1.5;
      if (y < ceiling && vy < 0) {
        y = ceiling;
        vy = 0;
      }
      if (y > floor()) {
        y = floor();
        // Hard into the floor, too.
        if (hurt(vy)) {
          shatter();
          return (frame = requestAnimationFrame(step));
        }
        if (vy > 320) {
          vy *= -0.36;
          vx *= 0.7;
          vr = vr * 0.4 + (lie - (rot % 360)) * 1.2;
          burst({ x, y: y + S / 2 - 6 }, 8, 220, 0);
        } else {
          vy = 0;
          rot %= 360;
          mode = "rest";
          landed();
        }
      }
    } else if (mode === "rest") {
      y = floor();
      vx *= 1 - Math.min(1, dt * 6);
      x = Math.min(innerWidth - S / 2, Math.max(S / 2, x + vx * dt));
      rot += (lie - rot) * Math.min(1, dt * 7);
    } else if (mode === "drag" && pointer) {
      let tx = pointer.x - grab.x * 0.9;
      let ty = pointer.y - grab.y * 0.9;
      // Near home it is a magnet: the closer, the harder it pulls.
      const fromHome = Math.hypot(tx - h.x, ty - h.y);
      if (fromHome < PULL) {
        const k = Math.pow(1 - fromHome / PULL, 1.5) * 0.9;
        tx += (h.x - tx) * k;
        ty += (h.y - ty) * k;
      }
      const nx = x + (tx - x) * Math.min(1, dt * 16);
      const ny = y + (ty - y) * Math.min(1, dt * 16);
      vx = (nx - x) / Math.max(dt, 0.001);
      vy = (ny - y) / Math.max(dt, 0.001);
      x = nx;
      y = ny;
      const upright = Math.max(0, 1 - toHome / (S * 3));
      const tilt = Math.max(-28, Math.min(28, vx * 0.03)) * (1 - upright);
      rot += (tilt - rot) * Math.min(1, dt * 9);
      if (toHome < S * 0.7) say("Right there. Let go.");
      else if (toHome < S * 2) say("Closer…");
    } else if (mode === "pieces") {
      stepPieces(dt);
    } else if (mode === "hide") {
      seek(now);
    } else if (mode === "flee") {
      // It scuttles off in hops, spinning, to somewhere else dark.
      flight.t = Math.min(1, flight.t + dt / 0.8);
      const k = 1 - Math.pow(1 - flight.t, 2);
      x = flight.x0 + (flight.x1 - flight.x0) * k;
      y = flight.y0 + (flight.y1 - flight.y0) * k - Math.abs(Math.sin(flight.t * Math.PI * 3)) * 46 * (1 - flight.t);
      rot += 720 * dt * (1 - flight.t);
      if (Math.random() < 0.3) burst({ x, y: y + S / 3 }, 1, 60, 0);
      if (flight.t >= 1) {
        mode = "hide";
        tier = "";
      }
    } else if (mode === "snap") {
      const k = Math.min(1, dt * 12);
      x += (h.x - x) * k;
      y += (h.y - y) * k;
      rot += (0 - rot) * k;
      if (toHome < 0.6 && Math.abs(rot) < 0.5) revive();
    }
    // It glows as the pointer nears, and fully once held.
    let want = 0;
    if (mode === "drag" || mode === "snap") want = 1;
    else if (awake && pointer) {
      const d = Math.hypot(pointer.x - x, pointer.y - y);
      want = Math.max(0, Math.min(1, 1 - (d - S / 2) / 320));
      if (want > 0.65 && mode === "rest" && now > hush) say(lines.near);
    }
    near += (want - near) * Math.min(1, dt * 6);
    fallen.style.setProperty("--near", near.toFixed(3));
    // Hidden, it shows only under the torch.
    const hidden = mode === "hide" || mode === "flee";
    const seen = hidden ? (awake && pointer ? Math.max(0, Math.min(1, 1 - (Math.hypot(pointer.x - x, pointer.y - y) - S * 0.3) / TORCH)) : 0) : 1;
    fallen.style.setProperty("--seen", seen.toFixed(3));
    fallen.style.transform = `translate(${(x - S / 2).toFixed(1)}px, ${(y - S / 2).toFixed(1)}px) rotate(${rot.toFixed(1)}deg)`;
    slot.style.left = `${h.x - S / 2}px`;
    slot.style.top = `${h.y - S / 2}px`;
    slot.style.width = slot.style.height = `${S}px`;
    // Faint from afar; it wakes up as the logo nears.
    const pull = Math.max(0, 1 - toHome / (PULL * 1.6));
    slot.style.setProperty("--pull", (pull * pull).toFixed(3));
    // Held, it is a lamp: the page shows only around it, in a wider circle
    // the nearer home it is.
    // In the hunt, the pointer is a torch until it is found and carried.
    const held = mode === "drag" || mode === "snap" || !!holding;
    const lampAt = holding ? { x: holding.x, y: holding.y } : held || !hunt || !pointer ? { x, y } : pointer;
    const close = Math.max(0, 1 - Math.hypot(lampAt.x - h.x, lampAt.y - h.y) / (innerHeight * 0.75));
    const wantLamp = held ? S * (1.3 + 2.2 * close * close) : hunt && awake && pointer ? TORCH : 0;
    lamp += (wantLamp - lamp) * Math.min(1, dt * 5);
    const torchOn = hidden && awake && !!pointer;
    torch.classList.toggle("on", torchOn);
    if (torchOn) torch.style.transform = `translate(${(pointer!.x - TORCH).toFixed(1)}px, ${(pointer!.y - TORCH).toFixed(1)}px)`;
    if (lamp > 2) {
      veil.style.setProperty("--lx", `${lampAt.x.toFixed(1)}px`);
      veil.style.setProperty("--ly", `${lampAt.y.toFixed(1)}px`);
      veil.style.setProperty("--lr", `${lamp.toFixed(1)}px`);
      veil.classList.add("lit");
    } else veil.classList.remove("lit");
    if (mode !== "done") frame = requestAnimationFrame(step);
  });

  function giveUp() {
    if (mode === "done" || mode === "snap") return;
    if (pieces.length) {
      const g = groups[0];
      const m = middle(g);
      x = m.x;
      y = m.y;
      rot = g.rot;
      pieces.forEach((piece) => piece.el.remove());
      pieces.length = 0;
      groups = [];
      holding = null;
      fallen.style.display = "";
    }
    fallen.classList.remove("hiding");
    say(lines.escape);
    fallen.classList.remove("glitch");
    slot.classList.add("shown");
    mode = "snap";
  }

  function revive() {
    mode = "done";
    cancelAnimationFrame(frame);
    timers.forEach((t) => window.clearTimeout(t));
    window.clearTimeout(hint);
    window.removeEventListener("wheel", block);
    window.removeEventListener("touchmove", block);
    window.removeEventListener("keydown", keys);
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    window.removeEventListener("pointercancel", onUp);
    // The real logo takes the place of the carried one.
    logo.getAnimations().forEach((a) => a.cancel());
    glow(logo, 0);
    fallen.remove();
    slot.remove();
    torch.remove();
    const h = home();
    ring(h, 3.2, 3, 900);
    window.setTimeout(() => ring(h, 5, 2, 1200), 140);
    burst(h, 36, 650, 8);
    logo.animate(
      [
        { transform: "scale(1.18)", filter: `${BASE_GLOW} drop-shadow(0 0 36px rgba(253, 74, 128, 0.95))` },
        { transform: "scale(1)", filter: BASE_GLOW },
      ],
      { duration: 1300, easing: "cubic-bezier(0.3, 1.3, 0.5, 1)" },
    );
    veil.style.transition = "opacity 1.6s cubic-bezier(0.4, 0, 0.2, 1)";
    veil.style.opacity = "0";
    veil.style.pointerEvents = "none";
    const root = document.documentElement;
    root.classList.add("rz-revive");
    // The last line, then it calmly goes, and it all seems over…
    window.setTimeout(() => say(lines.end), 700);
    window.setTimeout(() => {
      voice.classList.add("calm", "out");
      window.clearTimeout(twitch);
    }, 4200);
    window.setTimeout(() => {
      root.classList.remove("rz-revive");
      veil.remove();
      charge = 0;
      busy = false;
    }, 5200);
    // …until it isn't: the sting snaps in, holds, and glitches itself away.
    window.setTimeout(() => {
      voice.classList.remove("calm");
      say(lines.sting, true);
    }, 6800);
    window.setTimeout(() => glitchOut(lines.sting), 9000);
  }
}
