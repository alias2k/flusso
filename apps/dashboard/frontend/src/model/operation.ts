// The private operations as the matrix runs them: what each answer means for the cells, and when a
// cell's "requested" mark is done.
//
// Answers are owned by the manual's HTTP reference ("POST /indexes/<name>/reindex",
// "POST /indexes/<name>/reattach"). A `202` marks every sink it reached as requested (on a row,
// only those whose cell offered a reindex: `queued_on` lists live-only sinks too); a `409`'s
// `skipped` entries land on their own cells, each with its reason; `401` signs the instance out;
// every other answer is an error shown where the operation was asked.
//
// A requested mark is done once `/status` shows the operation's end: the lane written as usual
// again, its index seeded (or live only, after a reattach). The start counts too, so a request on
// a lane already settled waits until it has been seen unsettled. A reindex of a small index can
// start and end between two polls; a lane seen settled in every sample for `QUIET_MS` after the
// request is taken as done. A sample where the sink is `failed` or `starting` doesn't count towards
// that span: the span starts over after it.
//
//   const answer = readAnswer("reindex", "primary", response.status, body);
//   const marks = marksAfter({ op: "reindex", index: "users", sink: "primary" }, answer, cells, now);
//   requestDone(mark.request, window.samples()); // once true, the mark goes

import { cellKey, cellOperations, type Cell, type Operation } from "./matrix.ts";
import type { Status } from "./status.ts";
import type { Sample } from "./window.ts";

/// A sink an operation didn't reach, with flusso's reason.
export interface Skip {
  sink: string;
  reason: string;
}

/// An answer, read.
export type Answer =
  | { kind: "accepted"; sinks: string[]; skipped: Skip[] }
  | { kind: "signedOut" }
  | { kind: "refused"; reason: string | null; error: string | null; skipped: Skip[] }
  | { kind: "failed"; key: string; status: number; error: string | null };

/// What an operation targets: one lane, or (`sink: null`) the index on every sink.
export interface Target {
  op: Operation;
  index: string;
  sink: string | null;
}

/// A request flusso took: its lane, and when its `202` landed (ms, the window's monotonic clock).
export interface Request {
  op: Operation;
  index: string;
  sink: string;
  at: number;
  /// Whether the lane was settled when the operation was asked.
  fromSettled: boolean;
}

/// What a cell, or (keyed by `rowKey`) a row, shows of an operation.
export type Mark =
  | { kind: "sending"; op: Operation }
  | { kind: "requested"; request: Request }
  | { kind: "failed"; op: Operation; key: string; detail: string | null };

/// How long a lane seen settled throughout counts as done.
export const QUIET_MS = 10_000;

/// The map key of a row's own mark.
export function rowKey(index: string): string {
  return JSON.stringify([index]);
}

