<script setup lang="ts">
import SiteFooter from "./SiteFooter.vue";
import SiteTop from "./SiteTop.vue";

/**
 * The extension gallery as a page of its own, in the landing page's chrome rather than the docs
 * layout: a gallery is browsed, so it gets the full width. The words and the gallery still come
 * from `extension-gallery.md`, rendered by <Content />, so GitHub, the site search, and this page
 * read one source.
 */
</script>

<template>
  <div class="lp xp">
    <div class="lp-bg" aria-hidden="true">
      <span class="lp-bg-bloom b1"></span>
      <span class="lp-bg-grid"></span>
    </div>
    <SiteTop current="extensions" />
    <main class="lp-main">
      <Content class="xp-content" />
    </main>
    <SiteFooter />
  </div>
</template>
