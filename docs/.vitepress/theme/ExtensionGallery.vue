<script setup lang="ts">
import { computed, nextTick, onMounted, reactive, ref } from "vue";
import { useData } from "vitepress";

/**
 * The public extension index as cards. Fetched in the browser rather than at build time: the site
 * deploys from release tags, and the index is rebuilt hourly.
 *
 * The URL and the trusted repositories come from `themeConfig.extensionIndex`, which the site
 * config reads out of `src/extension_catalog.rs`.
 */
type Entry = {
  repository: string;
  commit: string;
  id: string;
  title: string;
  description: string;
  version: string;
  platforms: string[];
  homepage: string | null;
  screenshots?: string[];
  stars: number;
  updated_at: string;
  commands: number;
  services: number;
  agents: number;
  sidebar_tabs: number;
  context_menus?: number;
  navigation_targets: number;
  suggested_keybindings: number;
};

const CONTRIBUTIONS: [keyof Entry, string, string][] = [
  ["commands", "command", "commands"],
  ["services", "service", "services"],
  ["sidebar_tabs", "sidebar tab", "sidebar tabs"],
  ["context_menus", "context menu", "context menus"],
  ["agents", "agent", "agents"],
  ["navigation_targets", "navigation target", "navigation targets"],
  ["suggested_keybindings", "keybinding", "keybindings"],
];

const PLATFORM_NAMES: Record<string, string> = {
  linux: "Linux",
  macos: "macOS",
  windows: "Windows",
  freebsd: "FreeBSD",
  netbsd: "NetBSD",
};

const { theme } = useData();
const index = theme.value.extensionIndex as { url: string; trusted: string[] };

const entries = ref<Entry[]>([]);
const status = ref<"loading" | "ready" | "failed">("loading");
const query = ref("");
const sort = ref<"stars" | "updated" | "title">("stars");
/** Which screenshot each card shows, by repository. */
const shown = reactive<Record<string, number>>({});
const copied = ref<string | null>(null);

/* The extension shown in the details dialog, and which of its screenshots. The page's address
   carries its id as the hash, so a link can open straight to it. */
const dialog = ref<HTMLDialogElement>();
const opened = ref<Entry | null>(null);
const shot = ref(0);

async function openDetails(entry: Entry) {
  opened.value = entry;
  shot.value = shown[entry.repository] ?? 0;
  await nextTick();
  if (!dialog.value?.open) dialog.value?.showModal();
  history.replaceState(history.state, "", `#${entry.id}`);
}

function closeDetails() {
  dialog.value?.close();
}

/* The dialog element fills the viewport behind its panel, so a click on it, rather than in the
   panel, is a click outside. */
function onDialogClick(event: MouseEvent) {
  if (event.target === dialog.value) closeDetails();
}

function onDialogClose() {
  opened.value = null;
  if (location.hash) history.replaceState(history.state, "", location.pathname + location.search);
}

onMounted(async () => {
  try {
    const response = await fetch(index.url);
    if (!response.ok) throw new Error(String(response.status));
    const document = await response.json();
    entries.value = Array.isArray(document?.extensions) ? document.extensions : [];
    status.value = "ready";
  } catch {
    status.value = "failed";
    return;
  }
  const linked = entries.value.find((entry) => `#${entry.id}` === location.hash);
  if (linked) openDetails(linked);
});

const trusted = (entry: Entry) => index.trusted.includes(entry.repository);

const visible = computed(() => {
  const words = query.value.toLowerCase().split(/\s+/).filter(Boolean);
  const matches = entries.value.filter((entry) => {
    const text = [entry.title, entry.description, entry.id, entry.repository]
      .join(" ")
      .toLowerCase();
    return words.every((word) => text.includes(word));
  });
  const byTitle = (a: Entry, b: Entry) => a.title.localeCompare(b.title);
  const order: Record<typeof sort.value, (a: Entry, b: Entry) => number> = {
    stars: (a, b) => b.stars - a.stars || byTitle(a, b),
    updated: (a, b) => b.updated_at.localeCompare(a.updated_at) || byTitle(a, b),
    title: byTitle,
  };
  return [...matches].sort(order[sort.value]);
});

function screenshotUrl(entry: Entry, path: string): string {
  return encodeURI(`https://raw.githubusercontent.com/${entry.repository}/${entry.commit}/${path}`);
}

