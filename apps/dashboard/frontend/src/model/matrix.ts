// The sinks × indexes matrix, read off one `/status`: a row per index, a column per sink, and in
// each cell what that sink found of the index, its lane's health when the lane isn't written as
// usual, and the operations the cell offers. A column's header carries the sink's phase, its
// changes in flight, its write rate over the last moments of the window, and how far its
// searchable position trails its applied one.
//
// Which operation applies where follows the manual's HTTP reference ("POST /indexes/<name>/reindex",
// "A reindex that is skipped", "POST /indexes/<name>/reattach"):
// - reindex: on every lane of a sink that can backfill, except one whose rebuild is under way
//   (`rebuilding` or `attaching`), which flusso would skip;
// - reattach: only on a detached lane of a `backfill = false` sink, not already attaching.
//
// `/status` doesn't say whether a sink has `backfill = false`. It shows it two ways: the sink's
// other indexes read `live_only`, and a detached lane's `reason` says `live only` or
// `backfill = false`. A sink that shows neither is taken as one that can backfill.
//
//   const matrix = readMatrix(status);
//   cellOperations(matrix.cells.get(cellKey("users", "primary")));

import { lsnBytes } from "./lsn.ts";
import { LANE_KEY, PHASE_KEY } from "./health.ts";
import type { Lane, LaneHealth, SinkPhase, Status } from "./status.ts";
import { rate, type Sample } from "./window.ts";

export type IndexState =
  "pending" | "seeded" | "backfilling" | "rebuilding" | "unseeded" | "live_only" | "detached" | "disabled";

/// The catalog key of each index state.
export const STATE_KEY: Record<IndexState, string> = {
  pending: "state.pending",
  seeded: "state.seeded",
  backfilling: "state.backfilling",
  rebuilding: "state.rebuilding",
  unseeded: "state.unseeded",
  live_only: "state.liveOnly",
  detached: "state.detached",
  disabled: "state.disabled",
};

/// The catalog key of each sink phase.
export const SINK_PHASE_KEY: Record<SinkPhase, string> = {
  starting: PHASE_KEY.starting,
  backfilling: PHASE_KEY.backfilling,
  live: PHASE_KEY.live,
  failed: "phase.failed",
  stopped: PHASE_KEY.stopped,
};

/// A state word as the page shows it: its catalog key, or the raw word of one this dashboard
/// doesn't know (shown beside a translated "unknown").
export type Word = { key: string } | { unknown: string };

function shown(table: Record<string, string>, word: string): Word {
  const key = Object.keys(table).includes(word) ? table[word] : undefined;
  return key === undefined ? { unknown: word } : { key };
}

export type Operation = "reindex" | "reattach";

/// One `(index, sink)` cell.
export interface Cell {
  index: string;
  sink: string;
  /// What the sink found of the index; `null` when the sink doesn't maintain it.
  state: string | null;
  /// The lane, absent while the sink has none for the index (still starting, or no lanes at all).
  lane: Lane | null;
  /// Whether the sink has `backfill = false`, as far as `/status` shows it.
  liveOnly: boolean;
}

/// One sink's column header.
export interface Column {
  sink: string;
  phase: Word;
  inFlight: number;
  /// Changes written per second over the last `RATE_SPAN_MS` of the latest series, `null` with
  /// fewer than two samples there.
  committedPerSecond: number | null;
  /// Bytes of WAL the sink's searchable position trails its applied one; `null` when either is
  /// null or no LSN.
  searchableGapBytes: number | null;
}

/// One index's row header.
export interface Row {
  index: string;
  /// The index's state across sinks (`indexes` at the top level).
  state: string | null;
}

export interface Matrix {
  rows: Row[];
  columns: Column[];
  cells: Map<string, Cell>;
}

/// How far back the column's write rate looks.
export const RATE_SPAN_MS = 30_000;

/// The map key of a cell.
export function cellKey(index: string, sink: string): string {
  return JSON.stringify([index, sink]);
}

/// The matrix of `status`, with each column's rate read off `series` (the window's latest
/// series, holding `status` last).
export function readMatrix(status: Status, series: readonly Sample[] = []): Matrix {
  const sinks = Object.keys(status.sinks).sort();
  const indexes = new Set(Object.keys(status.indexes));
  for (const sink of Object.values(status.sinks)) for (const index of Object.keys(sink.indexes)) indexes.add(index);
  const rows = [...indexes].sort().map((index) => ({ index, state: status.indexes[index] ?? null }));

  const cells = new Map<string, Cell>();
  for (const name of sinks) {
    const sink = status.sinks[name];
    if (!sink) continue;
    const liveOnlySink = Object.values(sink.indexes).includes("live_only");
    for (const { index } of rows) {
      const lane = sink.lanes?.[index] ?? null;
      cells.set(cellKey(index, name), {
        index,
        sink: name,
        state: sink.indexes[index] ?? null,
        lane,
        liveOnly: liveOnlySink || saysLiveOnly(lane),
      });
    }
  }
  return { rows, columns: sinks.map((sink) => column(status, sink, series)), cells };
}

function saysLiveOnly(lane: Lane | null): boolean {
  const reason = lane?.health === "detached" ? (lane.reason ?? "") : "";
  return reason.includes("live only") || reason.includes("backfill = false");
}

function column(status: Status, sink: string, series: readonly Sample[]): Column {
  const s = status.sinks[sink];
  const last = series[series.length - 1];
  const recent = series.filter((sample) => sink in sample.status.sinks && sample.at >= (last?.at ?? 0) - RATE_SPAN_MS);
  return {
    sink,
    phase: shown(SINK_PHASE_KEY, s?.phase ?? ""),
    inFlight: s?.changes_in_flight ?? 0,
    committedPerSecond: rate(recent, (st) => st.sinks[sink]?.changes_committed ?? 0),
    searchableGapBytes: s ? lsnBytes(s.applied_position, s.searchable_position) : null,
  };
}

/// How the cell shows an index state.
export function stateShown(state: string): Word {
  return shown(STATE_KEY, state);
}

/// How the cell shows a lane's health.
export function laneShown(health: string): Word {
  return shown(LANE_KEY, health);
}

/// Whether the cell shows its lane's health: every health but `open`.
export function laneTroubled(lane: Lane | null): lane is Lane {
  return lane !== null && lane.health !== "open";
}

/// Whether a rebuild of the lane's index is under way, so a reindex would be skipped.
function rebuildUnderWay(lane: Lane | null): boolean {
  return lane?.attaching === true || lane?.rebuilding !== undefined;
}

/// The operations a cell offers, in the order its menu lists them.
export function cellOperations(cell: Cell | undefined): Operation[] {
  if (cell?.state === undefined || cell.state === null) return [];
  if (cell.liveOnly) {
    return cell.lane?.health === ("detached" satisfies LaneHealth) && cell.lane.attaching !== true ? ["reattach"] : [];
  }
  return rebuildUnderWay(cell.lane) ? [] : ["reindex"];
}

/// Whether the row offers a reindex on every sink: some cell of it offers one.
export function rowReindexes(matrix: Matrix, index: string): boolean {
  return matrix.columns.some(({ sink }) => cellOperations(matrix.cells.get(cellKey(index, sink))).includes("reindex"));
}
