/** The canvas over the strands: it draws them as ringing strings, runs droplets along them, and moves the panels they hit. */
import { darkIsOn, onThemeChange, token } from "../theme";
import type { Colour, Strand } from "./drawing";
import { Recoil, Swing, crossing, fall, run, steps, type Droplet, type Point, type Spray } from "./physics";

/** A strand as the layout has it now, with the motion it keeps from one layout to the next. */
interface Line {
  strand: Strand;
  points: readonly Point[];
  normals: readonly Point[];
  length: number;
  readonly swing: Swing;
  readonly start: Recoil | null;
  readonly end: Recoil;
  /** Eases between 0, at rest, and 1, lit. */
  glow: number;
}

interface Burst {
  /** The droplets still to come before the page shows what they carry. */
  left: number;
  readonly arrived: () => void;
}

interface Running extends Droplet {
  readonly line: Line;
  readonly burst: Burst | null;
  readonly fizzles: boolean;
}

interface Flying extends Spray {
  readonly ink: string;
}

export interface Water {
  /** Takes over the strands of a new layout. */
  readonly lay: (strands: readonly Strand[], size: Size) => void;
  readonly start: () => void;
  readonly stop: () => void;
  readonly isRunning: () => boolean;
  readonly release: (keys: ReadonlySet<string>, count: number, fizzles: boolean, arrived: () => void) => void;
  /** Lets go of every droplet on its way. */
  readonly drain: () => void;
  /** Puts the panels back where the layout has them. */
  readonly settle: () => void;
  readonly light: (isLit: (strand: Strand) => boolean) => void;
  readonly pluck: (from: Point, to: Point) => void;
}

export interface Size {
  readonly width: number;
  readonly height: number;
  readonly isStacked: boolean;
}

type Rgb = readonly [number, number, number];

const SHADES = 16;
const LONGEST_FRAME = 1 / 10;
const TRICKLE = 0.075;
const LIT_TRICKLE = 0.035;
const MOST_DROPLETS = 420;
const NECK = 18;

const HALO = 32;
const COLOURS = ["users", "addresses", "orders", "document"] as const satisfies readonly Colour[];

