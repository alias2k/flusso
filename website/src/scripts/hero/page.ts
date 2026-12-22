/** Puts the moving strands over the still ones, and wires the hero's buttons to them. */
import { motionIsReduced, whileVisible } from "../motion";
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
  if (!stream || !canvas || motionIsReduced()) return;
  const scene = Scene.open(canvas);
  if (!scene) return;

  const flow = new Flow();
  const pointer = followPointer(root, stream);
  let drawn: Mesh = fit(scene, stream);
  scene.recolour(palette());
  onThemeChange(() => scene.recolour(palette()));
  new ResizeObserver(() => {
    drawn = fit(scene, stream);
    scene.draw(flow.frame(pointer()));
  }).observe(stream);

  const loop = runLoop((seconds) => {
    flow.tick(seconds);
    scene.draw(flow.frame(pointer()));
  });
  whileVisible(stream, loop.enter, loop.leave);
  root.dataset["live"] = "";

  wireSinks(root, flow);
  root.querySelector("[data-commit]")?.addEventListener("click", () => {
    flow.commit(drawn.from);
    pulse(root.querySelector("[data-documents]"));
  });
  const motion = root.querySelector<HTMLButtonElement>("[data-motion]");
  motion?.addEventListener("click", () => {
    const stopped = loop.toggle();
    motion.textContent = (stopped ? motion.dataset["play"] : motion.dataset["pause"]) ?? "";
  });
}

function wireSinks(root: HTMLElement, flow: Flow): void {
  root.querySelectorAll<HTMLButtonElement>("[data-sink]").forEach((button, sink) => {
    button.addEventListener("click", () => {
      const paused = button.toggleAttribute("data-paused");
      const action = button.querySelector("[data-action]");
      if (action) action.textContent = (paused ? button.dataset["release"] : button.dataset["hold"]) ?? "";
      flow.pause(sink, paused);
    });
  });
}

function fit(scene: Scene, stream: HTMLElement): Mesh {
  const { clientWidth: width, clientHeight: height } = stream;
  const next = mesh(course(innerWidth >= WIDE ? "wide" : "narrow"), width, height);
  scene.resize(next, width, height, Math.min(devicePixelRatio, SHARPEST));
  return next;
}

/** Runs while the drawing is on screen and the visitor hasn't stopped it. */
function runLoop(step: (seconds: number) => void) {
  let request = 0;
  let last = 0;
  let visible = false;
  let stopped = false;
  const tick = (now: number): void => {
    step(Math.min(LONGEST_STEP, (now - last) / 1000));
    last = now;
    request = requestAnimationFrame(tick);
  };
  const settle = (): void => {
    cancelAnimationFrame(request);
    if (!visible || stopped) return;
    last = performance.now();
    request = requestAnimationFrame(tick);
  };
  return {
    enter: (): void => {
      visible = true;
      settle();
    },
    leave: (): void => {
      visible = false;
      settle();
    },
    toggle: (): boolean => {
      stopped = !stopped;
      settle();
      return stopped;
    },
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
