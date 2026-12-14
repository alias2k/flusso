// One instance's health: red, amber or green, and every problem behind it, from its latest poll
// and the rolling window's latest series. The header's and the menu's dots, the summary and the
// problems list all read this one function, so each problem has one level wherever it is shown.
//
// - red: the instance doesn't answer, or its answer can't be read; the phase is `stopped`; a sink
//   is `failed`; an index's ingest is `down`; `errors` grew within the window;
//   `documents_quarantined` > 0; a lane is `refused`, `blocked` or detached.
// - amber: the phase is `starting`, `backfilling` or `stopping`; `visibility_wait_seconds` or
//   `slow_query` is set; the slot lag keeps growing (`lagGrows`); a script failure exists; an
//   index's backfill is retrying; a lane is `restaging`, attaching or rebuilding; the deployment's
//   or a sink's phase, or a lane's health, is a word this dashboard doesn't know (a newer
//   flusso's): never read as fine.
// - green: no problem. `unknown` only until the first poll answers or fails.
//
// Each problem carries a catalog key and its values (`summary`), so the UI translates it; values
// that are flusso's own state words go in `words` as catalog keys, translated too.
//
//   const { level, problems } = health(poll, window.series());

import type { IndexFailure, Lane, LaneHealth, Phase, Poll, ScriptFailure, SinkPhase, Status } from "./status.ts";
import type { Sample } from "./window.ts";

export type Level = "red" | "amber" | "green" | "unknown";

/// The catalog key naming each level.
export const LEVEL_KEY: Record<Level, string> = {
  red: "level.red",
  amber: "level.amber",
  green: "level.green",
  unknown: "level.unknown",
};

/// The catalog key of each deployment phase.
export const PHASE_KEY: Record<Phase, string> = {
  starting: "phase.starting",
  backfilling: "phase.backfilling",
  live: "phase.live",
  stopping: "phase.stopping",
  stopped: "phase.stopped",
};

/// The catalog key of each lane health.
export const LANE_KEY: Record<LaneHealth, string> = {
  open: "lane.open",
  refused: "lane.refused",
  blocked: "lane.blocked",
  restaging: "lane.restaging",
  detached: "lane.detached",
};

/// Whether `phase` is a deployment phase this dashboard knows.
export function knownPhase(phase: string): phase is Phase {
  return Object.keys(PHASE_KEY).includes(phase);
}

/// How the header shows `phase`: its catalog key, or the raw word of a phase this dashboard
/// doesn't know (shown beside a translated "unknown").
export function phaseShown(phase: string): { key: string } | { unknown: string } {
  return knownPhase(phase) ? { key: PHASE_KEY[phase] } : { unknown: phase };
}

const SINK_PHASES: readonly string[] = ["starting", "backfilling", "live", "failed", "stopped"] satisfies SinkPhase[];

function knownLaneHealth(health: string): health is LaneHealth {
  return Object.keys(LANE_KEY).includes(health);
}

/// What a problem is about, with what the problems list shows of it.
export type Detail =
  | { kind: "unreachable"; error: string | null }
  | { kind: "unreadable"; field: string | null; error: string | null }
  | { kind: "phase"; phase: Phase }
  | { kind: "sinkFailed"; sink: string }
  | { kind: "indexDown"; index: string; since: string | null; error: IndexFailure | null }
  | { kind: "backfillRetrying"; index: string; retryAt: string | null; error: IndexFailure | null }
  | { kind: "unknownState"; word: string; sink: string | null; index: string | null }
  | { kind: "errorsGrew"; count: number; lastError: string | null }
  | { kind: "quarantined"; sink: string; count: number }
  | {
      kind: "lane";
      index: string;
      sink: string;
      health: LaneHealth;
      reason: string | null;
      stallSeconds: number | null;
    }
  | { kind: "laneAttaching"; index: string; sink: string }
  | { kind: "laneRebuilding"; index: string; sink: string }
  | { kind: "visibilityWait"; seconds: number }
  | { kind: "slowQuery"; seconds: number; purpose: string }
  | { kind: "lagGrowing" }
  | { kind: "script"; index: string; failures: ScriptFailure };

/// One thing that needs a look: how bad it is, its one-line summary, and its detail.
export type Problem = Detail & {
  level: "red" | "amber";
  key: string;
  vars?: Record<string, string | number>;
  words?: Record<string, string>;
};