export function water(canvas: HTMLCanvasElement, panels: ReadonlyMap<string, HTMLElement>): Water | null {
  const context = canvas.getContext("2d");
  if (!context) return null;

  const bodies = new Map([...panels.keys()].map((name) => [name, new Recoil()]));
  const nowhere = new Recoil();
  let lines = new Map<string, Line>();
  let droplets: Running[] = [];
  let spray: Flying[] = [];
  let inks = readInks(context);
  let glint = "";
  let glowing = 0;
  let blend: GlobalCompositeOperation = "source-over";
  const readLight = (): void => {
    glint = token(darkIsOn() ? "--ink" : "--paper-raised");
    glowing = darkIsOn() ? 0.42 : 0.18;
    // Light adds up on a dark page. On a white one it would vanish.
    blend = darkIsOn() ? "lighter" : "source-over";
  };
  readLight();
  let size: Size = { width: 1, height: 1, isStacked: false };
  let isPointedAt: (strand: Strand) => boolean = () => false;
  let frame = 0;
  let last = 0;
  let clock = 0;
  let untilTrickle = 0;
  let untilLitTrickle = 0;

  const ink = (colour: Colour, along: number): string => {
    const shade = Math.round(Math.min(1, Math.max(0, along)) * SHADES);
    return inks[colour][shade] ?? "";
  };

  const glows = new Map<string, HTMLCanvasElement>();
  const glow = (colour: string): HTMLCanvasElement => {
    const known = glows.get(colour);
    if (known) return known;
    const made = halo(colour);
    glows.set(colour, made);
    return made;
  };

  const place = (line: Line, along: number, side: number): Point => {
    const spot = Math.min(1, Math.max(0, along)) * (line.points.length - 1);
    const index = Math.min(Math.floor(spot), line.points.length - 2);
    const share = spot - index;
    const a = line.points[index];
    const b = line.points[index + 1];
    const normal = line.normals[index];
    if (!a || !b || !normal) return { x: 0, y: 0 };
    const sway = Math.sin(along * 7 - clock * 1.6 + line.length) * Math.sin(along * Math.PI) * 1.3;
    const off = line.swing.at(along) + sway + side;
    const drag = (line.start?.offset ?? 0) * (1 - along) + line.end.offset * along;
    const x = a.x + (b.x - a.x) * share + normal.x * off;
    const y = a.y + (b.y - a.y) * share + normal.y * off;
    return size.isStacked ? { x, y: y + drag } : { x: x + drag, y };
  };

  const drop = (line: Line, burst: Burst | null, fizzles: boolean, wait: number): void => {
    const isTiny = burst === null;
    droplets.push({
      line,
      burst,
      fizzles,
      wait,
      distance: 0,
      speed: isTiny ? 30 : 60 + Math.random() * 240,
      cruise: (isTiny ? 110 : fizzles ? 40 : 330) * (0.8 + Math.random() * 0.5) * Math.max(1, line.length / 320),
      reach: fizzles ? Math.min(line.length, 12 + Math.random() * 46) : line.length,
      radius: isTiny ? 1 + Math.random() * 0.7 : 1.7 + Math.random() ** 2 * 3,
      side: 0,
      sideSpeed: (Math.random() - 0.5) * (isTiny ? 20 : 130),
    });
  };

  const land = (droplet: Running): void => {
    const { line, burst, fizzles, reach, radius, speed } = droplet;
    const along = reach / line.length;
    const spot = place(line, along, droplet.side);
    const count = burst ? 3 : Math.random() < 0.25 ? 1 : 0;
    for (let index = 0; index < count; index += 1) {
      const back = fizzles ? Math.random() * 40 : -(40 + Math.random() * 130);
      const across = (Math.random() - 0.5) * 170;
      spray.push({
        x: spot.x,
        y: spot.y,
        vx: size.isStacked ? across : back,
        vy: size.isStacked ? back : across - 70,
        radius: radius * (0.35 + Math.random() * 0.35),
        life: 0.35 + Math.random() * 0.4,
        age: 0,
        ink: ink(line.strand.colour, along),
      });
    }
    if (!burst) return;
    if (!fizzles) line.end.hit(speed * radius * 0.022);
    line.swing.pluck(0.9, (Math.random() - 0.5) * 160);
    burst.left -= 1;
    if (burst.left === 0) burst.arrived();
  };

  const trickle = (dt: number): void => {
    if (droplets.length > MOST_DROPLETS) return;
    const all = [...lines.values()];
    untilTrickle -= dt;
    if (untilTrickle <= 0) {
      untilTrickle = TRICKLE;
      const line = all[Math.floor(Math.random() * all.length)];
      if (line) drop(line, null, false, 0);
    }
    untilLitTrickle -= dt;
    if (untilLitTrickle <= 0) {
      untilLitTrickle = LIT_TRICKLE;
      const lit = all.filter(({ strand }) => isPointedAt(strand));
      const line = lit[Math.floor(Math.random() * lit.length)];
      if (line) drop(line, null, false, 0);
    }
  };

  const advance = (dt: number): void => {
    for (const line of lines.values()) line.swing.advance(dt);
    for (const body of bodies.values()) body.advance(dt);
    const landed: Running[] = [];
    droplets = droplets.filter((droplet) => {
      const isThere = run(droplet, dt);
      if (isThere) landed.push(droplet);
      else if (droplet.burst && droplet.wait <= 0 && Math.random() < dt * 5) {
        droplet.line.swing.pluck(droplet.distance / droplet.line.length, (Math.random() - 0.5) * 190);
      }
      return !isThere;
    });
    for (const droplet of landed) land(droplet);
    spray = spray.filter((one) => !fall(one, dt));
  };

  const paintLines = (dt: number): void => {
    context.lineJoin = "round";
    for (const line of lines.values()) {
      const { strand, points } = line;
      const target = isPointedAt(strand) || strand.isLit ? 1 : 0;
      line.glow += (target - line.glow) * Math.min(1, dt * 9);
      const first = points[0];
      const final = points.at(-1);
      if (!first || !final) continue;
      const gradient = context.createLinearGradient(
        size.isStacked ? 0 : first.x,
        size.isStacked ? first.y : 0,
        size.isStacked ? 0 : final.x,
        size.isStacked ? final.y : 0,
      );
      for (const stop of [0, 0.5, 0.75, 1]) gradient.addColorStop(stop, ink(strand.colour, stop));
      context.strokeStyle = gradient;
      context.beginPath();
      for (let index = 0; index < points.length; index += 1) {
        const { x, y } = place(line, index / (points.length - 1), 0);
        if (index === 0) context.moveTo(x, y);
        else context.lineTo(x, y);
      }
      if (line.glow > 0.05) {
        context.globalAlpha = 0.14 * line.glow;
        context.lineWidth = 6;
        context.stroke();
      }
      context.globalAlpha = 0.45 + 0.5 * line.glow;
      context.lineWidth = 1.1 + 0.4 * line.glow;
      context.stroke();
    }
  };

  /** Droplets close together on one strand are joined by a neck that thins as they part, so they merge like liquid. */
  const paintDroplets = (): void => {
    const byLine = new Map<Line, Running[]>();
    for (const droplet of droplets) {
      if (droplet.wait > 0) continue;
      const others = byLine.get(droplet.line);
      if (others) others.push(droplet);
      else byLine.set(droplet.line, [droplet]);
    }
    for (const [line, own] of byLine) {
      own.sort((one, other) => one.distance - other.distance);
      let previous: { readonly spot: Point; readonly droplet: Running } | null = null;
      for (const droplet of own) {
        const { distance, radius, side, speed } = droplet;
        const along = distance / line.length;
        const shrink = droplet.fizzles ? 1 - 0.5 * (distance / droplet.reach) : 1;
        const spot = place(line, along, side);
        const shade = ink(line.strand.colour, along);
        const tail = place(line, Math.max(0, distance - 4 - speed * 0.045) / line.length, side * 0.7);
        context.fillStyle = shade;
        if (droplet.burst) {
          context.globalCompositeOperation = blend;
          context.globalAlpha = glowing;
          const reach = radius * 5 * shrink;
          context.drawImage(glow(shade), spot.x - reach, spot.y - reach, reach * 2, reach * 2);
          context.globalCompositeOperation = "source-over";
        }
        context.globalAlpha = droplet.burst ? 1 : 0.85;
        teardrop(context, tail, spot, radius * shrink);
        if (droplet.burst && radius > 2.4) {
          context.fillStyle = glint;
          context.globalAlpha = 0.8;
          context.beginPath();
          context.arc(spot.x - radius * 0.25, spot.y - radius * 0.3, radius * 0.32 * shrink, 0, Math.PI * 2);
          context.fill();
          context.globalAlpha = 1;
        }
        context.strokeStyle = shade;
        const gap = previous ? distance - previous.droplet.distance : Infinity;
        if (previous && droplet.burst && gap < NECK) {
          const thinnest = Math.min(radius, previous.droplet.radius);
          stroke(context, previous.spot, spot, thinnest * 1.7 * (1 - gap / NECK));
        }
        previous = { spot, droplet };
      }
    }
    for (const { x, y, vx, vy, radius, age, life, ink: colour } of spray) {
      context.globalAlpha = 1 - age / life;
      context.strokeStyle = colour;
      stroke(context, { x: x - vx * 0.02, y: y - vy * 0.02 }, { x, y }, radius * 2);
    }
  };

  const movePanels = (): void => {
    for (const [name, body] of bodies) {
      const panel = panels.get(name);
      if (!panel) continue;
      const { offset } = body;
      const next = offset === 0 ? "" : `translate${size.isStacked ? "Y" : "X"}(${offset.toFixed(2)}px)`;
      if (panel.style.transform !== next) panel.style.transform = next;
    }
  };

  const tick = (now: number): void => {
    frame = requestAnimationFrame(tick);
    const dt = Math.min(LONGEST_FRAME, Math.max(0.001, (now - last) / 1000));
    last = now;
    clock += dt;
    trickle(dt);
    steps(dt, advance);
    context.setTransform(1, 0, 0, 1, 0, 0);
    context.clearRect(0, 0, canvas.width, canvas.height);
    context.setTransform(canvas.width / size.width, 0, 0, canvas.height / size.height, 0, 0);
    context.lineCap = "round";
    paintLines(dt);
    paintDroplets();
    context.globalAlpha = 1;
    movePanels();
  };

  const settle = (): void => {
    for (const panel of panels.values()) panel.style.transform = "";
  };

  onThemeChange(() => {
    inks = readInks(context);
    readLight();
  });

  return {
    lay: (strands, next) => {
      size = next;
      const density = Math.min(2, devicePixelRatio);
      const width = Math.round(size.width * density);
      const height = Math.round(size.height * density);
      // Setting a canvas's size clears it, even to the same size.
      if (canvas.width !== width) canvas.width = width;
      if (canvas.height !== height) canvas.height = height;
      const known = lines;
      lines = new Map();
      for (const strand of strands) {
        const old = known.get(strand.key);
        const isSame = old?.strand.d === strand.d;
        const shape = isSame ? old : sample(strand, size.isStacked);
        const line: Line = old ?? {
          strand,
          ...shape,
          swing: new Swing(),
          start: strand.from === null ? null : (bodies.get(strand.from) ?? null),
          end: bodies.get(strand.to) ?? nowhere,
          glow: 0,
        };
        Object.assign(line, { strand, points: shape.points, normals: shape.normals, length: shape.length });
        lines.set(strand.key, line);
      }
    },
    start: () => {
      if (frame !== 0) return;
      last = performance.now();
      frame = requestAnimationFrame(tick);
    },
    stop: () => {
      cancelAnimationFrame(frame);
      frame = 0;
      settle();
    },
    isRunning: () => frame !== 0,
    release: (keys, count, fizzles, arrived) => {
      const own = [...lines.values()].filter(({ strand }) => keys.has(strand.key));
      if (own.length === 0) {
        arrived();
        return;
      }
      const burst: Burst = { left: Math.ceil(count * 0.7), arrived };
      for (const [index, line] of own.entries()) line.swing.pluck(0.12, index % 2 === 0 ? 420 : -420);
      for (let index = 0; index < count; index += 1) {
        const line = own[index % own.length];
        if (line) drop(line, burst, fizzles, Math.random() * 0.5);
      }
    },
    drain: () => {
      droplets = droplets.filter(({ burst }) => burst === null);
    },
    settle,
    light: (isLit) => {
      isPointedAt = isLit;
    },
    pluck: (from, to) => {
      const isStill = from.x === to.x && from.y === to.y;
      if (isStill) return;
      for (const line of lines.values()) {
        const along = crossing(from, to, line.points);
        if (along === null) continue;
        const normal = line.normals[Math.min(line.normals.length - 1, Math.floor(along * line.points.length))];
        if (!normal) continue;
        const push = (to.x - from.x) * normal.x + (to.y - from.y) * normal.y;
        line.swing.pluck(along, Math.sign(push) * Math.min(320, 110 + Math.abs(push) * 14));
      }
    },
  };
}

