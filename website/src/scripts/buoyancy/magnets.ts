/** Buttons and links lean towards a mouse that is over them, and splash the water when pressed. */
import { splash, splashAt } from "../current/splash";
import { motionIsReduced, onMotionChange } from "../motion";
import { sleep, wake } from "./loop";
import { advance, isAtRest, settle, springAt } from "./spring";

const TARGETS = "#hero .button, #start .button, #start nav a, #tools .link";
const PULL = { stiffness: 240, damping: 15, mass: 1 };
const MAX_X = 6;
const MAX_Y = 4;
const POWER = 1.5;

function attract(element: HTMLElement): void {
  const x = springAt(0, PULL);
  const y = springAt(0, PULL);

  const release = (): void => {
    settle(x, 0);
    settle(y, 0);
    element.style.removeProperty("translate");
  };
  const move = (seconds: number): boolean => {
    advance(x, seconds);
    advance(y, seconds);
    const still = isAtRest(x, 0.05) && isAtRest(y, 0.05);
    if (still && x.target === 0 && y.target === 0) {
      release();
      return false;
    }
    element.style.translate = `${x.value.toFixed(2)}px ${y.value.toFixed(2)}px`;
    return !still;
  };

  element.addEventListener("pointermove", (event) => {
    if (event.pointerType !== "mouse" || motionIsReduced()) return;
    const box = element.getBoundingClientRect();
    const across = (event.clientX - (box.left - x.value)) / box.width - 0.5;
    const down = (event.clientY - (box.top - y.value)) / box.height - 0.5;
    x.target = Math.round(across * 2 * MAX_X);
    y.target = Math.round(down * 2 * MAX_Y);
    wake(move);
  });
  element.addEventListener("pointerleave", () => {
    x.target = 0;
    y.target = 0;
    if (!motionIsReduced()) wake(move);
  });
  element.addEventListener("pointerdown", (event) => {
    if (!motionIsReduced()) splash({ x: event.clientX, y: event.clientY, power: POWER });
  });
  /* A click from the keyboard has no pointer behind it, and says so with a count of 0. */
  element.addEventListener("click", (event) => {
    if (event.detail === 0 && !motionIsReduced()) splashAt(element, POWER);
  });
  onMotionChange(() => {
    if (!motionIsReduced()) return;
    sleep(move);
    release();
  });
}

export function startMagnets(): void {
  document.querySelectorAll<HTMLElement>(TARGETS).forEach(attract);
}
