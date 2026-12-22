/**
 * Where the stream runs: from the hero's three tables, through its documents and sinks, and on down the page, crossing
 * from one side to the other in the gap above each section. Pure geometry, in page pixels.
 */
import type { Course } from "../hero/course.ts";

/** Points along every strand. A strand's points are the same share of the way down as every other strand's. */
export const SAMPLES = 1024;

export interface Box {
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
}

export interface Ground {
  readonly width: number;
  /** The page's side margin, where the stream runs beside a section. */
  readonly margin: number;
  readonly hero: Box;
  readonly course: Course;
  /** The top of each section after the hero, in order, and the foot of the last one. */
  readonly sections: readonly number[];
  readonly end: number;
  /** Sections the stream runs through the middle of, by position. */
  readonly open: ReadonlyMap<number, Box>;
}

export interface Route {
  readonly strands: number;
  /** x, y, how far a row has become a document (0 to 1), and unused; `SAMPLES` of them per strand. */
  readonly points: Float32Array<ArrayBuffer>;
  /** The middle strand's y at each sample. It only grows after `heroEnd`. */
  readonly depth: Float32Array;
  /** Shares of the way along. */
  readonly documents: number;
  readonly gate: number;
  readonly heroEnd: number;
  readonly length: number;
}

interface Mark {
  readonly x: number;
  readonly y: number;
  /** Which way the stream heads here, in radians. */
  readonly heading: number;
  readonly spread: number;
}

interface Point {
  readonly x: number;
  readonly y: number;
}

const DOWN = Math.PI / 2;
const RIGHT = 0;
const LEFT = Math.PI;
/** How far a curve holds its heading, as a share of the distance to the next mark. */
const HOLD = 0.46;

export function route(ground: Ground): Route {
  const { course, hero } = ground;
  const count = course.strands.length;
  const marks = trail(ground);
  const heroStops = course.strands[0]?.stops.length ?? 0;
  const lengths = legs(ground, marks);
  const total = lengths.reduce((sum, length) => sum + length, 0);
  const starts = lengths.map((_, leg) => lengths.slice(0, leg).reduce((sum, length) => sum + length, 0) / total);
  const documents = starts[course.document] ?? 0;
  const heroEnd = starts[heroStops - 1] ?? 0;

  const points = new Float32Array(count * SAMPLES * 4);
  const depth = new Float32Array(SAMPLES);
  const mixFrom = starts[course.document - 1] ?? 0;

  course.strands.forEach((strand, index) => {
    const lane = index / Math.max(1, count - 1) - 0.5;
    const across = strand.sink / 3 + 1 / 6 - 0.5 + lane / 3;
    const own = [
      ...strand.stops.map((stop) => ({
        at: { x: hero.left + (stop.x / 1000) * hero.width, y: hero.top + (stop.y / 1000) * hero.height },
        heading: RIGHT,
      })),
      ...marks.map((mark, place) => ({ at: offset(mark, twist(across, place)), heading: mark.heading })),
    ];
    let leg = 0;
    for (let sample = 0; sample < SAMPLES; sample++) {
      const share = sample / (SAMPLES - 1);
      while (leg < lengths.length - 1 && share >= (starts[leg + 1] ?? 1)) leg++;
      const from = own[leg];
      const to = own[leg + 1];
      if (!from || !to) continue;
      const start = starts[leg] ?? 0;
      const along = Math.min(1, (share - start) / ((lengths[leg] ?? 1) / total));
      const { x, y } = bend(from.at, from.heading, to.at, to.heading, along);
      const cell = (index * SAMPLES + sample) * 4;
      points[cell] = x;
      points[cell + 1] = y;
      points[cell + 2] = smooth((share - mixFrom) / Math.max(1e-6, documents - mixFrom));
      depth[sample] = (depth[sample] ?? 0) + y / count;
    }
  });

  for (let sample = Math.ceil(heroEnd * (SAMPLES - 1)) + 1; sample < SAMPLES; sample++) {
    depth[sample] = Math.max(depth[sample] ?? 0, depth[sample - 1] ?? 0);
  }

  const outOfDocuments = starts[course.document + 1] ?? 0;
  const sinks = starts[course.document + 2] ?? heroEnd;
  const bandStart = course.strands[0]?.stops[course.document + 1]?.x ?? 0;
  const bandEnd = course.strands[0]?.stops[course.document + 2]?.x ?? 1000;
  const gate = outOfDocuments + (sinks - outOfDocuments) * ((course.gate - bandStart) / (bandEnd - bandStart));
  return { strands: count, points, depth, documents, gate, heroEnd, length: total };
}

