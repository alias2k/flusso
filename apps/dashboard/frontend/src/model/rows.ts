// The matrix's rows as the page lists them, so a deployment of hundreds of indexes shows what
// needs a look first and folds the rest.
//
// - Each row stands where its worst problem puts it (`health`'s problems naming its index): red,
//   then amber; then `busy` rows, with no problem of their own but not settled (an index still
//   backfilling, a rebuild, an operation's mark, a cell on a sink with a problem of its own: failed,
//   quarantining, in a phase this page doesn't know); then `settled` rows: the index disabled, or
//   seeded or live only with every lane written as usual. Within a standing, rows go by name.
// - The name filter keeps the rows whose name holds it, ignoring case and surrounding spaces, and
//   counts the red and amber rows it hides.
// - When more than `FOLD_ABOVE` rows match, the settled ones fold behind one summary line, if at
//   least two would: one row is never swapped for a line about it.
// - A row's `signature` holds only what the row shows or decides its operations with, so a poll
//   re-renders only the rows whose data moved: never a lane's positions, which move with any WAL.
//
//   const rows = listRows(readMatrix(status), health.problems, markedIndexes(marks));
//   const { open, folded } = arrange(rows, filter);

import type { Problem } from "./health.ts";
import { cellKey, laneTroubled, rowReindexes, type Cell, type Matrix } from "./matrix.ts";
import { settled } from "./operation.ts";

/// Where a row stands, in the order the matrix lists them.
export type Standing = "red" | "amber" | "busy" | "settled";

const RANK: Record<Standing, number> = { red: 0, amber: 1, busy: 2, settled: 3 };

/// How many matching rows the matrix lists before it folds the settled ones.
export const FOLD_ABOVE = 10;

/// One index's row: its state across sinks, its cells in column order (`null` where the matrix
/// has none), and whether it offers a reindex on every sink.
export interface ListedRow {
  index: string;
  state: string | null;
  standing: Standing;
  reindexes: boolean;
  cells: readonly (Cell | null)[];
  signature: string;
}

/// The rows as listed, and the settled ones folded behind the summary line.
export interface Arranged {
  open: ListedRow[];
  folded: ListedRow[];
  /// How many rows the filter kept, open and folded.
  matching: number;
  /// How many red or amber rows the filter left out.
  hidden: number;
}

/// The indexes with a mark on their row or one of its cells, from the mark store's keys.
export function markedIndexes(marks: ReadonlyMap<string, unknown>): Set<string> {
  const out = new Set<string>();
  for (const key of marks.keys()) {
    const parsed: unknown = JSON.parse(key);
    if (Array.isArray(parsed) && typeof parsed[0] === "string") out.add(parsed[0]);
  }
  return out;
}

/// Every row of `matrix`, in listing order, standing by `problems` (an instance's health) and
/// `marked` (the indexes with an operation's mark).
export function listRows(matrix: Matrix, problems: readonly Problem[], marked: ReadonlySet<string>): ListedRow[] {
  const worst = new Map<string, "red" | "amber">();
  const troubledSinks = new Set<string>();
  for (const problem of problems) {
    const index = "index" in problem ? problem.index : null;
    if (index === null) {
      if ("sink" in problem && problem.sink !== null) troubledSinks.add(problem.sink);
      continue;
    }
    if (worst.get(index) === "red") continue;
    worst.set(index, problem.level);
  }
  const rows = matrix.rows.map(({ index, state }): ListedRow => {
    const cells = matrix.columns.map(({ sink }) => matrix.cells.get(cellKey(index, sink)) ?? null);
    const quietCell = (cell: Cell) =>
      cell.state === null || (settled(cell.state, cell.lane) === true && !troubledSinks.has(cell.sink));
    const quiet =
      state === "disabled" ||
      ((state === null || state === "seeded" || state === "live_only") &&
        cells.every((cell) => cell === null || quietCell(cell)));
    const standing = worst.get(index) ?? (quiet && !marked.has(index) ? "settled" : "busy");
    const reindexes = rowReindexes(matrix, index);
    return { index, state, standing, reindexes, cells, signature: signature(state, standing, reindexes, cells) };
  });
  return rows.sort((a, b) => RANK[a.standing] - RANK[b.standing] || (a.index < b.index ? -1 : 1));
}

/// What a row shows of its cells (`Matrix.tsx`'s `CellView`) and decides its operations with
/// (`cellOperations`), and nothing else.
function signature(state: string | null, standing: Standing, reindexes: boolean, cells: readonly (Cell | null)[]) {
  const shown = cells.map((cell) => {
    if (cell === null) return null;
    const lane = cell.lane;
    // An open lane's stall ticks under steady writes but is never shown; a troubled one's is
    // shown to the second.
    const stall = laneTroubled(lane) && lane.stall_seconds !== undefined ? Math.round(lane.stall_seconds) : null;
    return [
      cell.sink,
      cell.state,
      cell.liveOnly,
      lane === null ? null : [lane.health, stall, lane.reason, lane.rebuilding, lane.attaching, lane.seed_blocked],
    ];
  });
  return JSON.stringify([state, standing, reindexes, shown]);
}

/// The rows `filter` keeps, the settled ones folded when more than `FOLD_ABOVE` match.
export function arrange(rows: readonly ListedRow[], filter: string): Arranged {
  const wanted = filter.trim().toLowerCase();
  const kept = (row: ListedRow) => wanted === "" || row.index.toLowerCase().includes(wanted);
  const matching = rows.filter(kept);
  const hidden = rows.filter((row) => (row.standing === "red" || row.standing === "amber") && !kept(row)).length;
  const settledRows = matching.filter((row) => row.standing === "settled");
  if (matching.length <= FOLD_ABOVE || settledRows.length < 2) {
    return { open: matching, folded: [], matching: matching.length, hidden };
  }
  return {
    open: matching.filter((row) => row.standing !== "settled"),
    folded: settledRows,
    matching: matching.length,
    hidden,
  };
}
