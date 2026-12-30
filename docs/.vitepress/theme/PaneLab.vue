<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from "vue";
import { withBase } from "vitepress";

/**
 * "First five minutes": the starter keys beside a small rozi that answers
 * them. Focus the diagram and press the real keys - `Ctrl+B`, then a key, or
 * the key with `Alt` - or click a row of the list. Until the visitor touches
 * it, it plays the keys itself while it is on screen.
 *
 * It is a diagram of rozi, drawn in the frames of the other diagrams on the
 * page, and it models only what the list names: a new pane splits the focused
 * one along its longer side (Dwindle, the default layout), focus moves to the
 * nearest pane in a direction, `f` fills the workspace with the focused pane,
 * `t` floats it, `Alt`-drag or `Ctrl+B` then drag moves a pane (a tiled one
 * lands beside the pane it is dropped on, on the nearest side, as in
 * `drop_tiled_pane_at`), each workspace keeps its own panes and slides in a
 * whole width the way rozi switches them, an empty workspace shows rozi's
 * empty card, and `d` leaves the session running. The top bar, the PREFIX
 * mark, the key hint after a pause, and the command palette follow rozi's own
 * (see the which-key capture in docs/getting-started.md).
 *
 * The stage has a fixed aspect ratio and everything in it is positioned
 * inside it, so nothing it does moves the page.
 */

type Leaf = { id: number };
type Split = { side: boolean; a: Tree; b: Tree };
type Tree = Leaf | Split;
type Rect = { x: number; y: number; w: number; h: number };
type Space = {
  tree: Tree | null;
  floating: number[];
  /** Where each floating pane sits; it keeps its place while it floats. */
  spots: Record<number, Rect>;
  focus: number | null;
  full: boolean;
  tiled: number | null;
};
type Act = "split" | "focus" | "full" | "float" | "drag" | "ws" | "close" | "palette" | "help" | "detach";
/** A pane being moved with the mouse: where it started, where the pointer has
 * taken it, and for a tiled one, the pane it would land beside if let go. */
type Drag = {
  id: number;
  float: boolean;
  from: Rect;
  at: Rect;
  pointer: [number, number];
  target: { id: number; side: boolean; first: boolean } | null;
};
type Dir = "h" | "j" | "k" | "l";

const PROGRAMS = [
  ["shell", "~/src/app ❯"],
  ["nvim", "src/main.rs  12,4"],
  ["cargo test", "running 48 tests"],
  ["claude", "● Working on the parser…"],
  ["lazygit", "main ↑2  3 files changed"],
  ["btop", "cpu ▂▃▅▃▂▆▃  mem 41%"],
];
const MAX_PANES = 6;
/** The stage's shape, for picking a split's direction the way Dwindle does:
 * a wide tile splits side by side, a tall one top and bottom. */
const shape = { w: 16, h: 10 };

const KEYS: { key: string; alt: string; what: string; act: Act }[] = [
  { key: "Enter", alt: "Alt+Enter", what: "Open another pane", act: "split" },
  { key: "h j k l", alt: "Alt+H…L", what: "Move focus by direction", act: "focus" },
  { key: "f", alt: "Alt+F", what: "Fullscreen the focused pane", act: "full" },
  { key: "t", alt: "Alt+T", what: "Float the pane on top", act: "float" },
  { key: "drag", alt: "Alt+drag", what: "Move a pane with the mouse", act: "drag" },
  { key: "1…9", alt: "Alt+1…9", what: "Jump to a workspace", act: "ws" },
  { key: "w", alt: "Alt+W", what: "Close the pane", act: "close" },
  { key: "p", alt: "Alt+P", what: "Search every command", act: "palette" },
  { key: "?", alt: "Alt+?", what: "Show and edit every key", act: "help" },
  { key: "d", alt: "Alt+D", what: "Leave; the session keeps running", act: "detach" },
];

