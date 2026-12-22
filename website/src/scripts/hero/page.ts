/** Puts the moving strands over the still ones, and wires the hero's buttons to them. */
import { motionIsReduced, onMotionChange, whileVisible } from "../motion";
import { darkIsOn, onThemeChange, token } from "../theme";
import { course } from "./course";
import { Flow } from "./flow";
import { mesh, type Mesh } from "./mesh";
import { Scene, type Colour, type Palette } from "./scene";

/** Past this, more pixels cost time and show nothing. */
const SHARPEST = 2;
/** The strands run behind the text from here on; `Hero.astro` changes its layout at the same width. */
const WIDE = 1152;
/** A tab that slept must not wake up with one giant step. */
const LONGEST_STEP = 0.05;

export function mountHero(root: HTMLElement): void {
  const stream = root.querySelector<HTMLElement>("[data-stream]");
  const canvas = root.querySelector<HTMLCanvasElement>("canvas");
  if (!stream || !canvas) return;

  const flow = new Flow();
  const pointer = followPointer(root, stream);
  let scene: Scene | null = null;
  let commitStart = 0;

  const paint = (): void => scene?.draw(flow.frame(pointer()));
  const fit = (): void => {
    if (!scene) return;
    const drawn = meshFor(stream);
    commitStart = drawn.from;
    scene.resize(drawn, stream.clientWidth, stream.clientHeight, Math.min(devicePixelRatio, SHARPEST));
    paint();
  };
  const recolour = (): void => {
    scene?.recolour(palette());
    paint();
  };
  const loop = new Loop((seconds) => {
    flow.tick(seconds);
    paint();
  });

  const setLive = (live: boolean): void => {
    root.toggleAttribute("data-live", live);
    root.querySelectorAll<HTMLButtonElement>("[data-sink]").forEach((button) => {
      button.disabled = !live;
    });
    loop.allow(live);
  };

  /** Moving strands where they may move and can be drawn, the still drawing and no controls everywhere else. */
  const settle = (): void => {
    if (!motionIsReduced()) scene ??= Scene.open(canvas);
    setLive(scene !== null && !motionIsReduced());
    recolour();
    fit();
  };

  canvas.addEventListener("webglcontextlost", (event) => {
    // Without this the browser never offers the context again.
    event.preventDefault();
    scene = null;
    setLive(false);
  });
  canvas.addEventListener("webglcontextrestored", settle);
  onMotionChange(settle);
  onThemeChange(recolour);
  new ResizeObserver(fit).observe(stream);
  whileVisible(
    stream,
    () => loop.show(true),
    () => loop.show(false),
  );
  wireControls(root, flow, loop, () => commitStart);
  settle();
}

/** Every control that changes the drawing also sets it moving again, so a press always shows. */
function wireControls(root: HTMLElement, flow: Flow, loop: Loop, commitStart: () => number): void {
  const motion = root.querySelector<HTMLButtonElement>("[data-motion]");
  const run = (running: boolean): void => {
    loop.run(running);
    if (motion) motion.textContent = (running ? motion.dataset["pause"] : motion.dataset["play"]) ?? "";
  };
  motion?.addEventListener("click", () => run(!loop.running));

  root.querySelector("[data-commit]")?.addEventListener("click", () => {
    run(true);
    flow.commit(commitStart());
    pulse(root.querySelector("[data-documents]"));
  });
  root.querySelectorAll<HTMLButtonElement>("[data-sink]").forEach((button, sink) => {
    button.addEventListener("click", () => {
      run(true);
      const paused = button.toggleAttribute("data-paused");
      const action = button.querySelector("[data-action]");
      if (action) action.textContent = (paused ? button.dataset["release"] : button.dataset["hold"]) ?? "";
      flow.pause(sink, paused);
    });
  });
}

function meshFor({ clientWidth, clientHeight }: HTMLElement): Mesh {
  return mesh(course(innerWidth >= WIDE ? "wide" : "narrow"), clientWidth, clientHeight);
}

/** Runs only while the drawing may move, is on screen, and the visitor hasn't stopped it. */
class Loop {
  readonly #step: (seconds: number) => void;
  #request = 0;
  #last = 0;
  #allowed = false;
  #visible = false;
  #running = true;

  constructor(step: (seconds: number) => void) {
    this.#step = step;
  }

  get running(): boolean {
    return this.#running;
  }

  allow(allowed: boolean): void {
    this.#allowed = allowed;
    this.#settle();
  }

  show(visible: boolean): void {
    this.#visible = visible;
    this.#settle();
  }

  run(running: boolean): void {
    this.#running = running;
    this.#settle();
  }

  #settle(): void {
    cancelAnimationFrame(this.#request);
    if (!this.#allowed || !this.#visible || !this.#running) return;
    this.#last = performance.now();
    this.#request = requestAnimationFrame(this.#tick);
  }

  readonly #tick = (now: number): void => {
    this.#step(Math.min(LONGEST_STEP, Math.max(0, now - this.#last) / 1000));
    this.#last = now;
    this.#request = requestAnimationFrame(this.#tick);
  };
}

/** The pointer in the drawing's own pixels, easing in and out instead of jumping. */
function followPointer(root: HTMLElement, stream: HTMLElement): () => readonly [number, number, number] {
  let x = 0;
  let y = 0;
  let strength = 0;
  let wanted = 0;
  root.addEventListener("pointermove", (event) => {
    if (event.pointerType !== "mouse") return;
    const box = stream.getBoundingClientRect();
    x = event.clientX - box.left;
    y = event.clientY - box.top;
    wanted = 1;
  });
  root.addEventListener("pointerleave", () => {
    wanted = 0;
  });
  return () => {
    strength += (wanted - strength) * 0.08;
    return [x, y, strength];
  };
}

function pulse(element: Element | null): void {
  element?.animate([{ scale: 1 }, { scale: 1.12 }, { scale: 1 }], { duration: 420, delay: 420, easing: "ease-out" });
}

function palette(): Palette {
  const dark = darkIsOn();
  return {
    tables: [rgb(token("--stream-users")), rgb(token("--stream-orders")), rgb(token("--stream-addresses"))],
    water: rgb(token("--water")),
    glow: dark ? 0.75 : 0,
    line: dark ? 0.3 : 0.34,
  };
}

function rgb(hex: string): Colour {
  const value = Number.parseInt(hex.replace("#", ""), 16);
  return [(value >> 16) / 255, ((value >> 8) & 255) / 255, (value & 255) / 255];
}
