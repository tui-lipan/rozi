<script setup lang="ts">
import { useData } from "vitepress";
import { computed, nextTick, onMounted, ref } from "vue";
import { detectedPlatform, detectPlatform, pickFamily, platform, type Platform } from "./installMode";
import { swapSide, useSlidingTabs } from "./slidingTabs";

/**
 * Every way to install the CLI. A tab is named for the system it serves, the
 * way the rozi-desktop side names its builds; `cargo` and `source` serve any
 * and are named for what they build from. `command` is what the clipboard
 * receives, so it stays exactly what a shell should get - the `note` carries
 * anything a reader needs that a shell must not.
 */
type Channel = {
  id: string;
  label: string;
  /** The systems the tab is for; none for a channel that serves every one. */
  platforms?: Platform[];
  command: string;
  note: string;
};

const channels: Channel[] = [
  {
    id: "curl",
    label: "macos · linux",
    platforms: ["macos arm64", "macos x64", "linux x64", "linux arm64"],
    command: "curl -fsSL https://rozi.tui-lipan.dev/install | bash",
    note: "Installs the current release and links ~/.local/bin/rozi.",
  },
  {
    id: "powershell",
    label: "windows",
    platforms: ["windows x64"],
    command: "irm https://rozi.tui-lipan.dev/install.ps1 | iex",
    note: "Installs the current release under %LOCALAPPDATA%\\rozi.",
  },
  {
    id: "cargo",
    label: "cargo",
    command: "cargo install rozi --locked",
    note: "Builds the release from crates.io. Needs Rust 1.96 or newer.",
  },
  {
    id: "source",
    label: "source",
    command: "cargo install --git https://github.com/tui-lipan/rozi --locked",
    note: "Builds the master branch. Needs Rust 1.96 or newer.",
  },
];

const { theme } = useData();
const version = computed<string>(() => theme.value.roziVersion);

/**
 * A system tab follows the system the whole box shares, so a reader who
 * picked Windows on the app side finds Windows here. `cargo` and `source`
 * are picked on purpose and stay until another tab is.
 */
const chosen = ref<Channel | null>(null);
const active = computed(
  () => chosen.value ?? channels.find((channel) => channel.platforms?.includes(platform.value)) ?? channels[0],
);
const activeIndex = computed(() => channels.findIndex((channel) => channel.id === active.value.id));
const row = ref<HTMLElement | null>(null);
const { sliding, moving, thumb } = useSlidingTabs(row, () => activeIndex.value);

function mine(channel: Channel) {
  return !!detectedPlatform.value && !!channel.platforms?.includes(detectedPlatform.value);
}

onMounted(() => void detectPlatform());

function select(channel: Channel) {
  copied.value = false;
  if (channel.platforms) {
    chosen.value = null;
    pickFamily(channel.platforms);
  } else {
    chosen.value = channel;
  }
}

const copied = ref(false);
const rippling = ref(false);
let clear = 0;

/**
 * The ripple runs on the press, not on the clipboard write: it is feedback for
 * the click, and a permission failure is not a reason to swallow it. The
 * `copied` label is the part that reports the outcome.
 *
 * Restarting the animation needs the class off for a frame - a keyframe
 * animation on an element that already carries the class does not replay. A
 * keyboard press has no coordinates (`detail` is 0), so it ripples from the
 * middle of the strip rather than from its top-left corner.
 */
async function copy(event: MouseEvent) {
  const strip = event.currentTarget as HTMLElement;
  const box = strip.getBoundingClientRect();
  const fromPointer = event.detail > 0;
  strip.style.setProperty(
    "--ripple-x",
    fromPointer ? `${event.clientX - box.left}px` : "50%",
  );
  strip.style.setProperty(
    "--ripple-y",
    fromPointer ? `${event.clientY - box.top}px` : "50%",
  );

  rippling.value = false;
  await nextTick();
  rippling.value = true;

  try {
    await navigator.clipboard.writeText(active.value.command);
    copied.value = true;
    window.clearTimeout(clear);
    clear = window.setTimeout(() => (copied.value = false), 1600);
  } catch {
    // Clipboard permission denied - the text is on screen and selectable.
  }
}
</script>

<template>
  <div class="lp-install">
    <div class="lp-install-bar">
      <div
        ref="row"
        class="lp-install-tabs"
        :class="{ sliding, moving }"
        role="tablist"
        aria-label="Install methods"
      >
        <span class="lp-install-thumb" :style="thumb" aria-hidden="true"></span>
        <button
          v-for="channel in channels"
          :key="channel.id"
          type="button"
          role="tab"
          class="lp-install-tab"
          :class="{ active: channel.id === active.id }"
          :aria-selected="channel.id === active.id"
          @click="select(channel)"
        >
          {{ channel.label }}<i v-if="mine(channel)" class="lp-install-mine" title="Your system"></i>
        </button>
      </div>
      <a
        class="lp-install-version"
        :href="`https://github.com/tui-lipan/rozi/releases/tag/v${version}`"
        target="_blank"
        rel="noopener"
        >v{{ version }} ↗</a
      >
    </div>

    <!-- The whole row is the copy control, so the command itself is the
         target rather than a small button beside it. The `copy` label is a
         span, not a nested button, which would be invalid inside one. -->
    <button
      type="button"
      class="lp-install-cmd"
      :class="{ done: copied, rippling }"
      @animationend="rippling = false"
      :aria-label="`Copy the ${active.label} install command`"
      @click="copy"
    >
      <!-- Every command in one cell: a long one wraps on a phone, and the box
           keeps the height of the longest. Copying reads the active entry. -->
      <span class="lp-install-code rz-swap">
        <code
          v-for="(channel, i) in channels"
          :key="channel.id"
          :class="swapSide(i, activeIndex)"
          :aria-hidden="channel.id !== active.id"
          ><template v-for="(word, k) in channel.command.split(' ')" :key="k"
            >{{ k ? " " : "" }}<span class="lp-word">{{ word }}</span></template
          ></code
        >
      </span>
      <span class="lp-copy" aria-hidden="true">{{ copied ? "copied" : "copy" }}</span>
    </button>

    <!-- Every note, stacked in one cell: on a phone they wrap to different
         line counts, and the box must not change height with the tab. -->
    <div class="lp-install-note rz-swap">
      <p
        v-for="(channel, i) in channels"
        :key="channel.id"
        :class="swapSide(i, activeIndex)"
        :aria-hidden="channel.id !== active.id"
      >
        {{ channel.note }}
      </p>
    </div>
  </div>
</template>