export interface Health {
  level: Level;
  problems: Problem[];
}

/// How many rises of the slot lag, each to a new value, make it "growing". flusso samples the lag
/// every 15 s by default while the dashboard polls every 2 s, so repeats of one value are the
/// same sample and are not counted either way.
export const LAG_RISES = 3;

/// How long the slot lag may hold one value and still be growing: about two of flusso's lag
/// samples (15 s apart). Held longer, it is flat, and the growing streak ends.
export const LAG_FLAT_MS = 30_000;

const BUSY_PHASES: readonly Phase[] = ["starting", "backfilling", "stopping"];

/// The health of an instance whose latest poll is `poll`, with `series` the window's latest series
/// (holding that poll's status last when it answered).
export function health(poll: Poll, series: readonly Sample[]): Health {
  switch (poll.kind) {
    case "waiting":
      return { level: "unknown", problems: [] };
    case "down":
      return judged([{ level: "red", key: "health.unreachable", kind: "unreachable", error: poll.error }]);
    case "unreadable":
      return judged([
        { level: "red", key: "health.unreadable", kind: "unreadable", field: poll.field, error: poll.error },
      ]);
    case "ok":
      return judged([...redProblems(poll.status, series), ...amberProblems(poll.status, series)]);
  }
}

function judged(problems: Problem[]): Health {
  const level = problems.some((p) => p.level === "red") ? "red" : problems.length > 0 ? "amber" : "green";
  return { level, problems };
}

/// Every lane as `[sink, index, lane]`; a sink with no enabled index has none.
function lanes(status: Status): [string, string, Lane][] {
  return Object.entries(status.sinks).flatMap(([sink, s]) =>
    Object.entries(s.lanes ?? {}).map(([index, lane]): [string, string, Lane] => [sink, index, lane]),
  );
}

function redProblems(status: Status, series: readonly Sample[]): Problem[] {
  const out: Problem[] = [];
  if (status.phase === "stopped") {
    out.push({
      level: "red",
      key: "health.phase",
      words: { phase: PHASE_KEY.stopped },
      kind: "phase",
      phase: "stopped",
    });
  }
  for (const [sink, s] of Object.entries(status.sinks)) {
    if (s.phase === "failed")
      out.push({ level: "red", key: "health.sinkFailed", vars: { sink }, kind: "sinkFailed", sink });
  }
  for (const [index, ingest] of Object.entries(status.ingest.indexes)) {
    if (ingest.state !== "down") continue;
    out.push({
      level: "red",
      key: "health.indexDown",
      vars: { index },
      kind: "indexDown",
      index,
      since: ingest.down_since ?? null,
      error: ingest.last_error.live,
    });
  }
  const first = series[0]?.status;
  if (first && status.errors > first.errors) {
    const count = status.errors - first.errors;
    out.push({
      level: "red",
      key: "health.errorsGrew",
      vars: { count },
      kind: "errorsGrew",
      count,
      lastError: status.last_error,
    });
  }
  for (const [sink, s] of Object.entries(status.sinks)) {
    if (s.documents_quarantined > 0) {
      const count = s.documents_quarantined;
      out.push({ level: "red", key: "health.quarantined", vars: { sink, count }, kind: "quarantined", sink, count });
    }
  }
  const listed = new Set<string>();
  for (const [sink, index, lane] of lanes(status)) {
    if (lane.health !== "refused" && lane.health !== "blocked" && lane.health !== "detached") continue;
    listed.add(JSON.stringify([index, sink]));
    out.push(laneProblem("red", index, sink, lane.health, lane.reason ?? null, lane.stall_seconds ?? null));
  }
  for (const { index, sink } of status.detached ?? []) {
    if (listed.has(JSON.stringify([index, sink]))) continue;
    listed.add(JSON.stringify([index, sink]));
    out.push(laneProblem("red", index, sink, "detached", null, null));
  }
  return out;
}

