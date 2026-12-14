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

/// A reattach's accepted gap, `sinks.<name>.lanes.<index>.gaps[]`.
export interface Gap {
  from: string | null;
  to: string | null;
  settling?: boolean;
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
  /// Whether the lane is `blocked` on its seed (the old generation can't leave the aliases);
  /// absent from an older flusso, read as `false`.
  seed_blocked?: boolean;
  gaps?: Gap[];
  backfill_checkpoints?: number;
}

/// `sinks.<name>`.
export interface Sink {
  phase: SinkPhase;
  /// Whether flusso ever backfills the sink: `false` for a `backfill = false` sink; absent from
  /// an older flusso.
  backfill?: boolean;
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
  /// Absent while the sink maintains no enabled index.
  lanes?: Record<string, Lane>;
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
  } | null;
}

/// `ingest.indexes.<index>.last_error.<kind>`.
export interface IndexFailure {
  message: string;
  at: string;
}

/// `ingest.indexes.<index>`: what the ingest side knows of one enabled index. The optional fields
/// are absent from an older flusso.
export interface IndexIngest {
  documents_waiting?: number;
  backlog_seconds?: number;
  state: "running" | "down";
  down_since?: string;
  last_error: { live: IndexFailure | null; backfill: IndexFailure | null };
  restarts?: { live: number; backfill: number };
  exemption?: "none" | "exempt" | "frozen";
  exemption_since?: string;
  working?: boolean;
  held_by?: "budget" | "lane" | null;
  held_sinks?: string[];
  held_since?: string;
  backfill: { state: "walking" | "retrying" | "waiting"; sinks?: string[]; retry_at?: string } | null;
  pacing_reader?: boolean;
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
  ingest: { indexes: Record<string, IndexIngest> };
  indexes: Record<string, string>;
  changes_captured: number;
  changes_in_flight: number;
  documents_built: number;
  slot_lag_bytes: number | null;
  pinned_by: PinnedBy | null;
  visibility_wait_seconds: number | null;
  slow_query?: { seconds: number; purpose: string } | null;
  applied_position: string | null;
  searchable_position: string | null;
  detached?: LaneRef[];
  errors: number;
  last_error: string | null;
  script_failures?: Record<string, ScriptFailure>;
  memory?: { limit_bytes: number; built_bytes: number; backfill_bytes: number };
  sinks: Record<string, Sink>;
}

/// The latest poll of one instance: nothing yet, its status, why it didn't answer (`error`, in
/// the words of the dashboard, flusso or the browser; `null` when it didn't answer in time), or
/// why its answer couldn't be read: the first `field` not as flusso writes it, else the browser's
/// or the dashboard's `error` (both `null`: the answer isn't a JSON object).
export type Poll =
  | { kind: "waiting" }
  | { kind: "ok"; status: Status }
  | { kind: "down"; error: string | null }
  | { kind: "unreadable"; field: string | null; error: string | null };
