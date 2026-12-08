<script setup lang="ts">
import { ref } from "vue";
import { withBase } from "vitepress";

/**
 * A code panel with a row of tabs: one sample on screen, a note under it, and
 * a link to the page that explains it. The config samples and the scripting
 * samples are both this, so the two read and move as one widget.
 *
 * Every sample and note is rendered, stacked in one cell, so the panel takes
 * the height of the tallest and switching tabs never moves the page. Give a
 * set's samples the same number of lines, or the short ones leave a gap.
 */
export type Snip = {
  id: string;
  note: string;
  doc: string;
  /** Highlighted HTML, from a constant in this repository. */
  html: string;
};

defineProps<{ label: string; snips: Snip[]; more?: string }>();
const active = ref(0);
</script>

<template>
  <div class="lp-snips">
    <div class="lp-snip-tabs" role="tablist" :aria-label="label">
      <button
        v-for="(snip, i) in snips"
        :key="snip.id"
        type="button"
        role="tab"
        class="lp-snip-tab"
        :class="{ active: i === active }"
        :aria-selected="i === active"
        @click="active = i"
      >
        {{ snip.id }}
      </button>
    </div>

    <div class="lp-snip-body rz-swap">
      <pre
        v-for="(snip, i) in snips"
        :key="snip.id"
        :class="{ active: i === active }"
        :aria-hidden="i !== active"
      ><code v-html="snip.html"></code></pre>
    </div>

    <!-- Notes wrap to different lengths on a narrow screen; stacked too. -->
    <div class="lp-snip-notes rz-swap">
      <p
        v-for="(snip, i) in snips"
        :key="snip.id"
        class="lp-snip-note"
        :class="{ active: i === active }"
        :aria-hidden="i !== active"
      >
        <span>{{ snip.note }}</span>
        <a :href="withBase(snip.doc)">{{ more ?? "Reference" }} →</a>
      </p>
    </div>
  </div>
</template>
