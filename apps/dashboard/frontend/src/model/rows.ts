// The matrix's rows as the page lists them, so a deployment of hundreds of indexes shows what
// needs a look first and folds the rest.
//
// - Each row stands where its worst problem puts it (`health`'s problems naming its index): red,
//   then amber; then `busy` rows, with no problem of their own but not settled (an index still
//   backfilling, a rebuild, an operation's mark, a cell on a sink with a problem of its own: failed,
//   quarantining, in a phase this page doesn't know; an ingest tag other than `held`, which comes
//   and goes as a healthy sink paces its builder; documents waiting); then `settled` rows: the
//   index disabled, or seeded or live only with every lane written as usual.
//   Within a standing, rows go by name.
// - The name filter keeps the rows whose name holds it, ignoring case and surrounding spaces, and
//   counts the red and amber rows it hides.
// - When more than `FOLD_ABOVE` rows match, the settled ones fold behind one summary line, if at
//   least two would: one row is never swapped for a line about it.
// - A sort the reader picks (by name, by what waits, by failed documents, either way) replaces
//   that order and folds nothing; ties go by name.
// - A row's `signature` holds only what the row shows or decides its operations with, so a poll
//   re-renders only the rows whose data moved: never a lane's positions, which move with any WAL.
//   `sameRowView` is the whole test a row re-renders by.
// - The open rows, the fold line and the unfolded rows are one keyed list (`bodyLines`), so a row
//   moving between the open and the folded ones keeps its element, its focus and its open menu.
//
//   const rows = listRows(readMatrix(status), health.problems, markedIndexes(marks));
//   const { open, folded } = arrange(rows, filter, { by: "waiting", dir: "desc" });

import type { Problem } from "./health.ts";
import { cellKey, laneTroubled, rowReindexes, type Cell, type Matrix, type Row } from "./matrix.ts";
import { settled } from "./operation.ts";

/// Where a row stands, in the order the matrix lists them.
export type Standing = "red" | "amber" | "busy" | "settled";

const RANK: Record<Standing, number> = { red: 0, amber: 1, busy: 2, settled: 3 };

/// How many matching rows the matrix lists before it folds the settled ones.
export const FOLD_ABOVE = 10;

/// A column the reader can sort the rows by.
export type SortKey = "index" | "waiting" | "failures";

/// A sort the reader picked.
export interface Sort {
  by: SortKey;
  dir: "asc" | "desc";
}

/// The sort after a click on `key`'s header: its first direction (names A to Z, numbers largest
/// first), then the other, then back to the default order (`null`).
export function nextSort(current: Sort | null, key: SortKey): Sort | null {
  const first = key === "index" ? "asc" : "desc";
  if (current?.by !== key) return { by: key, dir: first };
  if (current.dir === first) return { by: key, dir: first === "asc" ? "desc" : "asc" };
  return null;
}

/// One index's row: what the matrix reads of it, its cells in column order (`null` where the
/// matrix has none), and whether it offers a reindex on every sink.
export interface ListedRow extends Row {
  standing: Standing;
  reindexes: boolean;
  cells: readonly (Cell | null)[];
  signature: string;
}

/// What a matrix row is drawn from: its instance, its data, its own mark then each cell's, and the
/// one callback its `⋯` buttons open the menu with.
export interface RowView {
  instance: string;
  row: Pick<ListedRow, "signature">;
  marks: readonly unknown[];
  onMenu: unknown;
}