/** The hint rozi shows when you pause after the prefix, cut to these keys. */
const HINT = [
  ["Enter", "New pane"],
  ["w", "Close pane"],
  ["t", "Floating"],
  ["f", "Fullscreen"],
  ["hjkl", "Focus pane"],
  ["1-9", "Workspace"],
  ["p", "Commands…"],
  ["?", "Keybindings…"],
  ["d", "Detach"],
];

const PALETTE: [string, [string, string][]][] = [
  ["Panes", [["New pane", "Enter"], ["New floating pane", "Shift+Enter"], ["Close pane", "w"]]],
  ["Workspace", [["Layouts…", "M"]]],
  ["Session", [["Sessions…", "s"], ["Quit client", "q / d"]]],
];
const KEYMAP: [string, [string, string][]][] = [
  ["Panes", [["Focus pane", "h j k l"], ["Swap pane", "H J K L"], ["Fullscreen", "f"], ["Floating", "t"]]],
  ["Workspace", [["Workspace", "1-9"], ["Resize mode", "r"]]],
];

let nextId = 1;
const names = reactive(new Map<number, number>());
const blank = (): Space => ({ tree: null, floating: [], spots: {}, focus: null, full: false, tiled: null });
const spaces = reactive<Space[]>(Array.from({ length: 9 }, blank));
const drag = ref<Drag | null>(null);
const current = ref(0);
/** +1 or -1: which side the next workspace slides in from. */
const slide = ref(1);
const prefix = ref(false);
const hint = ref(false);
const overlay = ref<"" | "palette" | "help">("");
const detached = ref(false);
const lit = ref<Act | "">("");
const shown = ref<string[]>([]);
const bumped = ref(false);
const demo = ref(true);
const focused = ref(false);

const space = computed(() => spaces[current.value]);

function newPane(): number {
  const id = nextId++;
  names.set(id, (id - 1) % PROGRAMS.length);
  return id;
}

/* ── The tree ── */

function rects(tree: Tree | null, box: Rect = { x: 0, y: 0, w: 1, h: 1 }, out = new Map<number, Rect>()) {
  if (!tree) return out;
  if ("id" in tree) {
    out.set(tree.id, box);
    return out;
  }
  const [a, b]: Rect[] = tree.side
    ? [{ ...box, w: box.w / 2 }, { ...box, x: box.x + box.w / 2, w: box.w / 2 }]
    : [{ ...box, h: box.h / 2 }, { ...box, y: box.y + box.h / 2, h: box.h / 2 }];
  rects(tree.a, a, out);
  rects(tree.b, b, out);
  return out;
}

function replace(tree: Tree, id: number, by: (leaf: Leaf) => Tree | null): Tree | null {
  if ("id" in tree) return tree.id === id ? by(tree) : tree;
  const a = replace(tree.a, id, by);
  const b = replace(tree.b, id, by);
  if (!a) return b;
  if (!b) return a;
  return { ...tree, a, b };
}

function firstLeaf(tree: Tree | null): number | null {
  if (!tree) return null;
  return "id" in tree ? tree.id : firstLeaf(tree.a);
}

/** Removes a pane, and returns the pane that takes over its space. */
function remove(ws: Space, id: number): number | null {
  if (ws.floating.includes(id)) {
    ws.floating = ws.floating.filter((f) => f !== id);
    return ws.tiled ?? firstLeaf(ws.tree);
  }
  if (!ws.tree) return null;
  let heir: number | null = null;
  const walk = (tree: Tree): Tree => {
    if ("id" in tree) return tree;
    if ("id" in tree.a && tree.a.id === id) heir = firstLeaf(tree.b);
    else if ("id" in tree.b && tree.b.id === id) heir = firstLeaf(tree.a);
    return { ...tree, a: walk(tree.a), b: walk(tree.b) };
  };
  walk(ws.tree);
  ws.tree = replace(ws.tree, id, () => null);
  return heir ?? firstLeaf(ws.tree);
}

