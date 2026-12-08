<script setup lang="ts">
import { useData, withBase } from "vitepress";
import { computed, nextTick, onMounted, ref } from "vue";
import { detectedPlatform, detectPlatform, pickPlatform, platform, type Platform } from "./installMode";
import { swapSide, useSlidingTabs } from "./slidingTabs";

/**
 * Get rozi-desktop: the install box's frame, with a tab per build instead of
 * per channel. macOS and Windows download their installer from the row; Linux
 * copies the install script's command, which also adds the launcher entry and
 * the matching CLI, and offers the archive in its note.
 *
 * The version comes from the site build (Cargo.toml, like the nav badge). The
 * file names do not: an installer is `-unsigned` when its release had no
 * signing keys, and only the release knows. So the links start at the release
 * page and turn into direct downloads once GitHub's API has listed its files.
 * If the API is down or rate-limited, they stay on the release page.
 */
const REPO = "tui-lipan/rozi";
const { theme } = useData();
const version = computed<string>(() => theme.value.roziVersion);
const releasePage = computed(() => `https://github.com/${REPO}/releases/tag/v${version.value}`);

type Target = {
  id: Platform;
  /** The tab: the common build of each system gets the plain name. */
  label: string;
  triple: string;
  kind: "dmg" | "msi" | "linux";
  system: string;
  arch: string;
  note: string;
  docs: string;
};
const TARGETS: Target[] = [
  {
    id: "macos arm64",
    label: "macos",
    triple: "aarch64-apple-darwin",
    kind: "dmg",
    system: "macOS",
    arch: "Apple Silicon",
    note: "For macOS 13 or later; the rozi command comes with it.",
    docs: "/installation#macos",
  },
  {
    id: "macos x64",
    label: "macos intel",
    triple: "x86_64-apple-darwin",
    kind: "dmg",
    system: "macOS",
    arch: "Intel",
    note: "For macOS 13 or later; the rozi command comes with it.",
    docs: "/installation#macos",
  },
  {
    id: "windows x64",
    label: "windows",
    triple: "x86_64-pc-windows-msvc",
    kind: "msi",
    system: "Windows",
    arch: "x64",
    note: "No admin rights needed; the rozi command comes with it.",
    docs: "/installation#windows",
  },
  {
    id: "linux x64",
    label: "linux",
    triple: "x86_64-unknown-linux-gnu",
    kind: "linux",
    system: "Linux",
    arch: "x86-64",
    note: "Adds a launcher entry and the rozi command. Needs glibc 2.39+.",
    docs: "/installation#linux",
  },
  {
    id: "linux arm64",
    label: "linux arm",
    triple: "aarch64-unknown-linux-gnu",
    kind: "linux",
    system: "Linux",
    arch: "ARM64",
    note: "Adds a launcher entry and the rozi command. Needs glibc 2.39+.",
    docs: "/installation#linux",
  },
];
const LINUX_COMMAND = "curl -fsSL https://rozi.tui-lipan.dev/install | bash -s -- --desktop";

/* ── The release's files ── */
type Asset = { url: string; size: number; unsigned: boolean };
const assets = ref<Record<string, Asset>>({});

function fileFor(target: Target, name: string): boolean {
  const stem = `rozi-desktop-${version.value}-${target.triple}`;
  const ext = target.kind === "linux" ? "tar.gz" : target.kind;
  return name === `${stem}.${ext}` || name === `${stem}-unsigned.${ext}`;
}

async function loadRelease() {
  const key = `rozi-desktop-assets-${version.value}`;
  let list: { name: string; size: number; browser_download_url: string }[] | null = null;
  try {
    const cached = sessionStorage.getItem(key);
    if (cached) list = JSON.parse(cached);
  } catch {
    // Storage blocked: fetch every time.
  }
  if (!list) {
    try {
      const response = await fetch(`https://api.github.com/repos/${REPO}/releases/tags/v${version.value}`, {
        headers: { Accept: "application/vnd.github+json" },
      });
      if (!response.ok) return;
      const release = await response.json();
      list = (release.assets ?? []).map((a: { name: string; size: number; browser_download_url: string }) => ({
        name: a.name,
        size: a.size,
        browser_download_url: a.browser_download_url,
      }));
      try {
        sessionStorage.setItem(key, JSON.stringify(list));
      } catch {
        // Fine: nothing to remember it in.
      }
    } catch {
      return;
    }
  }
  const found: Record<string, Asset> = {};
  for (const target of TARGETS) {
    const asset = list!.find((a) => fileFor(target, a.name));
    if (asset) {
      found[target.id] = {
        url: asset.browser_download_url,
        size: asset.size,
        unsigned: asset.name.includes("-unsigned."),
      };
    }
  }
  assets.value = found;
}

