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
 * `end` is the calm last line; after a quiet beat, `sting` snaps in.
 */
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
      [4400, "It was fine. It was right there. You just couldn't leave it alone."],
      [8400, "No. I'm not doing the speech again."],
    ],
    fall: 10600,
    falling: "And there it goes. Again.",
    floor: [
      [700, "You know where it goes. Pick it up yourself."],
      [5200, "I can wait. I have literally nothing else to do."],
    ],
    wake: "Yes, yes. It's flickering. Shocking.",
    near: "You've done this before. Don't make it weird.",
    grab: "Same place as last time. Try to keep up.",
    end: "There. Happy now?",
    sting: "…I'm still watching you.",
    escape: "Giving up already? Typical.",
  },
  {
    intro: [
      [1200, "Seriously?"],
      [2800, "Some people collect stamps. You break logos."],
      [6400, "I'm not even angry. I'm just… tired."],
    ],
    fall: 8800,
    falling: "Here it comes. You know the drill.",
    floor: [
      [700, "Go on. You're clearly the expert now."],
      [5200, "Any day now."],
    ],
    wake: "It flickers. You know. We all know.",
    near: "Pick it up, put it back, go read the docs.",
    grab: "Top of the page. Like the last few hundred times.",
    end: "Fixed. Again. Go read the docs or something.",
    sting: "…I never stop watching.",
    escape: "Fine. I'll fix it. I always fix it.",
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
  const say = (text: string, instant = false) => {
    if (text === line) return;
    line = text;
    const id = ++said;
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

  const fallen = document.createElement("div");
  fallen.className = "rz-egg-fallen";
  fallen.style.width = fallen.style.height = `${S}px`;
  const img = document.createElement("img");
  img.src = (logo as HTMLImageElement).src;
  img.alt = "";
  img.draggable = false;
  fallen.append(img);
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

  type Mode = "intro" | "fall" | "rest" | "drag" | "snap" | "done";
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
  const floor = () => innerHeight - S / 2 - 24;
  const timers: number[] = [];
  const later = (ms: number, fn: () => void) => timers.push(window.setTimeout(fn, ms));

  // The narrator. Not a fan.
  for (const [ms, text] of lines.intro) later(ms, () => say(text));
  later(lines.fall, () => (mode = "fall"));
  later(lines.fall + 300, () => say(lines.falling));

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
      if (thrown) say("Did you just throw it? Really?");
      else say(MISSES[Math.min(misses, MISSES.length - 1)]);
      misses += 1;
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
    say(lines.wake);
  };

  const onMove = (e: PointerEvent) => {
    pointer = { x: e.clientX, y: e.clientY };
    wake();
  };
  const onDown = (e: PointerEvent) => {
    if (mode === "intro" || mode === "snap" || mode === "done") return;
    e.preventDefault();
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
  const onUp = () => {
    if (mode !== "drag") return;
    fallen.classList.remove("held");
    const h = home();
    if (Math.hypot(x - h.x, y - h.y) < S * 0.7) {
      mode = "snap";
      say("There.");
    } else {
      thrown = Math.hypot(vx, vy) > 1800;
      mode = "fall";
      fallen.classList.add("glitch");
    }
  };
  window.addEventListener("pointermove", onMove);
  veil.addEventListener("pointerdown", wake);
  fallen.addEventListener("pointerdown", onDown);
  fallen.addEventListener("pointerup", onUp);
  fallen.addEventListener("pointercancel", onUp);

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
      if (x < S / 2 || x > innerWidth - S / 2) {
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
      if (want > 0.65 && mode === "rest") say(lines.near);
    }
    near += (want - near) * Math.min(1, dt * 6);
    fallen.style.setProperty("--near", near.toFixed(3));
    fallen.style.transform = `translate(${(x - S / 2).toFixed(1)}px, ${(y - S / 2).toFixed(1)}px) rotate(${rot.toFixed(1)}deg)`;
    slot.style.left = `${h.x - S / 2}px`;
    slot.style.top = `${h.y - S / 2}px`;
    slot.style.width = slot.style.height = `${S}px`;
    // Faint from afar; it wakes up as the logo nears.
    const pull = Math.max(0, 1 - toHome / (PULL * 1.6));
    slot.style.setProperty("--pull", (pull * pull).toFixed(3));
    // Held, it is a lamp: the page shows only around it, in a wider circle
    // the nearer home it is.
    const held = mode === "drag" || mode === "snap";
    const close = Math.max(0, 1 - toHome / (innerHeight * 0.75));
    const wantLamp = held ? S * (1.3 + 2.2 * close * close) : 0;
    lamp += (wantLamp - lamp) * Math.min(1, dt * 5);
    if (lamp > 2) {
      veil.style.setProperty("--lx", `${x.toFixed(1)}px`);
      veil.style.setProperty("--ly", `${y.toFixed(1)}px`);
      veil.style.setProperty("--lr", `${lamp.toFixed(1)}px`);
      veil.classList.add("lit");
    } else veil.classList.remove("lit");
    if (mode !== "done") frame = requestAnimationFrame(step);
  });

  function giveUp() {
    if (mode === "done" || mode === "snap") return;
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
    // The real logo takes the place of the carried one.
    logo.getAnimations().forEach((a) => a.cancel());
    glow(logo, 0);
    fallen.remove();
    slot.remove();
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