function insert(ws: Space, id: number) {
  const at = ws.tiled ?? firstLeaf(ws.tree);
  if (!ws.tree || at === null) {
    ws.tree = { id };
  } else {
    const box = rects(ws.tree).get(at)!;
    const side = box.w * shape.w >= box.h * shape.h;
    ws.tree = replace(ws.tree, at, (leaf) => ({ side, a: leaf, b: { id } }));
  }
  ws.tiled = id;
}

const count = (ws: Space) => rects(ws.tree).size + ws.floating.length;

/* ── What the keys do ── */

function focusOn(ws: Space, id: number | null) {
  ws.focus = id;
  if (id !== null && !ws.floating.includes(id)) ws.tiled = id;
  ws.full = false;
}

function split() {
  const ws = space.value;
  if (count(ws) >= MAX_PANES) {
    bumped.value = true;
    setTimeout(() => (bumped.value = false), 450);
    return;
  }
  const id = newPane();
  insert(ws, id);
  focusOn(ws, id);
}

function move(dir: Dir): boolean {
  const ws = space.value;
  const all = rects(ws.tree);
  const from = ws.focus !== null ? all.get(ws.focus) : undefined;
  if (!from || ws.floating.includes(ws.focus!)) return false;
  const eps = 1e-6;
  let best: [number, number] | null = null;
  for (const [id, r] of all) {
    if (id === ws.focus) continue;
    const ahead =
      dir === "l" ? r.x >= from.x + from.w - eps : dir === "h" ? r.x + r.w <= from.x + eps : dir === "j" ? r.y >= from.y + from.h - eps : r.y + r.h <= from.y + eps;
    const across = dir === "h" || dir === "l" ? Math.min(r.y + r.h, from.y + from.h) - Math.max(r.y, from.y) : Math.min(r.x + r.w, from.x + from.w) - Math.max(r.x, from.x);
    if (!ahead || across <= eps) continue;
    const gap = dir === "l" ? r.x - from.x : dir === "h" ? from.x - r.x : dir === "j" ? r.y - from.y : from.y - r.y;
    if (!best || gap < best[1]) best = [id, gap];
  }
  if (!best) return false;
  focusOn(ws, best[0]);
  return true;
}

function full() {
  const ws = space.value;
  if (ws.focus === null) return;
  ws.full = !ws.full;
}

function float() {
  const ws = space.value;
  const id = ws.focus;
  if (id === null) return;
  ws.full = false;
  if (ws.floating.includes(id)) {
    // Back into the tiling under where it floats: the tile beneath its
    // centre is split for it, on the side nearest that point, as rozi's
    // `tile_pane` does. With no tile there it joins the end of the tiling.
    const r = ws.spots[id];
    ws.floating = ws.floating.filter((f) => f !== id);
    const under = dropTarget(ws, id, r.x + r.w / 2, r.y + r.h / 2);
    if (under && ws.tree) {
      ws.tree = replace(ws.tree, under.id, (leaf) => ({ side: under.side, a: under.first ? { id } : leaf, b: under.first ? leaf : { id } }));
      ws.tiled = id;
    } else insert(ws, id);
  } else {
    ws.tiled = remove(ws, id);
    ws.floating.push(id);
    ws.spots[id] = FLOAT_AT(ws.floating.length - 1);
  }
  ws.focus = id;
}

function close() {
  const ws = space.value;
  if (ws.focus === null) return;
  const heir = remove(ws, ws.focus);
  names.delete(ws.focus);
  ws.tiled = heir !== null && !ws.floating.includes(heir) ? heir : firstLeaf(ws.tree);
  focusOn(ws, heir);
}

/** Takes a tiled pane out and splits `target`'s slot with it, on the side the
 * pointer was nearest - what rozi does on a drop (`drop_tiled_pane_at`). */
function moveBeside(ws: Space, id: number, target: number, side: boolean, first: boolean) {
  if (!ws.tree) return;
  ws.tree = replace(ws.tree, id, () => null);
  if (!ws.tree) return;
  ws.tree = replace(ws.tree, target, (leaf) => ({ side, a: first ? { id } : leaf, b: first ? leaf : { id } }));
  focusOn(ws, id);
}