function href(target: Target): string {
  return assets.value[target.id]?.url ?? releasePage.value;
}
function size(target: Target): string {
  const bytes = assets.value[target.id]?.size;
  return bytes ? ` · ${(bytes / 1e6).toFixed(1)} MB` : "";
}
/** "signed", "unsigned", or "" while unknown; only installers are signed. */
function signing(target: Target): string {
  const asset = assets.value[target.id];
  if (!asset || target.kind === "linux") return "";
  return asset.unsigned ? "unsigned" : "signed";
}

/* ── Which build: the system the whole install box shares ── */
const active = computed(() => TARGETS.find((target) => target.id === platform.value) ?? TARGETS[0]);
const activeIndex = computed(() => TARGETS.findIndex((target) => target.id === active.value.id));
const row = ref<HTMLElement | null>(null);
const { sliding, moving, thumb } = useSlidingTabs(row, () => activeIndex.value);

onMounted(() => {
  void loadRelease();
  void detectPlatform();
});

/* ── Linux: copy the command, with the install box's ripple ── */
const copied = ref(false);
const rippling = ref(false);
let clear = 0;
async function copy(event: MouseEvent) {
  const strip = event.currentTarget as HTMLElement;
  const box = strip.getBoundingClientRect();
  const fromPointer = event.detail > 0;
  strip.style.setProperty("--ripple-x", fromPointer ? `${event.clientX - box.left}px` : "50%");
  strip.style.setProperty("--ripple-y", fromPointer ? `${event.clientY - box.top}px` : "50%");
  rippling.value = false;
  await nextTick();
  rippling.value = true;
  try {
    await navigator.clipboard.writeText(LINUX_COMMAND);
    copied.value = true;
    window.clearTimeout(clear);
    clear = window.setTimeout(() => (copied.value = false), 1600);
  } catch {
    // Clipboard permission denied: the command is on screen and selectable.
  }
}
</script>

