// Reading a `/status` answer (issue #581): every field the dashboard reads, absent or null where
// flusso writes it so, and a misfit naming the first field that isn't. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { readStatus } from "../src/model/read.ts";
import { runningIndex, status, withLane, withSink, without } from "./fixtures.mjs";

test("the manual's healthy example reads as it is", () => {
  const s = status();
  assert.equal(readStatus(s), s);
});

test("what flusso omits may be absent, and what it writes null may be null", () => {
  const noLanes = without(status().sinks.primary, "lanes");
  const s = status({
    sinks: { primary: noLanes },
    slot_lag_bytes: null,
    pinned_by: null,
    applied_position: null,
    script_failures: { orders: { count: 1, last: null } },
    detached: [{ index: "orders", sink: "primary" }],
  });
  assert.equal(readStatus(s), s);
  const lane = withLane({ health: "refused", reason: "r", stall_seconds: 4, rebuilding: 1, attaching: true });
  assert.equal(readStatus(lane), lane);
});

test("every field the health rules read on an index's ingest state is checked", () => {
  const index = (patch) => status({ ingest: { indexes: { orders: { ...runningIndex(), ...patch } } } });
  const failure = { message: "m", at: "2026-12-10T10:00:00Z" };
  const retrying = index({
    state: "down",
    down_since: "2026-12-10T10:00:00Z",
    last_error: { live: failure, backfill: failure },
    backfill: { state: "retrying", retry_at: "2026-12-10T10:00:30Z" },
  });
  assert.equal(readStatus(retrying), retrying);
  const misfit = (patch) => readStatus(index(patch)).misfit;
  const missing = (key) => readStatus(status({ ingest: { indexes: { orders: without(runningIndex(), key) } } })).misfit;
  assert.equal(missing("last_error"), "ingest.indexes.orders.last_error");
  assert.equal(misfit({ state: "down", last_error: { backfill: null } }), "ingest.indexes.orders.last_error.live");
  assert.equal(
    misfit({ last_error: { live: null, backfill: { at: "x" } } }),
    "ingest.indexes.orders.last_error.backfill",
  );
  assert.equal(misfit({ down_since: 5 }), "ingest.indexes.orders.down_since");
  assert.equal(missing("backfill"), "ingest.indexes.orders.backfill");
  assert.equal(misfit({ backfill: {} }), "ingest.indexes.orders.backfill.state");
  assert.equal(misfit({ backfill: { state: "retrying", retry_at: 1 } }), "ingest.indexes.orders.backfill.retry_at");
});

test("a misfit names the first field out of shape", () => {
  assert.deepEqual(readStatus(null), { misfit: "" });
  assert.deepEqual(readStatus([]), { misfit: "" });
  assert.deepEqual(readStatus(status({ pid: "48213" })), { misfit: "pid" });
  assert.deepEqual(readStatus(status({ sinks: null })), { misfit: "sinks" });
  assert.deepEqual(readStatus(withSink({ phase: 3 })), { misfit: "sinks.primary.phase" });
  assert.deepEqual(readStatus(withSink({ lanes: null })), { misfit: "sinks.primary.lanes" });
  assert.deepEqual(readStatus(withLane({ health: null })), { misfit: "sinks.primary.lanes.users.health" });
  assert.deepEqual(readStatus(withLane({ attaching: "yes" })), { misfit: "sinks.primary.lanes.users.attaching" });
  assert.deepEqual(readStatus(status({ ingest: {} })), { misfit: "ingest.indexes" });
  assert.deepEqual(readStatus(status({ ingest: { indexes: { orders: {} } } })), {
    misfit: "ingest.indexes.orders.state",
  });
  assert.deepEqual(readStatus(status({ detached: [{ index: "orders" }] })), { misfit: "detached" });
  assert.deepEqual(readStatus(status({ script_failures: { orders: { count: 1 } } })), {
    misfit: "script_failures.orders.last",
  });
  assert.deepEqual(readStatus(without(status(), "ingest")), { misfit: "ingest" });
});
