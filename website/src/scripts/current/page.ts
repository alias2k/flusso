/** Lays the fluid under the page: measures where it may run, feeds it every push, and works the hero's controls. */
import { course } from "../hero/course";
import { motionIsReduced, onMotionChange } from "../motion";
import { darkIsOn, onThemeChange, token } from "../theme";
import { Front, Pacer, Scrolling, Valve, Waves } from "./motion";
import { reach, route, type Box, type Ground, type Route } from "./route";
import { onSplash, splashAt } from "./splash";
import { QUALITIES, Fluid, type Colour, type Palette } from "./fluid";

/** `Hero.astro` changes its layout at the same width. */
const WIDE = 1152;
/** A tab that slept must not wake up with one giant step. */
const LONGEST_STEP = 1 / 30;
/** How far down the viewport the stream's front keeps. */
const LEAD = 0.9;
/** The simulation goes a little past the edges, so nothing pops in at them. */
const OVERLAP = 160;
/** What the fluid parts around. Text inside a panel is covered by the panel. */
const SOLID =
  "main .panel-box, main .program, main .output, main .controls .actions, main h1, main h2, main h3, main p, main dl > div, main pre, main .button, main [role=tablist], footer p, footer ul";

const TABLE_COLOURS = ["--stream-users", "--stream-orders", "--stream-addresses"] as const;

const PANEL = ".panel-box, .program, .output, .button";

export function mountCurrent(canvas: HTMLCanvasElement, hero: HTMLElement): void {
  const current = new Current(canvas, hero);
  wireHero(hero, current);
  onThemeChange(() => current.recolour());
  onMotionChange(() => current.settle());
  current.settle();
}

class Current {
  readonly #canvas: HTMLCanvasElement;
  readonly #hero: HTMLElement;
  readonly #front = new Front();
  readonly #scrolling = new Scrolling();
  readonly #waves = new Waves();
  readonly #pointer = new Pointer();
  readonly #pacer = new Pacer();
  readonly valves = [new Valve(), new Valve(), new Valve()] as const;
  #palette = palette();
  #fluid: Fluid | null = null;
  #route: Route | null = null;
  #quality = Math.min(innerWidth, innerHeight) < 600 || navigator.hardwareConcurrency <= 4 ? 3 : 0;
  #request = 0;
  #last = 0;
  #scroll = scrollY;
  #surge = 0;
  /** Slow even at the cheapest quality: the still strands take over for the rest of the visit. */
  #tooSlow = false;
  running = true;

  constructor(canvas: HTMLCanvasElement, hero: HTMLElement) {
    this.#canvas = canvas;
    this.#hero = hero;
    canvas.addEventListener("webglcontextlost", (event) => {
      // Without this the browser never offers the context again.
      event.preventDefault();
      this.#fluid = null;
      this.#show();
    });
    canvas.addEventListener("webglcontextrestored", () => this.settle());
    document.addEventListener("visibilitychange", () => this.#show());
    addEventListener("resize", () => this.#fit());
    // The page grows and shrinks as fonts arrive, tabs open and demos fill.
    new ResizeObserver(() => this.#measure()).observe(document.body);
    onSplash(({ x, y, power, colour }) => {
      this.#waves.add(x, y, power, colour === undefined ? this.#palette.water : rgb(token(colour)));
    });
    addEventListener("pointerdown", ({ clientX, clientY, isPrimary }) => {
      if (isPrimary) this.#waves.add(clientX, clientY, 1.6, this.#palette.water);
    });
  }

  settle(): void {
    if (!motionIsReduced() && !this.#fluid) {
      this.#fluid = Fluid.open(this.#canvas, quality(this.#quality), this.#palette);
      this.#fit();
    }
    this.#show();
  }

  run(running: boolean): void {
    this.running = running;
    this.#show();
  }

  recolour(): void {
    this.#palette = palette();
    this.#fluid?.recolour(this.#palette);
  }

  /** The whole stream speeds up for a moment. */
  surge(): void {
    this.#surge = 1.6;
  }

  #show(): void {
    cancelAnimationFrame(this.#request);
    const able = this.#fluid !== null && !this.#tooSlow && !motionIsReduced();
    this.#hero.toggleAttribute("data-live", able);
    this.#hero.querySelectorAll<HTMLButtonElement>("[data-sink]").forEach((button) => {
      button.disabled = !able;
    });
    document.documentElement.toggleAttribute("data-flowing", able && this.running);
    if (!able || !this.running || document.hidden) return;
    this.#last = performance.now();
    this.#pacer.restart();
    this.#scroll = scrollY;
    this.#request = requestAnimationFrame(this.#tick);
  }

  #fit(): void {
    this.#fluid?.resize(this.#canvas.clientWidth, this.#canvas.clientHeight, quality(this.#quality));
    this.#measure();
  }

