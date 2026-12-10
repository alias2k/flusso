// A healthy `/status`, shaped as the manual's example, for the model tests to bend case by case.

/// A lane that is written as usual.
export const openLane = () => ({
  applied_position: "0/16B3748",
  searchable_position: "0/16B3748",
  outstanding: 0,
  stall_seconds: 0,
  health: "open",
});

/// A live instance with one sink and two indexes, every lane open; `patch` overrides the top level.
export const status = (patch = {}) => ({
  pid: 48213,
  phase: "live",
  uptime_seconds: 412,
  indexes: { orders: "seeded", users: "seeded" },
  changes_captured: 1520,
  changes_in_flight: 0,
  documents_built: 2103,
  slot_lag_bytes: 3211264,
  pinned_by: null,
  visibility_wait_seconds: null,
  applied_position: "0/16B3748",
  searchable_position: "0/16B3748",
  errors: 0,
  last_error: null,
  sinks: {
    primary: {
      phase: "live",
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
