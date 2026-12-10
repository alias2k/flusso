// One instance's health: red, amber or green, from its latest poll and the rolling window's
// latest series. The rail's dot, the header and the problems list all read this one function.
//
// - red: the instance doesn't answer; a sink is `failed`; `errors` grew within the window;
//   `documents_quarantined` > 0; a lane is `refused`, `blocked` or detached.
// - amber: the phase is `starting`, `backfilling` or `stopping`; `visibility_wait_seconds` is set;
//   the slot lag grew on every sample in the window; a script failure exists; a lane is
//   `restaging`, attaching or rebuilding.
// - green: otherwise. `unknown` only until the first poll answers or fails.
//
// Each reason is a catalog key plus its values, so the UI translates it.

import type { Poll, Status } from "./status.ts";
import type { Sample } from "./window.ts";

export type Level = "red" | "amber" | "green" | "unknown";

/// The catalog key naming each level.
export const LEVEL_KEY: Record<Level, string> = {
  red: "level.red",
  amber: "level.amber",
  green: "level.green",
  unknown: "level.unknown",
};

/// Why a health isn't green.
export interface Reason {
  level: "red" | "amber";
  key: string;
  vars?: Record<string, string | number>;
}

export interface Health {
  level: Level;
  reasons: Reason[];
}

/// How many rises of the slot lag, each to a new value, make it "growing". flusso samples the lag
/// every 15 s by default while the dashboard polls every 2 s, so repeats of one value are the
/// same sample and are not counted either way.
export const LAG_RISES = 3;

const BUSY_PHASES: readonly string[] = ["starting", "backfilling", "stopping"];

/// The health of an instance whose latest poll is `poll`, with `series` the window's latest series
/// (holding that poll's status last when it answered).
export function health(poll: Poll, series: readonly Sample[]): Health {
  if (poll.kind === "waiting") return { level: "unknown", reasons: [] };
  if (poll.kind === "down") return { level: "red", reasons: [{ level: "red", key: "health.unreachable" }] };
  const reasons = [...redReasons(poll.status, series), ...amberReasons(poll.status, series)];
  const level = reasons.some((r) => r.level === "red") ? "red" : reasons.length > 0 ? "amber" : "green";
  return { level, reasons };
}

function redReasons(status: Status, series: readonly Sample[]): Reason[] {
  const out: Reason[] = [];
  const red = (key: string, vars?: Reason["vars"]) => out.push({ level: "red", key, vars });
  for (const [sink, s] of Object.entries(status.sinks)) {
    if (s.phase === "failed") red("health.sinkFailed", { sink });
  }
  const first = series[0]?.status;
  if (first && status.errors > first.errors) red("health.errorsGrew", { count: status.errors - first.errors });
  for (const [sink, s] of Object.entries(status.sinks)) {
    if (s.documents_quarantined > 0) red("health.quarantined", { sink, count: s.documents_quarantined });
  }
  for (const [sink, s] of Object.entries(status.sinks)) {
    for (const [index, lane] of Object.entries(s.lanes)) {
      if (lane.health === "refused" || lane.health === "blocked") {
        red("health.laneParked", { index, sink, health: lane.health });
      }
    }
  }
  for (const { index, sink } of detachedLanes(status)) red("health.laneDetached", { index, sink });
  return out;
}

function amberReasons(status: Status, series: readonly Sample[]): Reason[] {
  const out: Reason[] = [];
  const amber = (key: string, vars?: Reason["vars"]) => out.push({ level: "amber", key, vars });
  if (BUSY_PHASES.includes(status.phase)) amber("health.phase", { phase: status.phase });
  if (status.visibility_wait_seconds !== null) {
    amber("health.visibilityWait", { seconds: Math.round(status.visibility_wait_seconds) });
  }
  if (lagGrows(series)) amber("health.lagGrowing");
  for (const [index, failures] of Object.entries(status.script_failures ?? {})) {
    if (failures.count > 0) amber("health.scriptFailures", { index, count: failures.count });
  }
  for (const [sink, s] of Object.entries(status.sinks)) {
    for (const [index, lane] of Object.entries(s.lanes)) {
      if (lane.health === "restaging") amber("health.laneRestaging", { index, sink });
      if (lane.attaching) amber("health.laneAttaching", { index, sink });
      if (lane.rebuilding !== undefined) amber("health.laneRebuilding", { index, sink });
    }
  }
  return out;
}

/// Every detached lane, from the lanes' `health` and the top-level `detached` list, once each.
export function detachedLanes(status: Status): { index: string; sink: string }[] {
  const seen = new Map<string, { index: string; sink: string }>();
  const add = (index: string, sink: string) => seen.set(JSON.stringify([index, sink]), { index, sink });
  for (const [sink, s] of Object.entries(status.sinks)) {
    for (const [index, lane] of Object.entries(s.lanes)) if (lane.health === "detached") add(index, sink);
  }
  for (const { index, sink } of status.detached ?? []) add(index, sink);
  return [...seen.values()];
}

/// Whether the slot lag rose at every change across the series, at least `LAG_RISES` times.
export function lagGrows(series: readonly Sample[]): boolean {
  let previous: number | null = null;
  let rises = 0;
  for (const { status } of series) {
    const lag = status.slot_lag_bytes;
    if (lag === null || lag === previous) continue;
    if (previous !== null) {
      if (lag < previous) return false;
      rises++;
    }
    previous = lag;
  }
  return rises >= LAG_RISES;
}