function contributions(entry: Entry): string[] {
  return CONTRIBUTIONS.flatMap(([key, one, many]) => {
    // Absent when the index leaves a zero out.
    const count = (entry[key] as number | undefined) ?? 0;
    return count > 0 ? [`${count} ${count === 1 ? one : many}`] : [];
  });
}

function platforms(entry: Entry): string {
  return entry.platforms.length === 0
    ? "All platforms"
    : entry.platforms.map((platform) => PLATFORM_NAMES[platform] ?? platform).join(" · ");
}

function updated(entry: Entry): string {
  const date = new Date(entry.updated_at);
  return Number.isNaN(date.getTime())
    ? ""
    : date.toLocaleDateString("en", { year: "numeric", month: "short", day: "numeric" });
}

/** The homepage, unless it is only the repository again. */
function homepage(entry: Entry): string | null {
  const repository = `https://github.com/${entry.repository}`;
  return entry.homepage && entry.homepage.replace(/\/$/, "") !== repository ? entry.homepage : null;
}

/** The manifest at the indexed commit: what to read before installing. */
function manifestUrl(entry: Entry): string {
  return `https://github.com/${entry.repository}/blob/${entry.commit}/extension.toml`;
}

function installCommand(entry: Entry): string {
  return `rozi extensions install https://github.com/${entry.repository}.git`;
}

async function copy(entry: Entry) {
  try {
    await navigator.clipboard.writeText(installCommand(entry));
    copied.value = entry.repository;
    setTimeout(() => {
      if (copied.value === entry.repository) copied.value = null;
    }, 1600);
  } catch {
    // Without clipboard access the command stays selectable in the card.
  }
}
</script>

