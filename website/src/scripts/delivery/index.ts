/** Runs the delivery demo: the simulation, the canvas, the numbers and one stop button per sink. */
import { splashAt } from "../current/splash.ts";
import { motionIsReduced, onMotionChange, whileVisible } from "../motion.ts";
import { onThemeChange } from "../theme.ts";
import { Drawing } from "./drawing.ts";
import { formatPosition, startedSimulation, type DeliverySimulation } from "./simulation.ts";
import type { Tank } from "./tank.ts";

export interface Words {
  readonly sinks: readonly string[];
  readonly stop: string;
  readonly start: string;
  readonly stopNamed: string;
  readonly startNamed: string;
  readonly state: {
    readonly flowing: string;
    readonly stopped: string;
    readonly draining: string;
    readonly allStopped: string;
  };
}

const LONGEST_STEP = 0.05;
const NUMBERS_EVERY = 0.1;
/** With motion off nothing runs by itself: each press shows the picture this many seconds later. */
const STILL_JUMP = 9;

export function startDelivery(root: HTMLElement): void {
  const canvas = root.querySelector("canvas");
  const context = canvas?.getContext("2d");
  if (!canvas || !context) return;

  const simulation = startedSimulation();
  const drawing = new Drawing(root, canvas, context);
  const numbers = new Numbers(root, simulation);
  let frame = 0;
  let last = 0;
  let numbersIn = 0;

  const still = (): void => {
    drawing.paint(simulation, Infinity);
    numbers.write();
  };
  const tick = (time: number): void => {
    const seconds = Math.min(LONGEST_STEP, (time - last) / 1000);
    last = time;
    simulation.advance(seconds);
    drawing.paint(simulation, seconds);
    numbersIn -= seconds;
    if (numbersIn <= 0) {
      numbers.write();
      numbersIn = NUMBERS_EVERY;
    }
    frame = requestAnimationFrame(tick);
  };
  const pause = (): void => {
    cancelAnimationFrame(frame);
    frame = 0;
  };
  const resume = (): void => {
    if (frame) return;
    still();
    if (motionIsReduced()) return;
    last = performance.now();
    frame = requestAnimationFrame(tick);
  };

  const tracks = named(root, "track");
  for (const [index, track] of tracks.entries()) {
    const tank = drawing.tanks[index];
    if (tank) followPointer(track, tank);
  }
  for (const [index, button] of named(root, "button").entries()) {
    button.addEventListener("click", () => {
      const release = simulation.readings().sinks[index]?.mode === "stopped";
      if (release) simulation.start(index);
      else simulation.stop(index);
      if (motionIsReduced()) {
        jump(simulation, STILL_JUMP);
        still();
        return;
      }
      const tank = drawing.tanks[index];
      if (release) tank?.release();
      else tank?.stop();
      splashAt(tracks[index] ?? button, release ? 3 : 2, "--water");
      numbers.write();
    });
  }

  const measure = (): void => {
    drawing.measure();
    drawing.paint(simulation, 0);
  };
  new ResizeObserver(measure).observe(canvas);
  onThemeChange(measure);
  let visible = false;
  whileVisible(
    root,
    () => {
      visible = true;
      resume();
    },
    () => {
      visible = false;
      pause();
    },
  );
  onMotionChange(() => {
    pause();
    if (visible) resume();
  });
}

/** The track has no children, so an event's offset is its place in the tank's box. */
function followPointer(track: HTMLElement, tank: Tank): void {
  let from: { x: number; y: number; at: number } | undefined;
  const forget = (): void => {
    from = undefined;
  };
  track.addEventListener("pointermove", ({ offsetX: x, offsetY: y, timeStamp: at }) => {
    const seconds = from ? (at - from.at) / 1000 : 0;
    if (from && seconds > 0 && seconds < 0.2 && !motionIsReduced()) {
      tank.stir(x, y, (x - from.x) / seconds, (y - from.y) / seconds);
    }
    from = { x, y, at };
  });
  track.addEventListener("pointerdown", (event) => {
    if (!motionIsReduced()) tank.strike(event.offsetX);
  });
  track.addEventListener("pointerleave", forget);
  track.addEventListener("pointercancel", forget);
}

function jump(simulation: DeliverySimulation, seconds: number): void {
  for (let step = 0; step < seconds / LONGEST_STEP; step += 1) simulation.advance(LONGEST_STEP);
}

class Numbers {
  readonly #simulation: DeliverySimulation;
  readonly #words: Words;
  readonly #number = new Intl.NumberFormat(document.documentElement.lang);
  readonly #sinks: HTMLElement[];
  readonly #landed: HTMLElement[];
  readonly #waiting: HTMLElement[];
  readonly #buttons: HTMLElement[];
  readonly #overall: HTMLElement[];

  constructor(root: HTMLElement, simulation: DeliverySimulation) {
    this.#simulation = simulation;
    this.#words = JSON.parse(named(root, "words")[0]?.textContent ?? "{}") as Words;
    this.#sinks = named(root, "sink");
    this.#landed = named(root, "landed");
    this.#waiting = named(root, "waiting");
    this.#buttons = named(root, "button");
    this.#overall = [...named(root, "read"), ...named(root, "confirmed"), ...named(root, "state")];
  }

  write(): void {
    const { read, confirmed, sinks } = this.#simulation.readings();
    for (const [index, { mode, landed, waiting }] of sinks.entries()) {
      const element = this.#sinks[index];
      if (element) element.dataset["mode"] = mode;
      say(this.#landed[index], this.#number.format(landed));
      say(this.#waiting[index], this.#number.format(waiting));
      this.#label(index, mode === "stopped");
    }
    say(this.#overall[0], formatPosition(read));
    say(this.#overall[1], formatPosition(confirmed));
    say(this.#overall[2], this.#state());
  }

  #label(index: number, stopped: boolean): void {
    const button = this.#buttons[index];
    const { stop, start, stopNamed, startNamed, sinks } = this.#words;
    say(button, stopped ? start : stop);
    button?.setAttribute("aria-label", (stopped ? startNamed : stopNamed).replace("{sink}", sinks[index] ?? ""));
  }

  #state(): string {
    const { sinks, heldBy } = this.#simulation.readings();
    const { state, sinks: names } = this.#words;
    if (heldBy === undefined) return state.flowing;
    if (sinks.every(({ mode }) => mode === "stopped")) return state.allStopped;
    const line = sinks[heldBy]?.mode === "stopped" ? state.stopped : state.draining;
    return line.replace("{sink}", names[heldBy] ?? "");
  }
}

function named(root: HTMLElement, name: string): HTMLElement[] {
  return [...root.querySelectorAll<HTMLElement>(`[data-delivery="${name}"]`)];
}

/** Writes only what changed, so a live region speaks once per change. */
function say(element: HTMLElement | undefined, text: string): void {
  if (element && element.textContent !== text) element.textContent = text;
}