/** Which pane a tiled drop lands beside, and on which side: the edge of the
 * target nearest the pointer (`drop_split_for_target`). */
function dropTarget(ws: Space, id: number, x: number, y: number): Drag["target"] {
  const without = ws.tree ? replace(ws.tree, id, () => null) : null;
  for (const [other, r] of rects(without)) {
    if (x < r.x || x > r.x + r.w || y < r.y || y > r.y + r.h) continue;
    const dx = (x - r.x) / r.w - 0.5;
    const dy = (y - r.y) / r.h - 0.5;
    return Math.abs(dx) >= Math.abs(dy) ? { id: other, side: true, first: dx < 0 } : { id: other, side: false, first: dy < 0 };
  }
  return null;
}

const area = ref<HTMLElement>();
const local = (e: PointerEvent): [number, number] => {
  const b = area.value!.getBoundingClientRect();
  return [(e.clientX - b.left) / b.width, (e.clientY - b.top) / b.height];
};

/** Mouse moves need the modifier or the prefix, as in rozi; a plain drag
 * says so instead. */
function grab(e: PointerEvent, id: number) {
  takeOver();
  const ws = space.value;
  if (ws.focus !== id) focusOn(ws, id);
  if (e.button !== 0) return;
  if (!e.altKey && !prefix.value) {
    hold = [e.clientX, e.clientY];
    return;
  }
  e.preventDefault();
  clearTimeout(hintTimer);
  hint.value = false;
  ws.full = false;
  const float = ws.floating.includes(id);
  const from = float ? ws.spots[id] : rects(ws.tree).get(id)!;
  drag.value = { id, float, from, at: from, pointer: local(e), target: null };
  shown.value = prefix.value ? ["Ctrl+B", "drag"] : ["Alt+drag"];
  (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
}

let hold: [number, number] | null = null;
function pull(e: PointerEvent) {
  if (hold && Math.hypot(e.clientX - hold[0], e.clientY - hold[1]) > 8) {
    hold = null;
    nag("# hold Alt, or Ctrl+B first, to move a pane");
  }
  const d = drag.value;
  if (!d) return;
  const [x, y] = local(e);
  const dx = x - d.pointer[0];
  const dy = y - d.pointer[1];
  const clamp = (v: number, size: number) => Math.min(Math.max(v, -size / 2), 1 - size / 2);
  d.at = { ...d.from, x: clamp(d.from.x + dx, d.from.w), y: clamp(d.from.y + dy, d.from.h) };
  if (d.float) space.value.spots[d.id] = d.at;
  else d.target = dropTarget(space.value, d.id, x, y);
}

function release() {
  hold = null;
  const d = drag.value;
  if (!d) return;
  drag.value = null;
  if (!d.float && d.target) moveBeside(space.value, d.id, d.target.id, d.target.side, d.target.first);
  arm(false);
  lit.value = "drag";
  setTimeout(() => lit.value === "drag" && (lit.value = ""), 700);
}

/** The drag row, clicked or played: the focused pane is carried to the far
 * side of another one, the way a mouse would take it. */
function playDrag() {
  const ws = space.value;
  const all = rects(ws.tree);
  const id = ws.focus !== null && all.has(ws.focus) ? ws.focus : firstLeaf(ws.tree);
  if (id === null || all.size < 2) {
    nag("# open another pane to move this one beside");
    return;
  }
  const from = all.get(id)!;
  const without = rects(replace(ws.tree!, id, () => null));
  const [target, r] = [...without].find(([other]) => other !== id)!;
  const side = r.w * shape.w >= r.h * shape.h;
  const first = side ? r.x < from.x : r.y < from.y;
  const tx = side ? (first ? r.x + r.w * 0.1 : r.x + r.w * 0.9) : r.x + r.w / 2;
  const ty = side ? r.y + r.h / 2 : first ? r.y + r.h * 0.1 : r.y + r.h * 0.9;
  const start: [number, number] = [from.x + from.w / 2, from.y + from.h / 2];
  drag.value = { id, float: false, from, at: from, pointer: start, target: null };
  const t0 = performance.now();
  const step = (now: number) => {
    const d = drag.value;
    if (!d || d.id !== id) return;
    const k = Math.min(1, (now - t0) / 700);
    const e = 1 - Math.pow(1 - k, 3);
    const x = start[0] + (tx - start[0]) * e;
    const y = start[1] + (ty - start[1]) * e;
    d.at = { ...from, x: from.x + x - start[0], y: from.y + y - start[1] };
    d.target = dropTarget(ws, id, x, y) ?? { id: target, side, first };
    if (k < 1) requestAnimationFrame(step);
    else setTimeout(release, 180);
  };
  requestAnimationFrame(step);
}

let nagTimer = 0;
const said = ref("");
function nag(text: string) {
  said.value = text;
  clearTimeout(nagTimer);
  nagTimer = window.setTimeout(() => (said.value = ""), 1800);
}

function workspace(n: number) {
  if (n === current.value) return;
  slide.value = n > current.value ? 1 : -1;
  current.value = n;
}

function run(act: Act, arg?: string) {
  overlay.value = "";
  lit.value = act;
  setTimeout(() => lit.value === act && (lit.value = ""), 700);
  if (detached.value) return;
  if (act === "split") split();
  else if (act === "focus") {
    if (arg) move(arg as Dir);
    else ["l", "j", "h", "k"].some((d) => move(d as Dir));
  } else if (act === "full") full();
  else if (act === "float") float();
  else if (act === "drag") playDrag();
  else if (act === "close") close();
  else if (act === "ws") workspace(arg ? Number(arg) - 1 : current.value === 0 ? 1 : 0);
  else if (act === "palette" || act === "help") overlay.value = act;
  else if (act === "detach") detached.value = true;
}

/* ── Keys ── */

let hintTimer = 0;
function arm(on: boolean) {
  prefix.value = on;
  clearTimeout(hintTimer);
  hint.value = false;
  if (on) hintTimer = window.setTimeout(() => (hint.value = true), 650);
}

/** What a key does after the prefix or with Alt, read by its position on the
 * keyboard so that macOS's Option characters do not get in the way. */
function action(e: KeyboardEvent): [Act, string?] | null {
  const code = e.code;
  if (code === "Enter" || code === "NumpadEnter") return ["split"];
  const dir: Record<string, Dir> = { KeyH: "h", KeyJ: "j", KeyK: "k", KeyL: "l", ArrowLeft: "h", ArrowDown: "j", ArrowUp: "k", ArrowRight: "l" };
  if (dir[code]) return ["focus", dir[code]];
  if (code === "KeyF") return ["full"];
  if (code === "KeyT") return ["float"];
  if (code === "KeyW") return ["close"];
  if (code === "KeyP") return ["palette"];
  if (code === "KeyD") return ["detach"];
  if (code === "Slash" && e.shiftKey) return ["help"];
  const digit = /^Digit([1-9])$/.exec(code);
  if (digit) return ["ws", digit[1]];
  return null;
}

function keydown(e: KeyboardEvent) {
  if (e.key === "Tab" || e.metaKey) return;
  takeOver();
  const keys = (chips: string[]) => (shown.value = chips);
  if (detached.value) {
    if (["Shift", "Control", "Alt"].includes(e.key)) return;
    e.preventDefault();
    detached.value = false;
    keys(["rozi sessions attach dev"]);
    return;
  }
  if (e.ctrlKey && !e.altKey && !e.shiftKey && e.code === "KeyB") {
    e.preventDefault();
    if (e.repeat) return;
    arm(!prefix.value);
    keys(prefix.value ? ["Ctrl+B"] : ["Ctrl+B", "Ctrl+B"]);
    return;
  }
  if (e.key === "Escape") {
    if (prefix.value || overlay.value) e.preventDefault();
    arm(false);
    overlay.value = "";
    return;
  }
  if (["Shift", "Control", "Alt"].includes(e.key)) return;
  const what = action(e);
  if (prefix.value) {
    e.preventDefault();
    arm(false);
    if (what) {
      keys(["Ctrl+B", label(e)]);
      run(...what);
    }
    return;
  }
  if (e.altKey && what) {
    e.preventDefault();
    keys([`Alt+${label(e).replace(/^[a-z]$/, (c) => c.toUpperCase())}`]);
    run(...what);
    return;
  }
  if (overlay.value) {
    overlay.value = "";
    return;
  }
  if (what && !e.ctrlKey && !e.altKey) {
    e.preventDefault();
    nag("# Ctrl+B first, or hold Alt");
  }
}

function label(e: KeyboardEvent): string {
  if (e.code === "Enter" || e.code === "NumpadEnter") return "Enter";
  if (e.code.startsWith("Arrow")) return e.code.slice(5);
  if (e.code === "Slash") return "?";
  return e.code.replace(/^Key|^Digit/, "").toLowerCase();
}

/** A row of the list, clicked: the same keys, typed for the visitor. */
function press(row: (typeof KEYS)[number]) {
  takeOver();
  if (detached.value && row.act !== "detach") detached.value = false;
  arm(true);
  shown.value = ["Ctrl+B"];
  setTimeout(() => {
    arm(false);
    const key = row.act === "focus" ? "l" : row.act === "ws" ? (current.value === 0 ? "2" : "1") : row.key.split(" ")[0];
    if (row.act === "drag") arm(true);
    shown.value = ["Ctrl+B", key];
    if (row.act === "detach" && detached.value) {
      detached.value = false;
      return;
    }
    run(row.act);
  }, 260);
}

/* ── The demo, until the visitor takes over ── */

const SCRIPT: [Act, string?][] = [
  ["split"],
  ["split"],
  ["focus", "h"],
  ["full"],
  ["full"],
  ["focus", "l"],
  ["float"],
  ["full"],
  ["full"],
  ["float"],
  ["drag"],
  ["ws", "2"],
  ["split"],
  ["ws", "1"],
  ["close"],
];
const KEY_OF: Record<string, string> = { split: "Enter", full: "f", float: "t", close: "w", drag: "drag" };
let step = 0;
let demoTimer = 0;
let seen: IntersectionObserver | undefined;
let visible = false;

function reset() {
  nextId = 1;
  names.clear();
  spaces.forEach((ws) => Object.assign(ws, blank()));
  drag.value = null;
  current.value = 0;
  const id = newPane();
  insert(spaces[0], id);
  focusOn(spaces[0], id);
  overlay.value = "";
  detached.value = false;
}

function tick() {
  if (!demo.value || !visible) return;
  if (step >= SCRIPT.length) {
    step = 0;
    reset();
    shown.value = [];
    demoTimer = window.setTimeout(tick, 1400);
    return;
  }
  const [act, arg] = SCRIPT[step++];
  arm(true);
  shown.value = ["Ctrl+B"];
  // The first press of each round holds the prefix long enough for the hint.
  demoTimer = window.setTimeout(() => {
    if (act !== "drag") arm(false);
    shown.value = ["Ctrl+B", arg ?? KEY_OF[act]];
    run(act, arg);
    demoTimer = window.setTimeout(tick, 1250);
  }, step === 1 ? 1500 : 380);
}

function takeOver() {
  if (!demo.value) return;
  demo.value = false;
  clearTimeout(demoTimer);
  arm(false);
}

const stage = ref<HTMLElement>();
let sized: ResizeObserver | undefined;
onMounted(() => {
  const area = stage.value?.querySelector<HTMLElement>(".lab-area");
  if (area) {
    sized = new ResizeObserver(() => Object.assign(shape, { w: area.offsetWidth || 16, h: area.offsetHeight || 10 }));
    sized.observe(area);
    shape.w = area.offsetWidth || 16;
    shape.h = area.offsetHeight || 10;
  }
  reset();
  if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
    demo.value = false;
    return;
  }
  seen = new IntersectionObserver(
    ([entry]) => {
      visible = entry.isIntersecting;
      clearTimeout(demoTimer);
      if (visible && demo.value) demoTimer = window.setTimeout(tick, 600);
    },
    { threshold: 0.5 },
  );
  if (stage.value) seen.observe(stage.value);
});
onBeforeUnmount(() => {
  clearTimeout(demoTimer);
  clearTimeout(hintTimer);
  seen?.disconnect();
  sized?.disconnect();
});