/// Whether a row drawn from `b` looks as one drawn from `a`, so it need not render again: the same
/// signature, marks and callback. Nothing else reaches a row: its highlight is CSS, its menu and
/// the login live in the matrix.
export function sameRowView(a: RowView, b: RowView): boolean {
  return (
    a.row.signature === b.row.signature &&
    a.instance === b.instance &&
    a.onMenu === b.onMenu &&
    a.marks.length === b.marks.length &&
    a.marks.every((mark, i) => mark === b.marks[i])
  );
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
  const rows = matrix.rows.map((row): ListedRow => {
    const { index, state } = row;
    const cells = matrix.columns.map(({ sink }) => matrix.cells.get(cellKey(index, sink)) ?? null);
    const quietCell = (cell: Cell) =>
      cell.state === null || (settled(cell.state, cell.lane) === true && !troubledSinks.has(cell.sink));
    const ingestQuiet = row.tags.every((tag) => tag.kind === "held") && row.waiting === null;
    const quiet =
      state === "disabled" ||
      ((state === null || state === "seeded" || state === "live_only") &&
        ingestQuiet &&
        cells.every((cell) => cell === null || quietCell(cell)));
    const standing = worst.get(index) ?? (quiet && !marked.has(index) ? "settled" : "busy");
    const reindexes = rowReindexes(matrix, index);
    return { ...row, standing, reindexes, cells, signature: signature(row, standing, reindexes, cells) };
  });
  return rows.sort((a, b) => RANK[a.standing] - RANK[b.standing] || (a.index < b.index ? -1 : 1));
}

/// What a row shows (`Matrix.tsx`'s `MatrixRow` and `CellView`) and decides its operations with
/// (`cellOperations`), and nothing else. A retry's countdown ticks inside its own component, so
/// only its due time is here.
function signature(row: Row, standing: Standing, reindexes: boolean, cells: readonly (Cell | null)[]) {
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
      lane === null
        ? null
        : [lane.health, stall, lane.reason, lane.rebuilding, lane.attaching, lane.seed_blocked, lane.outstanding],
    ];
  });
  const { state, tags, waiting, waitingReported, backfill, failures } = row;
  return JSON.stringify([state, tags, waiting, waitingReported, backfill, failures, standing, reindexes, shown]);
}

function compare(a: ListedRow, b: ListedRow, sort: Sort): number {
  const byName = a.index < b.index ? -1 : a.index > b.index ? 1 : 0;
  const sign = sort.dir === "asc" ? 1 : -1;
  switch (sort.by) {
    case "index":
      return sign * byName;
    case "waiting":
      return (
        sign * ((a.waiting?.documents ?? 0) - (b.waiting?.documents ?? 0)) ||
        sign * ((a.waiting?.seconds ?? 0) - (b.waiting?.seconds ?? 0)) ||
        byName
      );
    case "failures":
      return sign * ((a.failures?.count ?? 0) - (b.failures?.count ?? 0)) || byName;
  }
}

/// A line of the matrix's body: a row, or the line the settled rows fold behind.
export type BodyLine = { key: string; row: ListedRow } | { key: typeof FOLD_LINE; row: null };

/// The fold line's key, which no row's key (`JSON` text) can be.
export const FOLD_LINE = "fold";

/// The body's lines in order: the open rows, the fold line when rows fold, and the folded rows
/// while unfolded. Each row is keyed by its index, whichever group holds it.
export function bodyLines(arranged: Pick<Arranged, "open" | "folded">, unfolded: boolean): BodyLine[] {
  const lines: BodyLine[] = arranged.open.map((row) => ({ key: JSON.stringify([row.index]), row }));
  if (arranged.folded.length > 0) lines.push({ key: FOLD_LINE, row: null });
  if (unfolded) for (const row of arranged.folded) lines.push({ key: JSON.stringify([row.index]), row });
  return lines;
}

/// The rows `filter` keeps: in `sort`'s order with nothing folded, or, with no sort picked, as
/// listed with the settled ones folded when more than `FOLD_ABOVE` match.
export function arrange(rows: readonly ListedRow[], filter: string, sort: Sort | null = null): Arranged {
  const wanted = filter.trim().toLowerCase();
  const kept = (row: ListedRow) => wanted === "" || row.index.toLowerCase().includes(wanted);
  const matching = rows.filter(kept);
  const hidden = rows.filter((row) => (row.standing === "red" || row.standing === "amber") && !kept(row)).length;
  if (sort !== null) {
    return { open: matching.sort((a, b) => compare(a, b, sort)), folded: [], matching: matching.length, hidden };
  }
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
