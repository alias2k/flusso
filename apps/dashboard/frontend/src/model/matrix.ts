// The sinks × indexes matrix, read off one `/status`: a row per index, a column per sink, and in
// each cell what that sink found of the index, its lane's health when the lane isn't written as
// usual, and the operations the cell offers. A row adds what the ingest side reports of its index
// (`ingest.indexes.<index>`: a tag when unusual, what waits, its backfill) and its script failures.
// A column carries the sink's phase, its changes in flight, its write rate over the last moments
// of the window, and how far its searchable position trails its applied one: the sink cards show
// them, the table's header only the name.
//
// Which operation applies where follows the manual's HTTP reference ("POST /indexes/<name>/reindex",
// "A reindex that is skipped", "POST /indexes/<name>/reattach"):
// - reindex: on every lane of a sink that can backfill, except one whose rebuild is starting
//   (`attaching`), running on an open lane, or parked on its seed (`seed_blocked`), which flusso
//   would skip; a rebuild whose lane is parked or restaging for another reason keeps the offer,
//   since a reindex detaches it again and rebuilds;
// - reattach: only on a detached lane of a sink whose `backfill` is `false`, not already attaching.
//   A sink that doesn't say (an older flusso) offers no reattach, and the reindex as above.
//
//   const matrix = readMatrix(status);
//   cellOperations(matrix.cells.get(cellKey("users", "primary")));

import { lsnBytes } from "./lsn.ts";
import { LANE_KEY, PHASE_KEY, type Level } from "./health.ts";
import type { IndexFailure, IndexIngest, Lane, LaneHealth, ScriptFailure, SinkPhase, Status } from "./status.ts";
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
  /// Whether the sink has `backfill = false`; `false` too when it doesn't say.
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

/// Something unusual on the ingest side of an index, shown as a tag after its name: it is `down`
/// (with its last live failure and live restarts, when flusso says), its `exemption`, what holds
/// its builds, or it isn't `working`.
export type IngestTag =
  | { kind: "down"; error: IndexFailure | null; restarts: number | null }
  | { kind: "exemption"; word: Word }
  | { kind: "held"; by: string }
  | { kind: "notWorking" };

/// What waits to be built: `documents_waiting`, and `backlog_seconds` in whole seconds.
export interface Waiting {
  documents: number;
  seconds: number;
}

/// The index's backfill as the "All sinks" column details it; `retryAt` is when a retry is due.
export type BackfillDetail =
  | { kind: "walking" }
  | { kind: "retrying"; retryAt: string | null }
  | { kind: "waiting" }
  | { kind: "unknown"; word: string };

/// One index's row header.
export interface Row {
  index: string;
  /// The index's state across sinks (`indexes` at the top level).
  state: string | null;
  tags: IngestTag[];
  /// `null` while nothing has waited a whole second, or while the instance doesn't say.
  waiting: Waiting | null;
  /// Whether the instance says what waits of the index: an older flusso, or an index with no
  /// ingest entry, doesn't, and then "nothing waits" isn't known.
  waitingReported: boolean;
  backfill: BackfillDetail | null;
  /// `null` until a document of the index fails to build: flusso lists only indexes with a
  /// failure, so none listed is known to be none.
  failures: ScriptFailure | null;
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
  const rows = [...indexes].sort().map((index): Row => {
    const ingest = status.ingest.indexes[index];
    return {
      index,
      state: status.indexes[index] ?? null,
      tags: ingest ? ingestTags(ingest) : [],
      waiting: ingest ? waiting(ingest) : null,
      waitingReported: ingest?.backlog_seconds !== undefined,
      backfill: ingest ? backfillDetail(ingest) : null,
      failures: status.script_failures?.[index] ?? null,
    };
  });

  const cells = new Map<string, Cell>();
  for (const name of sinks) {
    const sink = status.sinks[name];
    if (!sink) continue;
    for (const { index } of rows) {
      const lane = sink.lanes?.[index] ?? null;
      cells.set(cellKey(index, name), {
        index,
        sink: name,
        state: sink.indexes[index] ?? null,
        lane,
        liveOnly: sink.backfill === false,
      });
    }
  }
  return { rows, columns: sinks.map((sink) => column(status, sink, series)), cells };
}

/// The catalog key of each exemption a tag shows.
export const EXEMPTION_KEY: Record<string, string> = { exempt: "exemption.exempt", frozen: "exemption.frozen" };

/// The tags of an index's ingest side, in the order the row shows them. A field an older flusso
/// doesn't send adds no tag.
export function ingestTags(ingest: IndexIngest): IngestTag[] {
  const tags: IngestTag[] = [];
  const down = ingest.state === "down";
  if (down) tags.push({ kind: "down", error: ingest.last_error.live, restarts: ingest.restarts?.live ?? null });
  if (ingest.exemption !== undefined && ingest.exemption !== "none") {
    tags.push({ kind: "exemption", word: shown(EXEMPTION_KEY, ingest.exemption) });
  }
  if (ingest.held_by !== undefined && ingest.held_by !== null) tags.push({ kind: "held", by: ingest.held_by });
  if (!down && ingest.working === false) tags.push({ kind: "notWorking" });
  return tags;
}

/// What waits of an index, or `null` while nothing has waited a whole second. Under steady writes
/// documents wait a few milliseconds between reads and builds; counting those would flicker the
/// column, and re-render the row, on every poll.
export function waiting(ingest: IndexIngest): Waiting | null {
  const seconds = Math.floor(ingest.backlog_seconds ?? 0);
  if (seconds < 1) return null;
  return { documents: ingest.documents_waiting ?? 0, seconds };
}

/// The detail of an index's backfill, or `null` while none runs.
export function backfillDetail(ingest: IndexIngest): BackfillDetail | null {
  const backfill = ingest.backfill;
  if (backfill === null) return null;
  switch (backfill.state) {
    case "walking":
      return { kind: "walking" };
    case "retrying":
      return { kind: "retrying", retryAt: backfill.retry_at ?? null };
    case "waiting":
      return { kind: "waiting" };
    default:
      return { kind: "unknown", word: backfill.state };
  }
}

/// Whether a state word reads as settled (`seeded`, `live_only`, `disabled`), and so is shown muted.
export function settledWord(state: string): boolean {
  return state === "seeded" || state === "live_only" || state === "disabled";
}

/// Whether a state word is shown at warning strength: one that leaves the sink without the index.
export function warningWord(state: string): boolean {
  return state === "unseeded" || state === "detached";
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

/// The health dot a sink card shows beside its phase: none while `live`, red once the sink failed
/// or stopped, amber for any other phase, one this dashboard doesn't know included.
export function sinkPhaseLevel(phase: Word): Level | null {
  if (!("key" in phase)) return "amber";
  if (phase.key === SINK_PHASE_KEY.live) return null;
  return phase.key === SINK_PHASE_KEY.failed || phase.key === SINK_PHASE_KEY.stopped ? "red" : "amber";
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

/// Whether flusso would skip a reindex of the lane: its rebuild is starting, running on an open
/// lane, or parked on its seed (`reindex_refusal`). A rebuild parked or restaging for another reason
/// is detached again and rebuilt.
function rebuildUnderWay(lane: Lane | null): boolean {
  if (lane?.attaching === true) return true;
  return lane?.rebuilding !== undefined && (lane.health === "open" || lane.seed_blocked === true);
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