function amberProblems(status: Status, series: readonly Sample[]): Problem[] {
  const out: Problem[] = [];
  if (!knownPhase(status.phase)) {
    out.push(unknownState("health.unknownPhase", status.phase, null, null));
  }
  for (const [sink, s] of Object.entries(status.sinks)) {
    if (!SINK_PHASES.includes(s.phase)) out.push(unknownState("health.unknownSinkPhase", s.phase, sink, null));
  }
  if (BUSY_PHASES.includes(status.phase)) {
    out.push({
      level: "amber",
      key: "health.phase",
      words: { phase: PHASE_KEY[status.phase] },
      kind: "phase",
      phase: status.phase,
    });
  }
  if (status.visibility_wait_seconds !== null) {
    const seconds = Math.round(status.visibility_wait_seconds);
    out.push({ level: "amber", key: "health.visibilityWait", vars: { seconds }, kind: "visibilityWait", seconds });
  }
  if (status.slow_query) {
    const { purpose } = status.slow_query;
    const seconds = Math.round(status.slow_query.seconds);
    out.push({
      level: "amber",
      key: "health.slowQuery",
      vars: { seconds, purpose },
      kind: "slowQuery",
      seconds,
      purpose,
    });
  }
  if (lagGrows(series)) out.push({ level: "amber", key: "health.lagGrowing", kind: "lagGrowing" });
  for (const [index, ingest] of Object.entries(status.ingest.indexes)) {
    if (!INGEST_STATES.includes(ingest.state)) {
      out.push(unknownState("health.unknownIndexState", ingest.state, null, index));
    }
    if (ingest.backfill !== null && !BACKFILL_STATES.includes(ingest.backfill.state)) {
      out.push(unknownState("health.unknownBackfillState", ingest.backfill.state, null, index));
    }
  }
  for (const [index, ingest] of Object.entries(status.ingest.indexes)) {
    if (ingest.backfill?.state !== "retrying") continue;
    out.push({
      level: "amber",
      key: "health.backfillRetrying",
      vars: { index },
      kind: "backfillRetrying",
      index,
      retryAt: ingest.backfill.retry_at ?? null,
      error: ingest.last_error.backfill,
    });
  }
  for (const [index, failures] of Object.entries(status.script_failures ?? {})) {
    if (failures.count > 0) {
      out.push({
        level: "amber",
        key: "health.scriptFailures",
        vars: { index, count: failures.count },
        kind: "script",
        index,
        failures,
      });
    }
  }
  for (const [sink, index, lane] of lanes(status)) {
    if (!knownLaneHealth(lane.health)) out.push(unknownState("health.unknownLane", lane.health, sink, index));
    if (lane.health === "restaging") {
      out.push(laneProblem("amber", index, sink, "restaging", lane.reason ?? null, lane.stall_seconds ?? null));
    }
    if (lane.attaching) {
      out.push({
        level: "amber",
        key: "health.laneAttaching",
        vars: { index, sink },
        kind: "laneAttaching",
        index,
        sink,
      });
    }
    if (lane.rebuilding !== undefined) {
      out.push({
        level: "amber",
        key: "health.laneRebuilding",
        vars: { index, sink },
        kind: "laneRebuilding",
        index,
        sink,
      });
    }
  }
  return out;
}

const INGEST_STATES: readonly string[] = ["running", "down"];
const BACKFILL_STATES: readonly string[] = ["walking", "retrying", "waiting"];

function unknownState(key: string, word: string, sink: string | null, index: string | null): Problem {
  return {
    level: "amber",
    key,
    vars: { word, ...(sink === null ? {} : { sink }), ...(index === null ? {} : { index }) },
    kind: "unknownState",
    word,
    sink,
    index,
  };
}

function laneProblem(
  level: "red" | "amber",
  index: string,
  sink: string,
  health: LaneHealth,
  reason: string | null,
  stallSeconds: number | null,
): Problem {
  return {
    level,
    key: "health.lane",
    vars: { index, sink },
    words: { health: LANE_KEY[health] },
    kind: "lane",
    index,
    sink,
    health,
    reason,
    stallSeconds,
  };
}

/// Whether the slot lag keeps growing: at least `LAG_RISES` rises in a row, each to a new value.
/// A fall ends the streak, and so does one value held longer than `LAG_FLAT_MS` (it is flat);
/// rises after either start a new streak.
export function lagGrows(series: readonly Sample[]): boolean {
  let previous: number | null = null;
  let since = 0;
  let rises = 0;
  for (const { at, status } of series) {
    const lag = status.slot_lag_bytes;
    if (lag === null) continue;
    if (lag === previous) {
      if (at - since > LAG_FLAT_MS) rises = 0;
      continue;
    }
    if (previous !== null) {
      rises = lag < previous ? 0 : rises + 1;
    }
    previous = lag;
    since = at;
  }
  return rises >= LAG_RISES;
}
