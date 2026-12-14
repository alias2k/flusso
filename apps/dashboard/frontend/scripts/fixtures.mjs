// A healthy `/status`, shaped as the manual's example, for the model tests to bend case by case.

/// A lane that is written as usual.
export const openLane = () => ({
  applied_position: "0/16B3748",
  searchable_position: "0/16B3748",
  outstanding: 0,
  stall_seconds: 0,
  health: "open",
  seed_blocked: false,
});

/// An index the ingest side builds as usual.
export const runningIndex = () => ({
  documents_waiting: 0,
  backlog_seconds: 0,
  state: "running",
  last_error: { live: null, backfill: null },
  restarts: { live: 0, backfill: 0 },
  exemption: "none",
  working: true,
  held_by: null,
  backfill: null,
  pacing_reader: false,
});

/// A live instance with one sink and two indexes, every lane open; `patch` overrides the top level.
export const status = (patch = {}) => ({
  pid: 48213,
  phase: "live",
  uptime_seconds: 412,
  ingest: { indexes: { orders: runningIndex(), users: runningIndex() } },
  indexes: { orders: "seeded", users: "seeded" },
  changes_captured: 1520,
  changes_in_flight: 0,
  documents_built: 2103,
  slot_lag_bytes: 3211264,
  pinned_by: null,
  visibility_wait_seconds: null,
  slow_query: null,
  applied_position: "0/16B3748",
  searchable_position: "0/16B3748",
  errors: 0,
  last_error: null,
  sinks: {
    primary: {
      phase: "live",
      backfill: true,
      indexes: { orders: "seeded", users: "seeded" },
      changes_committed: 1520,
      changes_in_flight: 0,
      envelopes_applied: 2103,
      batches: 87,
      documents_quarantined: 0,
      last_flush_micros: 14210,
      applied_position: "0/16B3748",
      searchable_position: "0/16B3748",
      lanes: { orders: openLane(), users: openLane() },
    },
  },
  ...patch,
});

/// `status()` with the `primary` sink's fields overridden.
export const withSink = (patch, top = {}) => {
  const s = status(top);
  return { ...s, sinks: { primary: { ...s.sinks.primary, ...patch } } };
};

/// `status()` with the `users` lane on `primary` overridden.
export const withLane = (patch, top = {}) => {
  const s = status(top);
  return withSink({ lanes: { ...s.sinks.primary.lanes, users: { ...openLane(), ...patch } } }, top);
};

/// `object` without its `key`, as flusso writes a field it omits.
export const without = (object, key) => Object.fromEntries(Object.entries(object).filter(([k]) => k !== key));

/// The name of the `n`th index of `atScale`, sorting in its order.
export const scaledName = (n) => `index-${String(n).padStart(3, "0")}`;

/// The one mixed-case name `atScale` gives, in place of `scaledName(149)`.
export const MIXED = "index-149-EU";

/// A live instance shaped like a large deployment: `count` indexes on one sink, every one seeded
/// and open, as a flusso older than `sinks.<name>.backfill` and `lanes.<index>.seed_blocked`
/// writes it (neither field present), the 150th named `MIXED`. `lanes` overrides chosen lanes by index name.
export const atScale = ({ count = 150, lanes = {} } = {}) => {
  const names = Array.from({ length: count }, (_, i) => (i === 149 ? MIXED : scaledName(i)));
  const each = (value) => Object.fromEntries(names.map((name) => [name, value(name)]));
  const s = status({
    ingest: { indexes: each(() => runningIndex()) },
    indexes: each(() => "seeded"),
  });
  const sink = without(s.sinks.primary, "backfill");
  const lane = (name) => ({ ...without(openLane(), "seed_blocked"), ...lanes[name] });
  return { ...s, sinks: { primary: { ...sink, indexes: each(() => "seeded"), lanes: each(lane) } } };
};
