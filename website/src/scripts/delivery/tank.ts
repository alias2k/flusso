/** One sink's reservoir: documents fall in, wait as liquid, and leave through the valve in its right wall. */
import type { Mode } from "./simulation.ts";
import { Surface } from "./surface.ts";

const COLUMNS = 80;
const DROPS = 220;
const MOTES = 110;
const GRAVITY = 900;
const SHALLOW = 0.15;
const FULL = 0.84;
/** Waiting documents that bring the level about two thirds of the way from shallow to full. */
const DOCUMENTS_PER_FILL = 110;
const APRON = 58;
const RIM = 22;
const BOUNCE = 0.45;
const FLICK = 700;

type Kind = "none" | "document" | "spray" | "jet";

interface Drop {
  kind: Kind;
  x: number;
  y: number;
  vx: number;
  vy: number;
  size: number;
  life: number;
}

export interface TankColours {
  readonly document: string;
  readonly bright: string;
  readonly alarm: string;
  readonly glass: string;
  readonly sunk: string;
  readonly ink: string;
  readonly dark: boolean;
}

interface Box {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

export class Tank {
  readonly #surface = new Surface(COLUMNS);
  readonly #drops: Drop[] = Array.from({ length: DROPS }, () => ({
    kind: "none",
    x: 0,
    y: 0,
    vx: 0,
    vy: 0,
    size: 0,
    life: 0,
  }));
  #next = 0;
  #box: Box = { x: 0, y: 0, width: 1, height: 1 };
  #left = 0;
  #right = 1;
  #top = 0;
  #bottom = 1;
  #level = SHALLOW;
  #valve = 1;
  /** Documents leaving per second, smoothed. */
  #flow = 0;
  /** Documents landed whose drops have not left the valve yet. */
  #leaving = 0;
  #drift = 0;
  #waiting = 0;
  #mode: Mode = "flowing";
  #glass = new Path2D();
  #body: CanvasGradient | string = "";
  #behind = "";

  /** Where the documents' strands end. */
  get inlet(): { x: number; y: number } {
    return { x: this.#left + 7, y: this.#box.y + 9 };
  }

  place(box: Box, context: CanvasRenderingContext2D, colours: TankColours): void {
    this.#box = box;
    this.#left = box.x + 2;
    this.#right = box.x + box.width - Math.min(APRON, box.width * 0.24);
    this.#top = box.y + RIM;
    this.#bottom = box.y + box.height - 3;
    const corner = 12;
    this.#glass = new Path2D();
    this.#glass.moveTo(this.#left, this.#top);
    this.#glass.lineTo(this.#left, this.#bottom - corner);
    this.#glass.quadraticCurveTo(this.#left, this.#bottom, this.#left + corner, this.#bottom);
    this.#glass.lineTo(this.#right - corner, this.#bottom);
    this.#glass.quadraticCurveTo(this.#right, this.#bottom, this.#right, this.#bottom - corner);
    this.#glass.lineTo(this.#right, this.#top);
    const body = context.createLinearGradient(0, this.#top, 0, this.#bottom);
    body.addColorStop(0, faded(colours.bright, colours.dark ? 0.72 : 0.62));
    body.addColorStop(1, faded(colours.document, colours.dark ? 0.2 : 0.78));
    this.#body = body;
    this.#behind = faded(colours.bright, colours.dark ? 0.22 : 0.3);
  }

  /** A document leaves its strand and falls into the tank. */
  receive(): void {
    const { x, y } = this.inlet;
    const reach = (this.#right - this.#left) * (0.35 + Math.random() * 0.75);
    this.#throw("document", x, y, reach, Math.random() * 30, 2.6);
  }

  stop(): void {
    this.#surface.slosh(-190);
    this.#surface.push(1, 420, 6);
  }

  release(): void {
    this.#surface.slosh(150);
    this.#surface.push(1, -520, 7);
  }

  /** A pointer passing at a place inside the track, at a speed in pixels per second. */
  stir(x: number, y: number, vx: number, vy: number): void {
    const width = this.#right - this.#left;
    const share = (this.#box.x + x - this.#left) / width;
    if (share < 0 || share > 1) return;
    const depth = this.#box.y + y - this.#surfaceY(share);
    if (depth < -30) return;
    const near = Math.exp(-Math.max(0, depth) / 70);
    const speed = Math.max(-1400, Math.min(1400, vx));
    const ahead = Math.sign(speed) * 0.05;
    this.#surface.push(share + ahead, Math.abs(speed) * 0.16 * near, 3);
    this.#surface.push(share - ahead, -Math.abs(speed) * 0.13 * near, 3);
    this.#surface.push(share, -Math.max(-900, Math.min(900, vy)) * 0.16 * near, 3);
    const flick = Math.hypot(vx, vy);
    if (flick > FLICK && depth < 45) this.#spray(share, Math.min(7, Math.ceil(flick / 400)), 290, speed * 0.2);
  }

  /** A press in the tank. */
  strike(x: number): void {
    const share = (this.#box.x + x - this.#left) / (this.#right - this.#left);
    if (share < 0 || share > 1) return;
    this.#surface.push(share, -560, 3.5);
    this.#spray(share, 12, 300, 0);
  }

  advance(seconds: number, waiting: number, landed: number, mode: Mode): void {
    this.#waiting = waiting;
    this.#mode = mode;
    const target = levelOf(waiting);
    if (seconds === Infinity) {
      this.#level = target;
      this.#valve = mode === "stopped" ? 0 : 1;
      this.#flow = 0;
      this.#surface.settle();
      for (const drop of this.#drops) drop.kind = "none";
      return;
    }
    if (seconds <= 0) return;
    this.#level += (target - this.#level) * (1 - Math.exp(-seconds * 5));
    this.#valve += ((mode === "stopped" ? 0 : 1) - this.#valve) * (1 - Math.exp(-seconds * 14));
    this.#flow += (landed / seconds - this.#flow) * (1 - Math.exp(-seconds * 7));
    this.#drift += seconds * (0.012 + Math.min(0.5, this.#flow / 260));
    this.#pour(seconds, landed, mode);
    this.#surface.advance(seconds);
    for (const drop of this.#drops) if (drop.kind !== "none") this.#move(drop, seconds);
  }

  /** A backlog lands in batches; its jet is spread over the time between them, so it leaves as one stream. */
  #pour(seconds: number, landed: number, mode: Mode): void {
    if (mode === "stopped") {
      this.#leaving = 0;
      return;
    }
    this.#leaving = Math.min(70, this.#leaving + landed);
    const rushing = mode === "draining" || this.#flow > 40;
    if (!rushing) this.#leaving = Math.min(1, this.#leaving);
    const most = rushing ? 1 + Math.floor(Math.random() * 2 + seconds * 60) : 1;
    for (let count = Math.min(most, Math.floor(this.#leaving)); count > 0; count -= 1) {
      this.#leaving -= 1;
      const speed = 60 + this.#level * 130 + Math.random() * 60;
      const lift = rushing ? Math.random() * 230 : 10;
      const y = this.#outletY() + (Math.random() - 0.5) * 9;
      this.#throw("jet", this.#right + 4, y, speed, -lift, 1 + Math.random() * 1.6);
    }
    if (rushing && landed > 0) {
      this.#surface.push(0.94, -260, 6);
      this.#spray(0.8 + Math.random() * 0.18, 4, 210, -50);
    }
  }

  #move(drop: Drop, seconds: number): void {
    drop.vy += GRAVITY * seconds;
    drop.x += drop.vx * seconds;
    drop.y += drop.vy * seconds;
    if (drop.kind === "jet") {
      drop.life -= seconds * 1.7;
      if (drop.y > this.#bottom - 2 && drop.vy > 0) {
        drop.y = this.#bottom - 2;
        drop.vy *= -BOUNCE;
      }
      if (drop.life <= 0 || drop.x > this.#box.x + this.#box.width + 8) drop.kind = "none";
      return;
    }
    const outward = drop.x < this.#left + 3 ? -1 : drop.x > this.#right - 3 ? 1 : 0;
    if (outward !== 0) {
      drop.x = outward < 0 ? this.#left + 3 : this.#right - 3;
      drop.vx = -outward * Math.abs(drop.vx) * BOUNCE;
    }
    const share = (drop.x - this.#left) / (this.#right - this.#left);
    if (drop.vy <= 0 || drop.y < this.#surfaceY(share)) return;
    const { kind } = drop;
    drop.kind = "none";
    this.#surface.ripple(share, Math.min(420, drop.vy * drop.size * 0.27), kind === "document" ? 2.2 : 1.4);
    if (kind === "document") this.#spray(share, 2, 95, 0);
  }

  #spray(share: number, count: number, speed: number, vx: number): void {
    const x = this.#left + share * (this.#right - this.#left);
    const y = this.#surfaceY(share) - 1;
    for (let left = count; left > 0; left -= 1) {
      const sideways = vx + (Math.random() - 0.5) * speed * 0.9;
      this.#throw("spray", x, y, sideways, -speed * (0.5 + Math.random() * 0.6), 0.8 + Math.random() * 1.1);
    }
  }

  #throw(kind: Kind, x: number, y: number, vx: number, vy: number, size: number): void {
    const drop = this.#drops[this.#next];
    this.#next = (this.#next + 1) % DROPS;
    if (drop) Object.assign(drop, { kind, x, y, vx, vy, size, life: 1 });
  }

  #outletY(): number {
    return this.#bottom - 13;
  }

  #surfaceY(share: number): number {
    return this.#yOf(this.#surface.at(share));
  }

  #yOf(height: number): number {
    const rest = this.#bottom - this.#level * (this.#bottom - this.#top);
    return Math.min(this.#bottom - 4, Math.max(this.#top - 8, rest - height));
  }

  paint(context: CanvasRenderingContext2D, colours: TankColours): void {
    context.globalAlpha = colours.dark ? 0.55 : 0.6;
    context.fillStyle = colours.sunk;
    context.fill(this.#glass);
    context.globalAlpha = 1;
    this.#paintLiquid(context, colours);
    this.#paintStream(context, colours);
    this.#paintDrops(context, colours);
    this.#paintGlass(context, colours);
    this.#paintValve(context, colours);
  }

  #paintLiquid(context: CanvasRenderingContext2D, colours: TankColours): void {
    context.save();
    context.clip(this.#glass);
    context.fillStyle = this.#behind;
    this.#traceSurface(context, true);
    this.#close(context);
    context.fill();
    context.fillStyle = this.#body;
    this.#traceSurface(context, false);
    this.#close(context);
    context.fill();
    this.#paintMotes(context, colours);
    context.lineJoin = "round";
    context.strokeStyle = colours.bright;
    this.#traceSurface(context, false);
    context.globalAlpha = colours.dark ? 0.2 : 0.16;
    context.lineWidth = 10;
    context.stroke();
    context.globalAlpha = 1;
    context.lineWidth = 2;
    context.stroke();
    context.restore();
  }

  /** The far edge of the liquid is the near one read from the other side, a little higher. */
  #traceSurface(context: CanvasRenderingContext2D, far: boolean): void {
    const { heights } = this.#surface;
    const last = COLUMNS - 1;
    const width = this.#right - this.#left;
    context.beginPath();
    for (let column = 0; column <= last; column += 1) {
      const height = far ? (heights[last - column] ?? 0) * 0.7 + 5 : (heights[column] ?? 0);
      context.lineTo(this.#left + (column / last) * width, this.#yOf(height));
    }
  }

  #close(context: CanvasRenderingContext2D): void {
    context.lineTo(this.#right, this.#bottom);
    context.lineTo(this.#left, this.#bottom);
    context.closePath();
  }

  /** Waiting documents, adrift in the liquid. */
  #paintMotes(context: CanvasRenderingContext2D, colours: TankColours): void {
    const width = this.#right - this.#left;
    context.fillStyle = colours.dark ? colours.ink : colours.sunk;
    const shown = Math.min(MOTES, this.#waiting);
    for (let mote = 0; mote < shown; mote += 1) {
      const pace = 0.6 + ((mote * 0.377) % 1) * 0.8;
      const share = (mote * 0.618034 + this.#drift * pace) % 1;
      const surface = this.#surfaceY(share);
      const depth = 0.1 + ((mote * 0.754877) % 1) * 0.82;
      context.globalAlpha = 0.3 + 0.45 * (1 - depth);
      context.fillRect(this.#left + share * width, surface + depth * (this.#bottom - surface), 7, 2);
    }
    context.globalAlpha = 1;
  }

  #paintStream(context: CanvasRenderingContext2D, colours: TankColours): void {
    const strength = Math.min(1, this.#flow / 75) * this.#valve;
    if (strength < 0.02) return;
    const y = this.#outletY();
    const end = this.#right + 20 + strength * 42;
    context.beginPath();
    context.moveTo(this.#right - 6, y);
    context.quadraticCurveTo(this.#right + (end - this.#right) * 0.7, y, end, this.#bottom - 1);
    context.strokeStyle = colours.bright;
    context.globalAlpha = 0.25;
    context.lineWidth = 4 + strength * 18;
    context.stroke();
    context.globalAlpha = 0.85;
    context.lineWidth = 1.5 + strength * 8;
    context.stroke();
    context.globalAlpha = 1;
  }

  /** Each drop is a streak along its own motion, longer the faster it goes. */
  #paintDrops(context: CanvasRenderingContext2D, colours: TankColours): void {
    context.strokeStyle = colours.bright;
    for (const drop of this.#drops) {
      if (drop.kind === "none") continue;
      const stretch = drop.kind === "document" ? 0.026 : 0.016;
      context.beginPath();
      context.moveTo(drop.x - drop.vx * stretch, drop.y - drop.vy * stretch);
      context.lineTo(drop.x, drop.y + 0.1);
      if (drop.kind === "document") {
        context.globalAlpha = 0.2;
        context.lineWidth = drop.size * 3.4;
        context.stroke();
      }
      context.globalAlpha = Math.min(1, drop.life * 1.6);
      context.lineWidth = drop.size * 1.5;
      context.stroke();
    }
    context.globalAlpha = 1;
  }

  #paintGlass(context: CanvasRenderingContext2D, colours: TankColours): void {
    context.strokeStyle = colours.glass;
    context.lineWidth = 1.5;
    context.stroke(this.#glass);
    context.beginPath();
    context.moveTo(this.#right - 8, this.#bottom);
    context.lineTo(this.#box.x + this.#box.width, this.#bottom);
    context.stroke();
    context.strokeStyle = colours.dark ? colours.ink : colours.sunk;
    context.globalAlpha = colours.dark ? 0.16 : 0.75;
    context.lineWidth = 3;
    context.beginPath();
    context.moveTo(this.#left + 8, this.#top + 8);
    context.lineTo(this.#left + 8, this.#bottom - 22);
    context.stroke();
    context.globalAlpha = 1;
  }

  #paintValve(context: CanvasRenderingContext2D, colours: TankColours): void {
    const y = this.#outletY();
    const stopped = this.#mode === "stopped";
    const lift = this.#valve * 20;
    context.strokeStyle = stopped ? colours.alarm : colours.document;
    context.beginPath();
    context.moveTo(this.#right, y - 10 - lift);
    context.lineTo(this.#right, y + 10 - lift);
    if (stopped) {
      context.globalAlpha = 0.25;
      context.lineWidth = 12;
      context.stroke();
      context.globalAlpha = 1;
    }
    context.lineWidth = 5;
    context.stroke();
  }
}

function levelOf(waiting: number): number {
  return SHALLOW + (FULL - SHALLOW) * (1 - Math.exp(-waiting / DOCUMENTS_PER_FILL));
}

/** The colour tokens are six-digit hex, so an alpha pair can follow. */
function faded(colour: string, alpha: number): string {
  const pair = Math.round(alpha * 255)
    .toString(16)
    .padStart(2, "0");
  return `${colour}${pair}`;
}
