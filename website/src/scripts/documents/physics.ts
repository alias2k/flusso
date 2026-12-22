/** The physics of the demo, free of the page: strands that ring like strings, droplets that run along them, and springs. */
export interface Point {
  readonly x: number;
  readonly y: number;
}

const STEP = 1 / 120;
const MODES = 4;
/** The slowest swing of a strand, in radians a second. */
const PITCH = 13;
const RING = 1.7;
const LARGEST_SWING = 13;

/** Splits a frame into steps short enough for the springs to stay stable on a slow screen. */
export function steps(seconds: number, advance: (dt: number) => void): void {
  const count = Math.max(1, Math.ceil(seconds / STEP));
  for (let index = 0; index < count; index += 1) advance(seconds / count);
}

/** A string fixed at both ends, as the sum of its first standing waves. */
export class Swing {
  private readonly offsets = new Float64Array(MODES);
  private readonly speeds = new Float64Array(MODES);

  /** Strikes the string at `along` (0 to 1) with a sideways speed in pixels a second. */
  pluck(along: number, speed: number): void {
    for (let mode = 0; mode < MODES; mode += 1) {
      const share = Math.sin((mode + 1) * Math.PI * along) / (mode + 1);
      this.speeds[mode] = (this.speeds[mode] ?? 0) + speed * share;
    }
  }

  advance(dt: number): void {
    for (let mode = 0; mode < MODES; mode += 1) {
      const pitch = PITCH * (mode + 1);
      const offset = this.offsets[mode] ?? 0;
      const speed = this.speeds[mode] ?? 0;
      const next = speed + (-pitch * pitch * offset - 2 * RING * (1 + mode * 0.6) * speed) * dt;
      this.speeds[mode] = next;
      this.offsets[mode] = offset + next * dt;
    }
  }

  /** How far the string is from rest at `along`, in pixels. */
  at(along: number): number {
    let sum = 0;
    for (let mode = 0; mode < MODES; mode += 1) {
      sum += (this.offsets[mode] ?? 0) * Math.sin((mode + 1) * Math.PI * along);
    }
    return LARGEST_SWING * Math.tanh(sum / LARGEST_SWING);
  }
}

const STIFFNESS = 210;
const DAMPING = 11;
const LARGEST_RECOIL = 11;

/** A panel on a damped spring. */
export class Recoil {
  offset = 0;
  private speed = 0;

  hit(speed: number): void {
    this.speed += speed;
  }

  advance(dt: number): void {
    this.speed += (-STIFFNESS * this.offset - DAMPING * this.speed) * dt;
    this.offset = Math.max(-LARGEST_RECOIL, Math.min(LARGEST_RECOIL, this.offset + this.speed * dt));
    if (Math.abs(this.offset) < 0.02 && Math.abs(this.speed) < 0.5) this.offset = this.speed = 0;
  }
}

/** A droplet on a strand. Distances are pixels along it. */
export interface Droplet {
  distance: number;
  speed: number;
  /** The speed the current carries it towards. */
  readonly cruise: number;
  /** Where it lets go of the strand. */
  readonly reach: number;
  readonly radius: number;
  /** Seconds before it leaves the row. */
  wait: number;
  side: number;
  sideSpeed: number;
}

const PULL = 3.2;
const SIDE_STIFFNESS = 90;
const SIDE_DAMPING = 3.5;

/** Moves a droplet on, and says whether it has reached the end of its way. */
export function run(droplet: Droplet, dt: number): boolean {
  if (droplet.wait > 0) {
    droplet.wait -= dt;
    return false;
  }
  droplet.speed += (droplet.cruise - droplet.speed) * PULL * dt;
  droplet.distance += droplet.speed * dt;
  droplet.sideSpeed += (-SIDE_STIFFNESS * droplet.side - SIDE_DAMPING * droplet.sideSpeed) * dt;
  droplet.side += droplet.sideSpeed * dt;
  return droplet.distance >= droplet.reach;
}

/** A drop in the air. */
export interface Spray {
  x: number;
  y: number;
  vx: number;
  vy: number;
  readonly radius: number;
  readonly life: number;
  age: number;
}

const GRAVITY = 620;

/** Moves a drop through the air, and says whether it is gone. */
export function fall(drop: Spray, dt: number): boolean {
  drop.vy += GRAVITY * dt;
  drop.x += drop.vx * dt;
  drop.y += drop.vy * dt;
  drop.age += dt;
  return drop.age >= drop.life;
}

/** Where the way from `from` to `to` crosses a line of points, as a share of the line, or `null`. */
export function crossing(from: Point, to: Point, line: readonly Point[]): number | null {
  const dx = to.x - from.x;
  const dy = to.y - from.y;
  const sideOf = (point: Point): number => dx * (point.y - from.y) - dy * (point.x - from.x);
  for (let index = 1; index < line.length; index += 1) {
    const start = line[index - 1];
    const end = line[index];
    if (!start || !end) continue;
    const before = sideOf(start);
    const after = sideOf(end);
    if (before === after || before > 0 === after > 0) continue;
    const share = before / (before - after);
    const x = start.x + (end.x - start.x) * share;
    const y = start.y + (end.y - start.y) * share;
    const along = ((x - from.x) * dx + (y - from.y) * dy) / (dx * dx + dy * dy);
    if (along >= 0 && along <= 1) return (index - 1 + share) / (line.length - 1);
  }
  return null;
}