/// The key a target's marks are stored under.
export function targetKey(target: Target): string {
  return target.sink === null ? rowKey(target.index) : cellKey(target.index, target.sink);
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const text = (v: unknown): string | null => (typeof v === "string" ? v : null);

function skips(value: unknown): Skip[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((item) =>
    isObject(item) && typeof item.sink === "string" && typeof item.reason === "string"
      ? [{ sink: item.sink, reason: item.reason }]
      : [],
  );
}

/// The answer `status` with `body` (the parsed JSON, or `null` when there was none) to `op` asked
/// on `sink` (`null`: every sink). `status` 0 means no answer came at all.
export function readAnswer(op: Operation, sink: string | null, status: number, body: unknown): Answer {
  const b = isObject(body) ? body : {};
  const error = text(b.error);
  switch (status) {
    case 202: {
      const queued = Array.isArray(b.queued_on) ? b.queued_on.filter((s): s is string => typeof s === "string") : null;
      const sinks = op === "reindex" && queued !== null ? queued : sink !== null ? [sink] : [];
      return { kind: "accepted", sinks, skipped: skips(b.skipped) };
    }
    case 401:
      return { kind: "signedOut" };
    case 409:
      return { kind: "refused", reason: text(b.reason), error, skipped: skips(b.skipped) };
    case 400:
      return { kind: "failed", key: "op.invalid", status, error };
    case 404:
      return { kind: "failed", key: "op.notFound", status, error };
    case 503:
      return b.reason === "stopping"
        ? { kind: "failed", key: "op.stopping", status, error }
        : { kind: "failed", key: "op.unavailable", status, error };
    case 0:
      return { kind: "failed", key: "op.unreachable", status, error };
    case 502:
      return { kind: "failed", key: "op.unreachable", status, error: text(b.reason) ?? error };
    default:
      return { kind: "failed", key: "op.failed", status, error };
  }
}

/// Whether a lane is settled: written as usual, no rebuild or attach under way, its index seeded
/// or live only. A sink that doesn't list the index has no lane to settle: `null`.
export function settled(state: string | null, lane: Cell["lane"]): boolean | null {
  if (state === null) return null;
  const quiet = lane === null || (lane.health === "open" && lane.attaching !== true && lane.rebuilding === undefined);
  return quiet && (state === "seeded" || state === "live_only");
}

function settledIn(status: Status, index: string, sink: string): boolean | null {
  const s = status.sinks[sink];
  if (!s) return null;
  return settled(s.indexes[index] ?? null, s.lanes?.[index] ?? null);
}

/// Whether `/status`, polled as `samples` (the window, oldest first), shows `request` done.
export function requestDone(request: Request, samples: readonly Sample[]): boolean {
  let seenUnsettled = !request.fromSettled;
  let quietFrom = request.at;
  let first: number | null = null;
  let latest: { at: number; settled: boolean } | null = null;
  for (const sample of samples) {
    if (sample.at <= request.at) continue;
    const phase = sample.status.sinks[request.sink]?.phase;
    if (phase === "failed" || phase === "starting") {
      quietFrom = sample.at;
      first = null;
      latest = null;
      continue;
    }
    const now = settledIn(sample.status, request.index, request.sink);
    if (now === null) continue;
    first ??= sample.at;
    if (!now) seenUnsettled = true;
    latest = { at: sample.at, settled: now };
  }
  if (latest === null || first === null || !latest.settled) return false;
  return seenUnsettled || (latest.at > first && latest.at - quietFrom >= QUIET_MS);
}

/// The marks an answer to `target` leaves, keyed by `targetKey`/`cellKey`, given the cells as
/// they were when it was asked, and `at`, when its answer landed. The target's own key is always
/// among them, so a mark left by an earlier operation there is replaced.
export function marksAfter(
  target: Target,
  answer: Answer,
  cells: ReadonlyMap<string, Cell>,
  at: number,
): Map<string, Mark | null> {
  const own = targetKey(target);
  const marks = new Map<string, Mark | null>([[own, null]]);
  const skipped = (list: Skip[]) => {
    for (const { sink, reason } of list) {
      marks.set(cellKey(target.index, sink), { kind: "failed", op: target.op, key: "op.skipped", detail: reason });
    }
  };
  switch (answer.kind) {
    case "accepted":
      for (const sink of answer.sinks) {
        const cell = cells.get(cellKey(target.index, sink));
        if (target.sink === null && !cellOperations(cell).includes("reindex")) continue;
        const fromSettled = cell ? settled(cell.state, cell.lane) === true : false;
        marks.set(cellKey(target.index, sink), {
          kind: "requested",
          request: { op: target.op, index: target.index, sink, at, fromSettled },
        });
      }
      skipped(answer.skipped);
      break;
    case "refused":
      if (target.sink === null || answer.skipped.length === 0) {
        marks.set(own, { kind: "failed", op: target.op, key: "op.refused", detail: answer.reason ?? answer.error });
      }
      skipped(answer.skipped);
      break;
    case "failed":
      marks.set(own, { kind: "failed", op: target.op, key: answer.key, detail: answer.error });
      break;
    case "signedOut":
      break;
  }
  return marks;
}
