<script setup lang="ts">
import { installMode, switchLikely, type InstallMode } from "./installMode";

/**
 * Terminal or Desktop, in a gallery's title bar where the badge would be. It is the hero's choice
 * (`installMode`), so flipping it on one frame flips every picture on the page that has both.
 */
const SIDES: { id: InstallMode; label: string; title: string }[] = [
  { id: "cli", label: "Terminal", title: "Show rozi in a terminal" },
  { id: "app", label: "Desktop", title: "Show rozi-desktop" },
];
</script>

<template>
  <span class="rz-front" role="group" aria-label="Show rozi in" :data-front="installMode" @pointerenter="switchLikely = true" @focusin="switchLikely = true">
    <span class="rz-front-thumb" aria-hidden="true"></span>
    <button
      v-for="side in SIDES"
      :key="side.id"
      type="button"
      :class="{ active: installMode === side.id }"
      :aria-pressed="installMode === side.id"
      :title="side.title"
      @click="installMode = side.id"
    >
      {{ side.label }}
    </button>
  </span>
</template>
