import { ref } from "vue";

/**
 * State the install boxes share: which front end the hero shows, and which
 * system the reader is installing for. One system for both sides, so picking
 * Windows under "Terminal" is still Windows under "Desktop app".
 */
export type InstallMode = "cli" | "app";

export const installMode = ref<InstallMode>("cli");
/**
 * Set once a pointer or focus reaches anything that switches front ends, and kept. Galleries near
 * the screen then fetch the other front end's pictures, so the click itself has nothing to wait for.
 */
export const switchLikely = ref(false);
/** Bumped on every `showInstall`, so the box can flash once per arrival. */
export const installArrivals = ref(0);

/** Switches the hero box to `mode` and scrolls it into view. */
export function showInstall(mode: InstallMode) {
  installMode.value = mode;
  installArrivals.value += 1;
  const still = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  document.getElementById("install")?.scrollIntoView({
    behavior: still ? "auto" : "smooth",
    block: "center",
  });
}

/* ── The reader's system ─────────────────────────────────────────────── */

/** One per rozi-desktop build; the CLI's tabs each cover a set of them. */
export type Platform = "macos arm64" | "macos x64" | "windows x64" | "linux x64" | "linux arm64";

/** The system picked. Prerendered pages start on the first; see `detectPlatform`. */
export const platform = ref<Platform>("macos arm64");
/** The reader's own system, once known; its tabs carry a dot. */
export const detectedPlatform = ref<Platform | null>(null);
let picked = false;
let detecting: Promise<void> | null = null;

/** The reader chose a system: detection no longer overrides it. */
export function pickPlatform(next: Platform) {
  picked = true;
  platform.value = next;
}

/**
 * For a tab that covers several systems: keeps the current one if it is
 * among them, else the reader's own, else the first.
 */
export function pickFamily(family: Platform[]) {
  picked = true;
  if (family.includes(platform.value)) return;
  const mine = detectedPlatform.value;
  platform.value = mine && family.includes(mine) ? mine : family[0];
}

/**
 * Runs once per page load, from `onMounted`: the page is prerendered, so the
 * first paint is always the first tab and the reader's own system lands with
 * hydration. Phones get no preselection; there is no build for them.
 */
export function detectPlatform(): Promise<void> {
  detecting ??= detect().then((found) => {
    if (!found) return;
    detectedPlatform.value = found;
    if (!picked) platform.value = found;
  });
  return detecting;
}

/**
 * Browsers report "MacIntel" on every Mac. Chromium can say more through
 * `getHighEntropyValues`; elsewhere the WebGL renderer names an Intel or AMD
 * GPU on an Intel Mac. Without either, Apple Silicon is the better guess.
 * `navigator.platform` reports `Win32` on 64-bit Windows too.
 */
async function detect(): Promise<Platform | null> {
  type UAData = {
    platform?: string;
    getHighEntropyValues?: (hints: string[]) => Promise<{ architecture?: string }>;
  };
  const uad = (navigator as Navigator & { userAgentData?: UAData }).userAgentData;
  const os = uad?.platform || navigator.platform || "";
  const ua = navigator.userAgent;
  if (/android|iphone|ipad|ipod/i.test(ua) || /android|ios/i.test(os)) return null;
  let arch = "";
  try {
    arch = (await uad?.getHighEntropyValues?.(["architecture"]))?.architecture ?? "";
  } catch {
    // Not offered: guess below.
  }
  if (/^win/i.test(os) || /windows/i.test(ua)) return "windows x64";
  if (/mac/i.test(os) || /mac os/i.test(ua)) {
    if (arch) return arch === "arm" ? "macos arm64" : "macos x64";
    return intelGpu() ? "macos x64" : "macos arm64";
  }
  if (/linux/i.test(os) || /linux/i.test(ua)) {
    const arm = arch ? arch === "arm" : /aarch64|arm64/i.test(os + ua);
    return arm ? "linux arm64" : "linux x64";
  }
  return null;
}

function intelGpu(): boolean {
  try {
    const gl = document.createElement("canvas").getContext("webgl");
    const info = gl?.getExtension("WEBGL_debug_renderer_info");
    const renderer = info ? String(gl!.getParameter(info.UNMASKED_RENDERER_WEBGL)) : "";
    return /intel|amd|radeon/i.test(renderer);
  } catch {
    return false;
  }
}
