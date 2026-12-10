// The `/status` document a flusso instance serves, as far as the dashboard reads it.
// The fields and their meaning are owned by the manual's HTTP reference
// (`docs/src/reference/http.md`, "GET /status", "Index states", "Lane health").

export type Phase = "starting" | "backfilling" | "live" | "stopping" | "stopped";
export type SinkPhase = "starting" | "backfilling" | "live" | "failed" | "stopped";
export type LaneHealth = "open" | "refused" | "blocked" | "restaging" | "detached";

/// One `(index, sink)` lane.
export interface LaneRef {
  index: string;
  sink: string;
}

/// `sinks.<name>.lanes.<index>`. The optional fields are absent while they don't apply.
export interface Lane {
  applied_position: string | null;
  searchable_position: string | null;
  outstanding: number;
  stall_seconds?: number;
  wal_behind_bytes?: number;
  health: LaneHealth;
  parked_since?: string;
  next_probe?: string;
  reason?: string;
  rebuilding?: number;
  attaching?: boolean;
}

/// `sinks.<name>`.
export interface Sink {
  phase: SinkPhase;
  indexes: Record<string, string>;
  changes_committed: number;
  changes_in_flight: number;
  envelopes_applied: number;
  batches: number;
  documents_quarantined: number;
  last_flush_micros: number;
  detached_lanes?: string[];
  applied_position: string | null;
  searchable_position: string | null;
  lanes: Record<string, Lane>;
}

/// `script_failures.<index>`.
export interface ScriptFailure {
  count: number;
  last: {
    id: string;
    field: string;
    message: string;
    line: number | null;
    column: number | null;
    at: string;
  };
}

/// What holds the replication slot back the most: a lane, or (`sink: null`) an index's backlog.
export interface PinnedBy {
  index: string;
  sink: string | null;
}

/// The whole document.
export interface Status {
  pid: number;
  phase: Phase;
  uptime_seconds: number;
  indexes: Record<string, string>;
  changes_captured: number;
  changes_in_flight: number;
  documents_built: number;
  slot_lag_bytes: number | null;
  pinned_by: PinnedBy | null;
  visibility_wait_seconds: number | null;
  applied_position: string | null;
  searchable_position: string | null;
  detached?: LaneRef[];
  errors: number;
  last_error: string | null;
  script_failures?: Record<string, ScriptFailure>;
  sinks: Record<string, Sink>;
}

/// The latest poll of one instance: nothing yet, its status, or why it didn't answer (`error`, in
/// the words of the dashboard, flusso or the browser; `null` when it didn't answer in time).
export type Poll = { kind: "waiting" } | { kind: "ok"; status: Status } | { kind: "down"; error: string | null };