<template>
  <div class="rz-extensions">
    <div class="rz-extensions-controls">
      <label class="rz-extensions-field rz-extensions-filter">
        <svg viewBox="0 0 16 16" aria-hidden="true">
          <circle cx="7" cy="7" r="4.5" />
          <path d="M10.5 10.5L14 14" />
        </svg>
        <input
          v-model="query"
          class="rz-extensions-search"
          type="search"
          placeholder="Filter extensions"
          aria-label="Filter extensions"
        />
      </label>
      <label class="rz-extensions-field">
        <svg viewBox="0 0 16 16" aria-hidden="true">
          <path d="M4.5 2.5v11M2 11l2.5 2.5L7 11M11.5 13.5v-11M9 5l2.5-2.5L14 5" />
        </svg>
        <select v-model="sort" class="rz-extensions-sort" aria-label="Sort extensions">
          <option value="stars">Most stars</option>
          <option value="updated">Recently updated</option>
          <option value="title">Name</option>
        </select>
        <svg class="rz-extensions-chevron" viewBox="0 0 16 16" aria-hidden="true">
          <path d="M4 6l4 4 4-4" />
        </svg>
      </label>
    </div>

    <p v-if="status === 'loading'" class="rz-extensions-note">Loading the extension index…</p>
    <p v-else-if="status === 'failed'" class="rz-extensions-note">
      The extension index could not be loaded. It is also available as
      <a :href="index.url">JSON</a>.
    </p>
    <p v-else-if="visible.length === 0" class="rz-extensions-note">
      No extension matches “{{ query }}”.
    </p>

    <div v-else class="rz-extensions-grid">
      <article v-for="entry in visible" :key="entry.repository" class="rz-extension">
        <div class="rz-extension-media">
          <template v-if="entry.screenshots?.length">
            <button
              type="button"
              class="rz-extension-open"
              :aria-label="`Details of ${entry.title}`"
              @click="openDetails(entry)"
            >
              <img
                :src="screenshotUrl(entry, entry.screenshots[shown[entry.repository] ?? 0])"
                :alt="`${entry.title} screenshot`"
                loading="lazy"
                decoding="async"
              />
            </button>
            <div v-if="entry.screenshots.length > 1" class="rz-extension-dots">
              <button
                v-for="(path, i) in entry.screenshots"
                :key="path"
                type="button"
                :class="{ active: (shown[entry.repository] ?? 0) === i }"
                :aria-label="`Screenshot ${i + 1} of ${entry.screenshots.length}`"
                @click="shown[entry.repository] = i"
              />
            </div>
          </template>
          <button
            v-else
            type="button"
            class="rz-extension-open rz-extension-placeholder"
            :aria-label="`Details of ${entry.title}`"
            @click="openDetails(entry)"
          >
            <span class="rz-extension-prompt">❯</span> {{ entry.id }}
          </button>
        </div>

        <div class="rz-extension-body">
          <header class="rz-extension-head">
            <!-- Not an <h3>: the site styles doc headings with `!important`. -->
            <div class="rz-extension-title" role="heading" aria-level="3">
              <a :href="`#${entry.id}`" @click.prevent="openDetails(entry)">{{ entry.title }}</a>
            </div>
            <span class="rz-extension-version">{{ entry.version }}</span>
          </header>
          <div class="rz-extension-byline">
            <span>{{ entry.repository }}</span>
            <span v-if="trusted(entry)" class="rz-extension-trusted">Trusted</span>
          </div>
          <p class="rz-extension-description">{{ entry.description }}</p>
          <ul v-if="contributions(entry).length" class="rz-extension-chips">
            <li v-for="chip in contributions(entry)" :key="chip">{{ chip }}</li>
          </ul>
          <div class="rz-extension-meta">
            <span>★ {{ entry.stars }}</span>
            <span>{{ platforms(entry) }}</span>
            <span v-if="updated(entry)">Updated {{ updated(entry) }}</span>
            <a v-if="homepage(entry)" :href="homepage(entry)!" target="_blank" rel="noopener">
              Homepage
            </a>
          </div>
          <div class="rz-extension-install">
            <code>{{ installCommand(entry) }}</code>
            <button type="button" @click="copy(entry)">
              {{ copied === entry.repository ? "Copied" : "Copy" }}
            </button>
          </div>
        </div>
      </article>
    </div>

    <dialog
      ref="dialog"
      class="rz-extension-dialog"
      :aria-label="opened ? `${opened.title} details` : undefined"
      @click="onDialogClick"
      @close="onDialogClose"
    >
      <div v-if="opened" class="rz-extension-panel">
        <header class="rz-extension-panel-head">
          <div>
            <div class="rz-extension-panel-title" role="heading" aria-level="2">
              {{ opened.title }}
              <span class="rz-extension-version">{{ opened.version }}</span>
            </div>
            <div class="rz-extension-byline">
              <span>{{ opened.repository }}</span>
              <span v-if="trusted(opened)" class="rz-extension-trusted">Trusted</span>
            </div>
          </div>
          <button type="button" class="rz-extension-close" aria-label="Close" @click="closeDetails">
            <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 4l8 8M12 4l-8 8" /></svg>
          </button>
        </header>

        <figure v-if="opened.screenshots?.length" class="rz-extension-shot">
          <a :href="screenshotUrl(opened, opened.screenshots[shot])" target="_blank" rel="noopener">
            <img
              :src="screenshotUrl(opened, opened.screenshots[shot])"
              :alt="`${opened.title} screenshot ${shot + 1}`"
              decoding="async"
            />
          </a>
          <div v-if="opened.screenshots.length > 1" class="rz-extension-thumbs">
            <button
              v-for="(path, i) in opened.screenshots"
              :key="path"
              type="button"
              :class="{ active: shot === i }"
              :aria-label="`Screenshot ${i + 1} of ${opened.screenshots.length}`"
              @click="shot = i"
            >
              <img :src="screenshotUrl(opened, path)" alt="" loading="lazy" decoding="async" />
            </button>
          </div>
        </figure>

        <p class="rz-extension-panel-description">{{ opened.description }}</p>

        <dl class="rz-extension-facts">
          <template v-if="contributions(opened).length">
            <dt>Adds</dt>
            <dd>{{ contributions(opened).join(" · ") }}</dd>
          </template>
          <dt>Runs on</dt>
          <dd>{{ platforms(opened) }}</dd>
          <template v-if="updated(opened)">
            <dt>Updated</dt>
            <dd>{{ updated(opened) }}</dd>
          </template>
          <dt>Stars</dt>
          <dd>★ {{ opened.stars }}</dd>
        </dl>

        <div class="rz-extension-install rz-extension-install-full">
          <code>{{ installCommand(opened) }}</code>
          <button type="button" @click="copy(opened)">
            {{ copied === opened.repository ? "Copied" : "Copy" }}
          </button>
        </div>

        <footer class="rz-extension-links">
          <a :href="`https://github.com/${opened.repository}`" target="_blank" rel="noopener"
            >Repository ↗</a
          >
          <a :href="manifestUrl(opened)" target="_blank" rel="noopener">extension.toml ↗</a>
          <a v-if="homepage(opened)" :href="homepage(opened)!" target="_blank" rel="noopener"
            >Homepage ↗</a
          >
        </footer>
      </div>
    </dialog>
  </div>
</template>
