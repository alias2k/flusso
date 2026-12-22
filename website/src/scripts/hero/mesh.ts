/** Turns a course into triangles once per size, so a frame costs the page a handful of uniforms and one draw call. */
import { point, type Stop } from "../strands/strands.ts";
import type { Course, Strand } from "./course.ts";

const SAMPLES = 26;
/** Position, normal, signed distance from where the document is finished, side, seed, table, sink. */
export const FLOATS = 9;
/** Distances are in units of this many pixels, which keeps them small enough for medium precision. */
export const UNIT = 1000;

export interface Mesh {
  readonly vertices: Float32Array;
  readonly indices: Uint16Array;
  /** The distance at which the longest strand starts. */
  readonly from: number;
  /** Per sink, the distance at which its strands reach it. */
  readonly gates: readonly number[];
}

export function mesh({ strands, document, gate }: Course, width: number, height: number): Mesh {
  const vertices: number[] = [];
  const indices: number[] = [];
  let from = 0;
  const gates: number[] = [];

  strands.forEach((strand, index) => {
    const points = sampled(strand.stops, width, height);
    const distances = travelled(points, document * SAMPLES);
    from = Math.min(from, distances[0] ?? 0);
    gates[strand.sink] = distances[points.findIndex(({ x }) => x >= (gate * width) / 1000)] ?? 0;
    points.forEach((_, step) => {
      const first = vertices.length / FLOATS;
      vertices.push(...vertex(points, distances, step, strand, seed(index), 1));
      vertices.push(...vertex(points, distances, step, strand, seed(index), -1));
      if (step < points.length - 1) indices.push(first, first + 1, first + 2, first + 1, first + 3, first + 2);
    });
  });
  return { vertices: new Float32Array(vertices), indices: new Uint16Array(indices), from, gates };
}

function sampled(stops: readonly Stop[], width: number, height: number): Stop[] {
  const scaled = stops.map(({ x, y }) => ({ x: (x * width) / 1000, y: (y * height) / 1000 }));
  const last = scaled.at(-1);
  const curves = scaled.slice(1).flatMap((stop, index) => {
    const before = scaled[index] ?? stop;
    return Array.from({ length: SAMPLES }, (_, step) => point(before, stop, step / SAMPLES));
  });
  return last ? [...curves, last] : curves;
}

function travelled(points: readonly Stop[], origin: number): number[] {
  let total = 0;
  const distances = points.map((at, index) => {
    const before = points[index - 1] ?? at;
    total += Math.hypot(at.x - before.x, at.y - before.y) / UNIT;
    return total;
  });
  const zero = distances[origin] ?? 0;
  return distances.map((distance) => distance - zero);
}

function vertex(
  points: readonly Stop[],
  distances: readonly number[],
  step: number,
  { table, sink }: Strand,
  seed: number,
  side: 1 | -1,
): number[] {
  const at = points[step] ?? { x: 0, y: 0 };
  const before = points[step - 1] ?? at;
  const after = points[step + 1] ?? at;
  const length = Math.hypot(after.x - before.x, after.y - before.y) || 1;
  const normal = [-(after.y - before.y) / length, (after.x - before.x) / length] as const;
  return [at.x, at.y, ...normal, distances[step] ?? 0, side, seed, table, sink];
}

/** Spreads the packets of neighbouring strands evenly instead of by chance: steps of the golden ratio. */
function seed(index: number): number {
  return (index * 0.618034) % 1;
}