/* ── Drawing ── */

const FLOAT_AT = (i: number): Rect => ({ x: 0.22 + i * 0.05, y: 0.16 + i * 0.06, w: 0.56, h: 0.6 });

const panes = computed(() => {
  const ws = space.value;
  const d = drag.value;
  const lifted = d && !d.float ? d.id : null;
  // A tiled pane in flight leaves the layout, which closes up without it.
  const tiled = rects(lifted !== null && ws.tree ? replace(ws.tree, lifted, () => null) : ws.tree);
  const fill = { x: 0, y: 0, w: 1, h: 1 };
  const out: { id: number; r: Rect; float: boolean; hidden: boolean; held: boolean }[] = [];
  for (const [id, r] of tiled) {
    out.push({ id, r: ws.full && id === ws.focus ? fill : r, float: false, hidden: ws.full && id !== ws.focus, held: false });
  }
  if (lifted !== null && d) out.push({ id: lifted, r: d.at, float: false, hidden: false, held: true });
  for (const id of ws.floating) {
    const full = ws.full && id === ws.focus;
    out.push({ id, r: full ? fill : ws.spots[id], float: true, hidden: ws.full && id !== ws.focus, held: d?.id === id });
  }
  return out.sort((a, b) => a.id - b.id);
});

/* Panes stand apart by 6px side by side and 16px stacked: a title sits on
 * its frame's top edge and rises 7px above it, so a stacked pane needs room
 * for its title clear of the frame above. */