<template>
  <div class="lp-install dl-box">
    <div class="lp-install-bar">
      <div
        ref="row"
        class="lp-install-tabs"
        :class="{ sliding, moving }"
        role="tablist"
        aria-label="rozi-desktop builds"
      >
        <span class="lp-install-thumb" :style="thumb" aria-hidden="true"></span>
        <button
          v-for="target in TARGETS"
          :key="target.id"
          type="button"
          role="tab"
          class="lp-install-tab"
          :class="{ active: target.id === active.id }"
          :aria-selected="target.id === active.id"
          @click="pickPlatform(target.id)"
        >
          {{ target.label }}<i v-if="target.id === detectedPlatform" class="lp-install-mine" title="Your system"></i>
        </button>
      </div>
      <a class="lp-install-version" :href="releasePage" target="_blank" rel="noopener">v{{ version }} ↗</a>
    </div>

    <!-- Every build's row in one cell, so the box keeps one height. -->
    <div class="rz-swap">
      <template v-for="(target, i) in TARGETS" :key="target.id">
        <button
          v-if="target.kind === 'linux'"
          type="button"
          class="lp-install-cmd"
          :class="[swapSide(i, activeIndex), { done: copied, rippling }]"
          :aria-hidden="target.id !== active.id"
          aria-label="Copy the rozi-desktop install command"
          @animationend="rippling = false"
          @click="copy"
        >
          <span class="lp-install-code"
            ><code
              ><template v-for="(word, k) in LINUX_COMMAND.split(' ')" :key="k"
                >{{ k ? " " : "" }}<span class="lp-word">{{ word }}</span></template
              ></code
            ></span
          >
          <span class="lp-copy" aria-hidden="true">{{ copied ? "copied" : "copy" }}</span>
        </button>
        <a
          v-else
          class="lp-install-cmd dl-get"
          :class="swapSide(i, activeIndex)"
          :aria-hidden="target.id !== active.id"
          :href="href(target)"
        >
          <span class="dl-what">
            <b>Download for {{ target.system }}</b>
            <span>{{ target.arch }} · {{ target.kind.toUpperCase() }}{{ size(target) }}</span>
          </span>
          <span class="dl-go rz-glint" aria-hidden="true">Download ↓</span>
        </a>
      </template>
    </div>

    <!-- Every note, in both signing states, stacked in one cell: whichever
         the release turns out to be, the box does not change height. -->
    <div class="lp-install-note rz-swap">
      <template v-for="(target, i) in TARGETS" :key="target.id">
        <p
          v-for="state in ['', 'signed', 'unsigned']"
          :key="state"
          :class="i === activeIndex ? { active: signing(target) === state } : swapSide(i, activeIndex)"
          :aria-hidden="!(target.id === active.id && signing(target) === state)"
        >
          {{ target.note }}
          <template v-if="target.kind === 'linux'">
            Or the
            <a :href="href(target)">.tar.gz{{ size(target) ? ` (${size(target).slice(3)})` : "" }}</a>.
          </template>
          <template v-else-if="state === 'unsigned'">
            Unsigned:
            <a :href="withBase(target.docs)">how to open it</a>.
          </template>
        </p>
      </template>
    </div>
  </div>
</template>

<style>
/* The install box, with room for a version link at the end of its tab bar.
   Selectors carry `.dl-box` twice where the docs' own `.vp-doc a`, `p`, and
   inline `code` rules would otherwise restyle the box on the install page. */
.lp-install.dl-box {
    margin: 0;
    max-width: none;
}
.vp-doc .lp-install.dl-box {
    margin: 20px 0;
}
.dl-box .lp-install-note p {
    margin: 0;
    font-size: inherit;
    line-height: inherit;
}
.vp-doc .dl-box .lp-install-cmd code {
    padding: 0;
    font-size: 12.5px;
    color: var(--vp-c-text-1);
    background: none;
    border: 0;
    border-radius: 0;
}
.dl-box a.dl-get {
    font-weight: inherit;
    text-decoration: none;
}
.dl-box .lp-install-cmd {
    height: 100%;
}
/* A download row: what you get on the left, the action where the install
   box keeps its copy label. */
.dl-box a.dl-get {
    color: inherit;
}
/* One line, as tall as a command row, so either side of the hero's box
   needs the same height and neither carries a gap. */
.dl-what {
    display: flex;
    flex: 1;
    min-width: 0;
    align-items: baseline;
    gap: 10px;
    white-space: nowrap;
}
.dl-what b {
    flex: none;
    font-size: 14px;
    line-height: 21px;
    color: var(--vp-c-text-1);
}
.dl-what span {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    font-family: var(--vp-font-family-mono);
    font-size: 11.5px;
    color: var(--vp-c-text-3);
}
.dl-go {
    flex: none;
    padding: 4px 11px;
    font-size: 12px;
    font-weight: 700;
    color: var(--vp-c-bg);
    background: var(--rozi-gradient);
    border-radius: var(--rz-radius);
    transition: filter 0.15s;
}
.dl-go.rz-glint {
    --glint-every: 8s;
    --glint-delay: 1.2s;
    --glint-alpha: 0.45;
}
.dl-get:hover .dl-go {
    filter: brightness(1.12);
}
.dl-box .lp-install-note a {
    font-weight: inherit;
    color: var(--vp-c-brand-1);
    text-decoration: none;
}
.dl-box .lp-install-note a:hover {
    text-decoration: underline;
}
@media (max-width: 720px) {
    .dl-what {
        gap: 8px;
    }
    .dl-what b {
        font-size: 13px;
    }
    .dl-go {
        padding: 4px 9px;
        font-size: 11px;
    }
}
</style>