function stroke(context: CanvasRenderingContext2D, from: Point, to: Point, width: number): void {
  context.lineWidth = Math.max(0.3, width);
  context.beginPath();
  context.moveTo(from.x, from.y);
  context.lineTo(to.x, to.y);
  context.stroke();
}

/** A round head with a tail that narrows to nothing. */
function teardrop(context: CanvasRenderingContext2D, tail: Point, head: Point, radius: number): void {
  const angle = Math.atan2(head.y - tail.y, head.x - tail.x);
  context.beginPath();
  context.arc(head.x, head.y, radius, angle - Math.PI / 2, angle + Math.PI / 2);
  context.lineTo(tail.x, tail.y);
  context.closePath();
  context.fill();
}

/** Drawn once per shade: a blur or a gradient for every droplet in every frame would be too slow for a phone. */
function halo(colour: string): HTMLCanvasElement {
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = HALO * 2;
  const context = canvas.getContext("2d");
  if (!context) return canvas;
  const light = context.createRadialGradient(HALO, HALO, 0, HALO, HALO, HALO);
  light.addColorStop(0, colour);
  light.addColorStop(0.35, colour.replace("rgb(", "rgba(").replace(")", ", 0.32)"));
  light.addColorStop(1, colour.replace("rgb(", "rgba(").replace(")", ", 0)"));
  context.fillStyle = light;
  context.fillRect(0, 0, HALO * 2, HALO * 2);
  return canvas;
}

