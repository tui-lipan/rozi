<script setup lang="ts">
import { useData, withBase } from "vitepress";

/* The bar across the top of the pages that own their chrome: the landing page and the extension
   gallery. `current` marks the link to the page it is on. */
defineProps<{ current?: "extensions" }>();

const { theme } = useData();
const GITHUB = "https://github.com/tui-lipan/rozi";
const SPONSOR = "https://github.com/sponsors/Razuer";
</script>

<template>
  <!-- Every link stays on the bar at every width; the 720px block in
       landing.css tightens them until they fit rather than hiding them
       behind a button. -->
  <header class="lp-top">
    <a class="lp-brand" :href="withBase('/')">
      <img :src="withBase('/logo.svg')" alt="" width="24" height="24" />
      <span class="lp-brand-name">rozi</span>
      <span class="lp-chip">v{{ theme.roziVersion }}</span>
    </a>
    <span class="lp-top-spacer" />
    <a class="lp-top-link" :href="withBase('/getting-started')">Docs</a>
    <a
      class="lp-top-link"
      :class="{ current: current === 'extensions' }"
      :href="withBase('/extension-gallery')"
      >Extensions</a
    >
    <a
      class="lp-top-link"
      href="https://tui-lipan.dev"
      target="_blank"
      rel="noopener noreferrer"
      >tui-lipan ↗</a
    >
    <a
      class="lp-top-link lp-sponsor"
      :href="SPONSOR"
      target="_blank"
      rel="noopener noreferrer"
    >
      <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
        <path
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linecap="round"
          stroke-linejoin="round"
          d="M8 14.25s-5.5-3.4-5.5-7.5a3.25 3.25 0 0 1 5.5-2.35A3.25 3.25 0 0 1 13.5 6.75c0 4.1-5.5 7.5-5.5 7.5z"
        />
      </svg>
      <span>Sponsor</span>
    </a>
    <a
      class="lp-top-github"
      :href="GITHUB"
      target="_blank"
      rel="noopener noreferrer"
      >GitHub ↗</a
    >
  </header>
</template>
