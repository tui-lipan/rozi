import { nextTick, onBeforeUnmount, onMounted, ref, watch, type Ref } from "vue";

/**
 * The install box's motion, for any of its tab rows: one highlight that
 * slides to the picked tab, and content that comes in from the picked tab's
 * side, the way the hero's Terminal / Desktop app header does it.
 *
 * The highlight is measured, since tabs differ in width. Until it has been
 * (the prerendered first paint), the row keeps the plain active-tab style,
 * so there is never a moment without one.
 */
export function useSlidingTabs(row: Ref<HTMLElement | null>, index: () => number) {
  /** Set once the thumb is in place; turns the per-tab highlight off. */
  const sliding = ref(false);
  /** Off for the first placement, so the thumb does not fly in from 0. */
  const moving = ref(false);
  const thumb = ref<Record<string, string>>({});

  function place() {
    const tab = row.value?.querySelectorAll<HTMLElement>(".lp-install-tab")[index()];
    if (!tab) return;
    thumb.value = { transform: `translateX(${tab.offsetLeft}px)`, width: `${tab.offsetWidth}px` };
    if (!sliding.value) {
      sliding.value = true;
      requestAnimationFrame(() => requestAnimationFrame(() => (moving.value = true)));
    }
    // On a phone the row scrolls: keep the picked tab in it.
    const box = row.value!;
    if (tab.offsetLeft < box.scrollLeft || tab.offsetLeft + tab.offsetWidth > box.scrollLeft + box.clientWidth) {
      box.scrollTo({ left: tab.offsetLeft - 12, behavior: moving.value ? "smooth" : "auto" });
    }
  }

  let observer: ResizeObserver | null = null;
  onMounted(() => {
    place();
    void document.fonts?.ready.then(place);
    // A tab's width changes when its "your system" dot appears.
    observer = new ResizeObserver(() => place());
    row.value?.querySelectorAll(".lp-install-tab").forEach((tab) => observer!.observe(tab));
  });
  onBeforeUnmount(() => observer?.disconnect());
  watch(index, () => nextTick(place));

  return { sliding, moving, thumb };
}

/** The classes for item `i` of a `.rz-swap` when item `active` is shown. */
export function swapSide(i: number, active: number) {
  return { active: i === active, before: i < active, after: i > active };
}
