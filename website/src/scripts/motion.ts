/** Shared by every animated part of the page: honour reduced motion, and never work off screen. */
const reduced = matchMedia("(prefers-reduced-motion: reduce)");

export function motionIsReduced(): boolean {
  return reduced.matches;
}

/** Calls back when the visitor turns reduced motion on or off. */
export function onMotionChange(callback: () => void): void {
  reduced.addEventListener("change", callback);
}

/** Calls `enter` when the element comes near the viewport and `leave` when it goes, for as long as the page lives. */
export function whileVisible(element: Element, enter: () => void, leave: () => void, margin = "0px"): void {
  new IntersectionObserver(
    (entries) => {
      const last = entries.at(-1);
      if (last) (last.isIntersecting ? enter : leave)();
    },
    { rootMargin: margin },
  ).observe(element);
}