  #measure(): void {
    if (!this.#fluid) return;
    this.#route = route(ground(this.#hero));
    this.#fluid.lay(this.#route);
    this.#fluid.build(solids());
  }

  readonly #tick = (now: number): void => {
    this.#request = requestAnimationFrame(this.#tick);
    const between = (now - this.#last) / 1000;
    this.#last = now;
    if (this.#route && this.#fluid) this.#step(Math.min(LONGEST_STEP, Math.max(0, between)), this.#route, this.#fluid);
    const verdict = this.#pacer.judge(between);
    if (verdict === "fine") return;
    const cheapest = QUALITIES.length - 1;
    if (this.#quality === cheapest) {
      // A phone saving power draws 30 frames a second whatever it is asked, and that is enough to follow.
      if (verdict !== "hopeless") return;
      this.#tooSlow = true;
      this.#show();
      return;
    }
    this.#quality = verdict === "hopeless" ? cheapest : this.#quality + 1;
    this.#fit();
  };

  #step(seconds: number, way: Route, fluid: Fluid): void {
    const scroll = scrollY;
    const height = this.#canvas.clientHeight;
    const atEnd = scroll + innerHeight >= document.documentElement.scrollHeight - 8;
    this.#scrolling.tick(seconds, scroll);
    this.#waves.tick(seconds, scroll - this.#scroll);
    this.#scroll = scroll;
    this.#surge *= Math.exp(-seconds * 1.8);
    const [search, backup, pipe] = this.valves;
    this.valves.forEach((valve) => valve.tick(seconds));
    const heroIsGone = scroll > this.#hero.offsetTop + this.#hero.offsetHeight;
    const from = heroIsGone ? reach(way, scroll - OVERLAP) : 0;
    this.#front.tick(seconds, atEnd ? 1 : reach(way, scroll + height * LEAD), from);
    fluid.draw({
      seconds,
      scroll,
      from,
      to: reach(way, scroll + height + OVERLAP),
      front: this.#front.at,
      slosh: this.#scrolling.slosh,
      pace: this.#scrolling.pace + this.#surge,
      pointer: this.#pointer.take(seconds),
      waves: this.#waves.places,
      ages: this.#waves.ages,
      colours: this.#waves.colours,
      closed: [Number(search.shut), Number(backup.shut), Number(pipe.shut)],
      filled: [search.filled, backup.filled, pipe.filled],
      rush: Math.max(search.rush, backup.rush, pipe.rush),
    });
  }
}

/** Every control that changes the drawing also sets it moving again, so a press always shows. */
function wireHero(hero: HTMLElement, current: Current): void {
  const motion = hero.querySelector<HTMLButtonElement>("[data-motion]");
  const run = (running: boolean): void => {
    current.run(running);
    if (motion) motion.textContent = (running ? motion.dataset["pause"] : motion.dataset["play"]) ?? "";
  };
  motion?.addEventListener("click", () => run(!current.running));

  const sinks = [...hero.querySelectorAll<HTMLButtonElement>("[data-sink]")];
  hero.querySelector("[data-commit]")?.addEventListener("click", () => {
    run(true);
    current.surge();
    const tables = hero.querySelectorAll(".tables li");
    tables.forEach((table, index) => splashAt(table, 2, TABLE_COLOURS[index]));
    const documents = hero.querySelector("[data-documents]");
    setTimeout(() => documents && splashAt(documents, 2.4), 500);
    setTimeout(() => sinks.forEach((sink) => sink.hasAttribute("data-paused") || splashAt(sink, 2)), 1000);
  });
  sinks.forEach((button, index) => {
    button.addEventListener("click", () => {
      run(true);
      const paused = button.toggleAttribute("data-paused");
      const action = button.querySelector("[data-action]");
      if (action) action.textContent = (paused ? button.dataset["release"] : button.dataset["hold"]) ?? "";
      current.valves[index]?.turn(paused);
    });
  });
}