const place = (r: Rect) => ({
  left: `calc(${r.x * 100}% + 3px)`,
  top: `calc(${r.y * 100}% + 8px)`,
  width: `calc(${r.w * 100}% - 6px)`,
  height: `calc(${r.h * 100}% - 16px)`,
});

const tabs = computed(() =>
  spaces.slice(0, 5).map((ws, i) => ({ n: i + 1, panes: count(ws), on: i === current.value })),
);
</script>

<template>
  <div class="lp-two lab">
    <div>
      <p class="lp-lead">
        Every command works two ways: press <kbd>Ctrl+B</kbd>, let go, then
        the key, or hold <kbd>Alt</kbd> with the key. Click the small rozi
        here and try them, or click a row.
      </p>
      <div class="lab-keys" role="group" aria-label="Starter keys">
        <div class="lab-keyhead" aria-hidden="true">
          <span>Ctrl+B, then</span><span class="lp-modhead">or hold Alt</span><span></span>
        </div>
        <button
          v-for="row in KEYS"
          :key="row.act"
          type="button"
          class="lab-key"
          :class="{ lit: lit === row.act }"
          @click="press(row)"
        >
          <span><kbd>{{ row.key }}</kbd></span>
          <span><kbd class="mod">{{ row.alt }}</kbd></span>
          <span class="lab-what">{{ row.what }}</span>
        </button>
      </div>
      <p class="lp-lead lp-after-table">
        Pause after <kbd>Ctrl+B</kbd> and rozi lists the keys you can press
        next.
      </p>
      <a class="lp-more" :href="withBase('/getting-started')">Getting started →</a>
      <a class="lp-more lp-more-next" :href="withBase('/keybindings')">Full key reference →</a>
    </div>

    <figure class="hx-diagram lab-fig" :class="{ focused }">
      <figcaption>
        <span class="lab-say" :class="{ nag: said }">{{ said || (demo ? "# playing the keys · click to try" : "# a session called dev") }}</span>
        <span class="lab-cast" aria-hidden="true">
          <kbd v-for="(chip, i) in shown" :key="chip + i + shown.join()">{{ chip }}</kbd>
        </span>
      </figcaption>
      <div
        ref="stage"
        class="lab-stage"
        tabindex="0"
        role="application"
        aria-roledescription="playground"
        aria-label="A rozi session to try the keys in. Press Control B, then Enter to open a pane, h j k l to move focus, f for fullscreen, t to float, 1 to 9 for workspaces, w to close, d to detach."
        @keydown="keydown"
        @pointerdown="takeOver"
        @focus="focused = true"
        @blur="focused = false; drag || arm(false)"
      >
        <div class="lab-bar">
          <span class="lab-badge">rozi</span>
          <span
            v-for="tab in tabs"
            :key="tab.n"
            class="lab-tab"
            :class="{ on: tab.on }"
            @click="takeOver(); workspace(tab.n - 1)"
          >{{ tab.n }}<i v-if="tab.panes"> ·{{ tab.panes }}</i></span>
          <span class="lab-fill"></span>
          <span class="lab-prefix" :class="{ on: prefix }">PREFIX</span>
          <span class="lab-session">∞ dev</span>
        </div>

        <div ref="area" class="lab-area" :style="{ '--slide': slide }" @pointermove="pull" @pointerup="release" @pointercancel="release">
          <Transition name="lab-ws">
            <div :key="current" class="lab-space" :class="{ away: detached }">
              <TransitionGroup name="lab-pane">
                <div
                  v-for="pane in panes"
                  :key="pane.id"
                  class="lab-pane"
                  :class="{ focus: pane.id === space.focus, float: pane.float, hidden: pane.hidden, held: pane.held, bump: bumped && pane.id === space.focus }"
                  :style="place(pane.r)"
                  @pointerdown="grab($event, pane.id)"
                >
                  <span class="lab-title">{{ PROGRAMS[names.get(pane.id) ?? 0][0] }}</span>
                  <span class="lab-body">{{ PROGRAMS[names.get(pane.id) ?? 0][1] }}</span>
                </div>
              </TransitionGroup>
              <!-- rozi's own empty-workspace card. -->
              <div v-if="!panes.length" class="lab-empty">
                <span class="lab-title">Empty workspace</span>
                <p>No panes here yet.</p>
                <p>Press Alt+Enter or Ctrl+B Enter to spawn a shell.</p>
              </div>
            </div>
          </Transition>

          <Transition name="lab-pop">
            <div v-if="hint" class="lab-hint" aria-hidden="true">
              <span v-for="[k, w] in HINT" :key="k"><b>{{ k }}</b> {{ w }}</span>
            </div>
          </Transition>
          <Transition name="lab-pop">
            <!-- rozi's command palette, cut to a few rows: its frame title,
                 search line, groups, and the highlighted row. -->
            <div v-if="overlay" class="lab-overlay" aria-hidden="true">
              <span class="lab-otitle">{{ overlay === "palette" ? "Commands" : "Keybindings" }}</span>
              <span class="lab-search"
                ><i></i>{{ overlay === "palette" ? "Search commands…" : "Search keys…" }}<em>{{ overlay === "palette" ? "52/52" : "" }}</em></span
              >
              <template v-for="[group, rows] in overlay === 'palette' ? PALETTE : KEYMAP" :key="group">
                <b>{{ group }}</b>
                <span v-for="([name, key], i) in rows" :key="name" class="row" :class="{ on: group === (overlay === 'palette' ? PALETTE : KEYMAP)[0][0] && i === 0 }"
                  >{{ name }}<kbd>{{ key }}</kbd></span
                >
              </template>
            </div>
          </Transition>
          <Transition name="lab-pop">
            <div v-if="detached" class="lab-detached">
              <b>Detached.</b>
              <span>Your panes keep running in <code>dev</code>.</span>
              <span class="lab-again"><code>rozi sessions attach dev</code> brings them back · press any key</span>
            </div>
          </Transition>
          <button v-if="!focused && !demo" type="button" class="lab-try" @click="stage?.focus()">
            Click to try the keys
          </button>
        </div>
      </div>
    </figure>
  </div>
</template>