/** The share of the way along at which the stream reaches a depth of the page, never less than the hero's end. */
export function reach({ depth, heroEnd }: Route, y: number): number {
  let low = Math.ceil(heroEnd * (SAMPLES - 1));
  let high = SAMPLES - 1;
  while (low < high) {
    const middle = (low + high) >> 1;
    if ((depth[middle] ?? 0) < y) low = middle + 1;
    else high = middle;
  }
  return low / (SAMPLES - 1);
}

/** The marks after the hero: out past its right edge, then side to side down the page. */
function trail({ width, hero, margin, sections, end, open }: Ground): Mark[] {
  const phone = margin < 60;
  const gutter = phone ? 24 : margin * 0.72;
  const near = phone ? -2 : margin / 2;
  const marks: Mark[] = [{ x: width + 70, y: hero.top + hero.height * 0.88, heading: DOWN * 1.55, spread: 90 }];
  let side = 1;
  sections.forEach((top, index) => {
    const foot = sections[index + 1] ?? end;
    side = -side;
    const crossing = Math.min(130, width * 0.17);
    marks.push({ x: width / 2, y: top, heading: side < 0 ? LEFT : RIGHT, spread: crossing });
    const x = side < 0 ? near : width - near;
    if (!phone && index === sections.length - 1) {
      // The last section leaves its right side free, so the stream ends there as it began: fanned out to every sink.
      marks.push({ x: width * 0.79, y: top + (end - top) * 0.45, heading: DOWN, spread: 130 });
      return;
    }
    const room = open.get(index);
    if (room) {
      const middle = room.top + room.height / 2;
      marks.push(
        { x: side < 0 ? width * 0.08 : width * 0.92, y: middle - room.height * 0.2, heading: DOWN, spread: 120 },
        { x: width / 2, y: middle, heading: side < 0 ? RIGHT : LEFT, spread: Math.min(210, room.height * 0.4) },
      );
      side = -side;
      marks.push({ x: side < 0 ? near : width - near, y: foot - 170, heading: DOWN, spread: gutter });
      return;
    }
    marks.push({ x, y: top + 230, heading: DOWN, spread: gutter });
    if (foot - top > 900) marks.push({ x, y: foot - 230, heading: DOWN, spread: gutter });
  });
  marks.push({ x: width * (phone ? 0.5 : 0.79), y: end + 40, heading: DOWN, spread: width * (phone ? 0.8 : 0.36) });
  return marks;
}

function legs({ course, hero }: Ground, marks: readonly Mark[]): number[] {
  const stops = course.strands[Math.floor(course.strands.length / 2)]?.stops ?? [];
  const centre: Point[] = [
    ...stops.map(({ x, y }) => ({
      x: hero.left + (x / 1000) * hero.width,
      y: hero.top + (y / 1000) * hero.height,
    })),
    ...marks,
  ];
  return centre.slice(1).map((point, index) => {
    const before = centre[index] ?? point;
    return Math.max(1, Math.hypot(point.x - before.x, point.y - before.y));
  });
}

/** Strands swap sides between marks, so the stream reads as a braid and not as a ribbon. */
function twist(across: number, place: number): number {
  return place % 2 === 0 ? across : across * Math.cos(across * 9 + place) * 0.6 - across * 0.4;
}

function offset({ x, y, heading, spread }: Mark, across: number): Point {
  return { x: x - Math.sin(heading) * across * spread, y: y + Math.cos(heading) * across * spread };
}

function bend(from: Point, heading: number, to: Point, toHeading: number, t: number): Point {
  const hold = Math.hypot(to.x - from.x, to.y - from.y) * HOLD;
  const u = 1 - t;
  const [a, b, c, d] = [u * u * u, 3 * u * u * t, 3 * u * t * t, t * t * t];
  return {
    x: a * from.x + b * (from.x + Math.cos(heading) * hold) + c * (to.x - Math.cos(toHeading) * hold) + d * to.x,
    y: a * from.y + b * (from.y + Math.sin(heading) * hold) + c * (to.y - Math.sin(toHeading) * hold) + d * to.y,
  };
}

function smooth(value: number): number {
  const t = Math.min(1, Math.max(0, value));
  return t * t * (3 - 2 * t);
}