/** The pointer's movement since the last frame, as a push. A finger pushes too, on its way through a scroll. */
class Pointer {
  #x = -999;
  #y = -999;
  #movedX = 0;
  #movedY = 0;
  #known = false;

  constructor() {
    addEventListener("pointermove", ({ clientX, clientY }) => this.#move(clientX, clientY), { passive: true });
    addEventListener(
      "touchmove",
      ({ touches }) => {
        const [touch] = touches;
        if (touch) this.#move(touch.clientX, touch.clientY);
      },
      { passive: true },
    );
    for (const name of ["pointerup", "touchend", "touchcancel"] as const) {
      addEventListener(name, () => (this.#known = false), { passive: true });
    }
  }

  take(seconds: number): readonly [number, number, number, number] {
    const most = 900;
    const scale = seconds > 0 ? 0.34 / seconds : 0;
    const push = [this.#movedX * scale, this.#movedY * scale].map((v) => Math.min(most, Math.max(-most, v)));
    this.#movedX = 0;
    this.#movedY = 0;
    return [this.#x, this.#y, push[0] ?? 0, push[1] ?? 0];
  }

  #move(x: number, y: number): void {
    if (this.#known) {
      this.#movedX += x - this.#x;
      this.#movedY += y - this.#y;
    }
    this.#known = true;
    this.#x = x;
    this.#y = y;
  }
}

function ground(hero: HTMLElement): Ground {
  const stream = hero.querySelector("[data-stream]") ?? hero;
  const sections = [...document.querySelectorAll<HTMLElement>("main section[id]")].filter((one) => one !== hero);
  const stage = document.querySelector("#speed .stage");
  const speed = sections.findIndex(({ id }) => id === "speed");
  const wrap = document.querySelector<HTMLElement>("#documents .panel-box");
  const width = document.documentElement.clientWidth;
  return {
    width,
    margin: wrap ? pageBox(wrap).left : 40,
    hero: pageBox(stream),
    course: course(innerWidth >= WIDE ? "wide" : "narrow"),
    sections: sections.map((section) => pageBox(section).top),
    end: sections.reduce((foot, section) => Math.max(foot, pageBox(section).top + section.offsetHeight), 0),
    open: new Map(stage && speed >= 0 && innerWidth >= WIDE ? [[speed, pageBox(stage)]] : []),
  };
}

/** Panels as boxes, and text line by line, so the fluid keeps the ragged shape of a paragraph. */
function solids(): Float32Array {
  const found = [...document.querySelectorAll<HTMLElement>(SOLID)].filter(
    (one) => one.offsetParent !== null && !one.parentElement?.closest(".panel-box, .visually-hidden"),
  );
  return new Float32Array(
    found.flatMap((one) => {
      if (one.matches(PANEL)) {
        const { left, top, width, height } = pageBox(one);
        return [left, top, width, height, 1];
      }
      const range = new Range();
      range.selectNodeContents(one);
      return [...range.getClientRects()]
        .filter(({ width, height }) => width > 8 && height > 8)
        .flatMap(({ left, top, width, height }) => [
          left + scrollX,
          top + scrollY + height * 0.2,
          width,
          height * 0.6,
          0.85,
        ]);
    }),
  );
}

function pageBox(element: Element): Box {
  const { left, top, width, height } = element.getBoundingClientRect();
  return { left: left + scrollX, top: top + scrollY, width, height };
}

function quality(level: number): (typeof QUALITIES)[number] {
  const chosen = QUALITIES[level] ?? QUALITIES[0];
  if (!chosen) throw new Error("the fluid has no quality to run at");
  return chosen;
}

function palette(): Palette {
  return {
    tables: [rgb(token("--stream-users")), rgb(token("--stream-orders")), rgb(token("--stream-addresses"))],
    water: rgb(token(darkIsOn() ? "--water" : "--water-bright")),
    dark: darkIsOn(),
  };
}

function rgb(hex: string): Colour {
  const value = Number.parseInt(hex.replace("#", ""), 16);
  return [(value >> 16) / 255, ((value >> 8) & 255) / 255, (value & 255) / 255];
}
