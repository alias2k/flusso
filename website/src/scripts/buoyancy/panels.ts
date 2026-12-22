/** Panels float: scrolling drags them behind, a mouse tilts them, a press dips them, and springs bring them level. */
import { motionIsReduced, onMotionChange } from "../motion";
import { sleep, wake } from "./loop";
import { advance, isAtRest, push, settle, softLimit, springAt, type Spring, type Tuning } from "./spring";

/** The Schema stage floats as one body, because the strands between its panels are drawn from their positions. */
const PANELS =
  "#schema .stage, #schema .deployment .panel-box, #queries .panel-box, #tools .panel-box, #start .panel-box";

const MAX_LAG = 14;
const MAX_TILT = 3;
/** Wider panels tilt less, so that their edges travel as far as this width's. */
const FULL_TILT_WIDTH = 560;
const REACH = 110;
const PERSPECTIVE = 1400;
/** How long after the mouse stops a panel starts to level out, which is what keeps its text sharp. */
const CALM_AFTER = 450;
const SCROLL_PUSH = 3;
const LONGEST_SCROLL = 90;
const DIP = -260;

const TILT: Tuning = { stiffness: 110, damping: 11, mass: 1 };
const DEPTH: Tuning = { stiffness: 190, damping: 13, mass: 1 };

interface Panel {
  readonly element: HTMLElement;
  readonly lag: Spring;
  readonly pitch: Spring;
  readonly yaw: Spring;
  readonly depth: Spring;
  left: number;
  top: number;
  width: number;
  height: number;
}

function floating(element: HTMLElement, index: number): Panel {
  const mass = 1 + (index % 3) * 0.45;
  return {
    element,
    lag: springAt(0, { stiffness: 95, damping: 10, mass }),
    pitch: springAt(0, TILT),
    yaw: springAt(0, TILT),
    depth: springAt(0, DEPTH),
    left: 0,
    top: 0,
    width: 0,
    height: 0,
  };
}

/** Where the panel lies in the page when level: offsets leave transforms out. */
function measure(panel: Panel): void {
  let left = 0;
  let top = 0;
  for (let at: Element | null = panel.element; at instanceof HTMLElement; at = at.offsetParent) {
    left += at.offsetLeft;
    top += at.offsetTop;
  }
  Object.assign(panel, { left, top, width: panel.element.offsetWidth, height: panel.element.offsetHeight });
}

export function startPanels(): void {
  const panels = [...document.querySelectorAll<HTMLElement>(PANELS)].map(floating);
  let scrolled = window.scrollY;
  let pointedAt = 0;

  const level = (panel: Panel): void => {
    for (const spring of [panel.lag, panel.pitch, panel.yaw, panel.depth]) settle(spring, 0);
    panel.element.style.removeProperty("transform");
    panel.element.style.removeProperty("will-change");
  };

  const move = (seconds: number, now: number): boolean => {
    const scroll = window.scrollY;
    const travelled = Math.max(-LONGEST_SCROLL, Math.min(LONGEST_SCROLL, scroll - scrolled));
    scrolled = scroll;
    const calm = now - pointedAt > CALM_AFTER;
    let anyMoves = false;

    for (const panel of panels) {
      const { lag, pitch, yaw, depth } = panel;
      const near = panel.top < scroll + window.innerHeight * 1.5 && panel.top + panel.height > scroll - 400;
      if (near && travelled !== 0) push(lag, travelled * SCROLL_PUSH);
      if (calm) {
        pitch.target = 0;
        yaw.target = 0;
      }
      for (const spring of [lag, pitch, yaw, depth]) advance(spring, seconds);

      const rests =
        lag.target === 0 &&
        pitch.target === 0 &&
        yaw.target === 0 &&
        isAtRest(lag, 0.05) &&
        isAtRest(pitch, 0.01) &&
        isAtRest(yaw, 0.01) &&
        isAtRest(depth, 0.1);
      if (rests) {
        if (panel.element.style.transform !== "") level(panel);
        continue;
      }
      anyMoves = true;
      const y = softLimit(lag.value, MAX_LAG).toFixed(2);
      const tilt = `rotateX(${pitch.value.toFixed(3)}deg) rotateY(${yaw.value.toFixed(3)}deg)`;
      panel.element.style.willChange = "transform";
      panel.element.style.transform = `perspective(${PERSPECTIVE}px) translate3d(0, ${y}px, ${depth.value.toFixed(2)}px) ${tilt}`;
    }
    return anyMoves;
  };

  const measureAll = (): void => panels.forEach(measure);
  new ResizeObserver(measureAll).observe(document.body);

  window.addEventListener(
    "scroll",
    () => {
      if (motionIsReduced()) scrolled = window.scrollY;
      else wake(move);
    },
    { passive: true },
  );

  window.addEventListener(
    "pointermove",
    (event) => {
      if (event.pointerType !== "mouse" || motionIsReduced()) return;
      const x = event.pageX;
      const y = event.pageY;
      let touched = false;
      for (const panel of panels) {
        const outside = Math.hypot(
          Math.max(panel.left - x, 0, x - panel.left - panel.width),
          Math.max(panel.top - y, 0, y - panel.top - panel.height),
        );
        const strength = Math.max(0, 1 - outside / REACH) * MAX_TILT * Math.min(1, FULL_TILT_WIDTH / panel.width);
        const across = (x - panel.left) / panel.width - 0.5;
        const down = (y - panel.top) / panel.height - 0.5;
        panel.yaw.target = Math.max(-1, Math.min(1, across * 2)) * strength;
        panel.pitch.target = Math.max(-1, Math.min(1, down * 2)) * -strength;
        touched ||= strength > 0;
      }
      pointedAt = event.timeStamp;
      if (touched) wake(move);
    },
    { passive: true },
  );

  for (const panel of panels) {
    panel.element.addEventListener("pointerdown", () => {
      if (motionIsReduced()) return;
      push(panel.depth, DIP);
      wake(move);
    });
  }

  onMotionChange(() => {
    if (!motionIsReduced()) return;
    sleep(move);
    panels.forEach(level);
  });
}
