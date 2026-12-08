/**
 * How every gallery on the site switches pictures, with the move the install
 * box's tabs use: the next picture slides in a little from the side the
 * reader moved toward and comes up out of a slight blur, while the last one
 * slides out the other way and fades.
 *
 * The CSS keeps every item but the active one hidden; the animations here
 * run on top of that and leave nothing behind when they end.
 */
const MS = 450;
const SHIFT = 24;

export function stageSwap(incoming: HTMLElement, outgoing: HTMLElement | undefined, forward: boolean) {
  if (!outgoing || outgoing === incoming || window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const dir = forward ? 1 : -1;
  const easing = "cubic-bezier(0.3, 1.1, 0.45, 1)";
  incoming.getAnimations().forEach((a) => a.cancel());
  outgoing.getAnimations().forEach((a) => a.cancel());
  incoming.animate(
    [
      { opacity: 0, transform: `translateX(${dir * SHIFT}px)`, filter: "blur(4px)" },
      { opacity: 1, transform: "none", filter: "blur(0)" },
    ],
    { duration: MS, easing },
  );
  outgoing.animate(
    [
      { opacity: 1, transform: "none", filter: "blur(0)", zIndex: 1 },
      { opacity: 0, transform: `translateX(${-dir * SHIFT}px)`, filter: "blur(4px)", zIndex: 1 },
    ],
    { duration: MS * 0.8, easing: "ease-in" },
  );
}