function sample({ element }: Strand, isStacked: boolean): Pick<Line, "points" | "normals" | "length"> {
  const length = Math.max(1, element.getTotalLength());
  const count = Math.round(Math.min(64, Math.max(20, length / 9)));
  const points = Array.from({ length: count + 1 }, (_, index): Point => {
    const { x, y } = element.getPointAtLength((length * index) / count);
    return isStacked ? { x: y, y: x } : { x, y };
  });
  const normals = points.map((point, index): Point => {
    const before = points[index - 1] ?? point;
    const after = points[index + 1] ?? point;
    const dx = after.x - before.x;
    const dy = after.y - before.y;
    const size = Math.hypot(dx, dy) || 1;
    return { x: -dy / size, y: dx / size };
  });
  return { points, normals, length };
}

/** Every shade a droplet takes on its way from its table's colour to the documents' own. */
function readInks(context: CanvasRenderingContext2D): Record<Colour, readonly string[]> {
  const documents = rgb(context, token("--water"));
  const ramp = (colour: Colour): readonly string[] => {
    const from = colour === "document" ? documents : rgb(context, token(`--stream-${colour}`));
    return Array.from({ length: SHADES + 1 }, (_, index) => mix(from, documents, (index / SHADES - 0.5) / 0.45));
  };
  const [users, addresses, orders, document] = COLOURS;
  return { [users]: ramp(users), [addresses]: ramp(addresses), [orders]: ramp(orders), [document]: ramp(document) };
}

function rgb(context: CanvasRenderingContext2D, colour: string): Rgb {
  context.fillStyle = colour;
  const hex = Number.parseInt(`${context.fillStyle}`.slice(1), 16);
  return [(hex >> 16) & 255, (hex >> 8) & 255, hex & 255];
}

function mix(from: Rgb, to: Rgb, share: number): string {
  const part = Math.min(1, Math.max(0, share));
  const at = (index: 0 | 1 | 2): number => Math.round(from[index] + (to[index] - from[index]) * part);
  return `rgb(${at(0)}, ${at(1)}, ${at(2)})`;
}
