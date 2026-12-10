// The problems list: what in an instance's latest poll needs a look, in reading order. Empty
// means the page shows no problems section.

import type { LaneHealth, Poll, ScriptFailure } from "./status.ts";

export type Problem =
  | { kind: "unreachable"; error: string | null }
  | { kind: "lastError"; message: string }
  | { kind: "quarantined"; sink: string; count: number }
  | {
      kind: "lane";
      index: string;
      sink: string;
      health: LaneHealth;
      reason: string | null;
      stallSeconds: number | null;
    }
  | { kind: "script"; index: string; failures: ScriptFailure };

/// Every problem `poll` shows.
export function problems(poll: Poll): Problem[] {
  if (poll.kind === "waiting") return [];
  if (poll.kind === "down") return [{ kind: "unreachable", error: poll.error }];
  const status = poll.status;
  const out: Problem[] = [];
  if (status.last_error !== null) out.push({ kind: "lastError", message: status.last_error });
  for (const [sink, s] of Object.entries(status.sinks)) {
    if (s.documents_quarantined > 0) out.push({ kind: "quarantined", sink, count: s.documents_quarantined });
  }
  const listed = new Set<string>();
  for (const [sink, s] of Object.entries(status.sinks)) {
    for (const [index, lane] of Object.entries(s.lanes)) {
      if (lane.health === "open") continue;
      listed.add(JSON.stringify([index, sink]));
      out.push({
        kind: "lane",
        index,
        sink,
        health: lane.health,
        reason: lane.reason ?? null,
        stallSeconds: lane.stall_seconds ?? null,
      });
    }
  }
  for (const { index, sink } of status.detached ?? []) {
    if (listed.has(JSON.stringify([index, sink]))) continue;
    out.push({ kind: "lane", index, sink, health: "detached", reason: null, stallSeconds: null });
  }
  for (const [index, failures] of Object.entries(status.script_failures ?? {})) {
    if (failures.count > 0) out.push({ kind: "script", index, failures });
  }
  return out;
}
