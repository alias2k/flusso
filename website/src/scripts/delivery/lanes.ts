/** Where everything in the drawing sits: the tables' strands into the build point, and the strands out of it to each sink's tank. */
import { bundle, path, point, type Stop } from "../strands/strands.ts";

const STRANDS_PER_LANE = 7;
const STRANDS_PER_TABLE = 3;
const SAMPLES_PER_CURVE = 28;

/** A strand measured along its length, so a packet can keep one speed through its curves. */
export interface Track {
  readonly d: string;
  readonly length: number;
  at(distance: number): Stop;
}

export interface Places {
  readonly build: Stop;
  readonly tables: readonly Stop[];
  readonly inlets: readonly Stop[];
}

export function tableTracks({ build, tables }: Places): Track[][] {
  return tables.map((table, index) => {
    const meeting = { x: build.x, y: build.y + (index - (tables.length - 1) / 2) * 5, spread: 4 };
    return bundle([{ ...table, spread: 12 }, meeting], STRANDS_PER_TABLE).map(measured);
  });
}

export function sinkTracks({ build, inlets }: Places): Track[][] {
  return inlets.map((inlet) =>
    bundle(
      [
        { ...build, spread: 14 },
        { ...inlet, spread: 9 },
      ],
      STRANDS_PER_LANE,
    ).map(measured),
  );
}

function measured(stops: readonly Stop[]): Track {
  const points = sampled(stops);
  const distances = [0];
  for (const [index, to] of points.entries()) {
    const from = points[index - 1];
    if (from) distances.push((distances.at(-1) ?? 0) + Math.hypot(to.x - from.x, to.y - from.y));
  }
  const length = distances.at(-1) ?? 0;
  return { d: path(stops), length, at: (distance) => lookUp(points, distances, distance) };
}

function sampled(stops: readonly Stop[]): Stop[] {
  return stops.flatMap((to, index) => {
    const from = stops[index - 1];
    if (!from) return [to];
    return Array.from({ length: SAMPLES_PER_CURVE }, (_, step) => point(from, to, (step + 1) / SAMPLES_PER_CURVE));
  });
}

function lookUp(points: readonly Stop[], distances: readonly number[], distance: number): Stop {
  let low = 0;
  let high = distances.length - 1;
  while (high - low > 1) {
    const middle = (low + high) >> 1;
    if ((distances[middle] ?? 0) <= distance) low = middle;
    else high = middle;
  }
  const from = points[low] ?? { x: 0, y: 0 };
  const to = points[high] ?? from;
  const start = distances[low] ?? 0;
  const share = Math.min(1, Math.max(0, (distance - start) / ((distances[high] ?? 0) - start || 1)));
  return { x: from.x + (to.x - from.x) * share, y: from.y + (to.y - from.y) * share };
}
