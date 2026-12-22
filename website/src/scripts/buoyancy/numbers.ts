/** The measured numbers count up on a spring the first time they are seen, and end as the exact text they began as. */
import { motionIsReduced, onMotionChange } from "../motion";
import { sleep, wake } from "./loop";
import { advance, isAtRest, springAt } from "./spring";

const COUNT = { stiffness: 26, damping: 7.2, mass: 1 };

function countUp(element: HTMLElement): void {
  const value = Number(element.dataset["count"]);
  const format = new Intl.NumberFormat(document.documentElement.lang, { useGrouping: "always" });
  const final = element.textContent;
  const spring = springAt(0, COUNT);
  spring.target = 1;

  const finish = (): void => {
    observer.disconnect();
    sleep(count);
    element.textContent = final;
    element.style.removeProperty("min-width");
  };
  const count = (seconds: number): boolean => {
    advance(spring, seconds);
    if (isAtRest(spring, 0.5 / Math.max(value, 100))) {
      finish();
      return false;
    }
    element.textContent = format.format(Math.round(Math.max(0, spring.value) * value));
    return true;
  };

  let seenBefore = false;
  let holds = false;
  const observer = new IntersectionObserver(
    (entries) => {
      const last = entries.at(-1);
      if (!last) return;
      if (!seenBefore) {
        seenBefore = true;
        if (last.isIntersecting) observer.disconnect();
        return;
      }
      if (!last.isIntersecting || motionIsReduced()) return;
      if (!holds) {
        holds = true;
        element.style.minWidth = `${last.boundingClientRect.width}px`;
        element.textContent = format.format(0);
      }
      if (last.intersectionRatio < 0.5) return;
      observer.disconnect();
      wake(count);
    },
    { threshold: [0, 0.5] },
  );
  observer.observe(element);
  onMotionChange(() => {
    if (motionIsReduced()) finish();
  });
}

export function startNumbers(): void {
  document.querySelectorAll<HTMLElement>("#speed [data-count]").forEach(countUp);
}
