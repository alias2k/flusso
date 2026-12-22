/**
 * Where the hero's strands run, on a square of 1000 by 1000 that is stretched over the drawing. Each strand starts at
 * one of three tables, crosses into the bundle of documents, and leaves it for one of three sinks, so every sink is fed
 * by every table.
 */
import { within, type Band, type Stop } from "../strands/strands.ts";

export const TABLES = ["users", "orders", "addresses"] as const;
export const SINKS = ["search", "backup", "pipe"] as const;

/** Strands from one table. They divide evenly among the sinks. */
const PER_TABLE = 24;
/** Past the right edge, so no strand ends in view. */
const END = 1020;
const COUNT = PER_TABLE * TABLES.length;

export interface Strand {
  readonly stops: readonly Stop[];
  readonly table: number;
  readonly sink: number;
}

export interface Course {
  readonly strands: readonly Strand[];
  /** The stop at which a strand's rows have become a document. */
  readonly document: number;
  /** Where the sinks' labels begin. A paused sink's documents queue up to here. */
  readonly gate: number;
}

interface Layout {
  readonly tables: readonly [Band, Band, Band];
  readonly gathered: readonly [Band, Band, Band];
  readonly documents: readonly [Band, Band];
  readonly sinks: readonly [Band, Band, Band];
  readonly gate: number;
}

/** Behind the text: in at the bottom left, out along the right edge. */
const WIDE: Layout = {
  tables: [
    { x: -20, y: 730, spread: 66 },
    { x: -20, y: 836, spread: 66 },
    { x: -20, y: 942, spread: 66 },
  ],
  gathered: [
    { x: 190, y: 752, spread: 48 },
    { x: 190, y: 830, spread: 48 },
    { x: 190, y: 908, spread: 48 },
  ],
  documents: [
    { x: 440, y: 800, spread: 58 },
    { x: 520, y: 790, spread: 58 },
  ],
  sinks: [
    { x: 860, y: 190, spread: 84 },
    { x: 860, y: 455, spread: 84 },
    { x: 860, y: 720, spread: 84 },
  ],
  gate: 800,
};

/** In a band of its own above the text. */
const NARROW: Layout = {
  tables: [
    { x: -20, y: 190, spread: 170 },
    { x: -20, y: 500, spread: 170 },
    { x: -20, y: 810, spread: 170 },
  ],
  gathered: [
    { x: 90, y: 230, spread: 130 },
    { x: 90, y: 500, spread: 130 },
    { x: 90, y: 770, spread: 130 },
  ],
  documents: [
    { x: 300, y: 500, spread: 150 },
    { x: 350, y: 500, spread: 150 },
  ],
  sinks: [
    { x: 620, y: 170, spread: 130 },
    { x: 620, y: 500, spread: 130 },
    { x: 620, y: 830, spread: 130 },
  ],
  gate: 560,
};

export function course(shape: "wide" | "narrow"): Course {
  const layout = shape === "wide" ? WIDE : NARROW;
  const strands = Array.from({ length: COUNT }, (_, index): Strand => {
    const table = Math.floor(index / PER_TABLE);
    const row = index % PER_TABLE;
    const sink = row % SINKS.length;
    const place = Math.floor(row / SINKS.length) * TABLES.length + table;
    const perSink = COUNT / SINKS.length;
    const rank = sink * perSink + place;
    const out = within(band(layout.sinks, sink), place, perSink);
    return {
      table,
      sink,
      stops: [
        within(band(layout.tables, table), row, PER_TABLE),
        within(band(layout.gathered, table), row, PER_TABLE),
        ...layout.documents.map((documents) => within(documents, rank, COUNT)),
        out,
        { x: END, y: out.y },
      ],
    };
  });
  return { strands, document: 2, gate: layout.gate };
}

function band(bands: readonly [Band, Band, Band], index: number): Band {
  return bands[index] ?? bands[0];
}
