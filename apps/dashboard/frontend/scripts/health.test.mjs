// The health rules (issue #581), case by case. Run with `npm test`: Node strips the types of the
// imported TypeScript, so the model runs as is.

import assert from "node:assert/strict";
import { test } from "node:test";

import { en } from "../src/locales/en.ts";
import { health, LAG_RISES } from "../src/model/health.ts";
import { RollingWindow } from "../src/model/window.ts";
import { status, withLane, withSink } from "./fixtures.mjs";

/// The health of `latest` after `earlier` polls, 2 s apart, through a real window.
const judge = (latest, earlier = []) => {
  const window = new RollingWindow();
  [...earlier, latest].forEach((s, i) => window.push(i * 2000, s));
  return health({ kind: "ok", status: latest }, window.series());
};

const keys = (h) => h.reasons.map((r) => r.key);

test("a live instance with nothing wrong is green", () => {
  assert.deepEqual(judge(status()), { level: "green", reasons: [] });
});

test("before the first answer the health is unknown", () => {
  assert.equal(health({ kind: "waiting" }, []).level, "unknown");
});

test("an instance that doesn't answer is red", () => {
  const h = health({ kind: "down", error: "502" }, []);
  assert.equal(h.level, "red");
  assert.deepEqual(keys(h), ["health.unreachable"]);
});

test("a failed sink is red", () => {
  const h = judge(withSink({ phase: "failed" }));
  assert.equal(h.level, "red");
  assert.deepEqual(h.reasons[0], { level: "red", key: "health.sinkFailed", vars: { sink: "primary" } });
});

test("errors that grew within the window are red; errors from before it are not", () => {
  const grew = judge(status({ errors: 3 }), [status({ errors: 1 })]);
  assert.equal(grew.level, "red");
  assert.deepEqual(grew.reasons[0].vars, { count: 2 });
  assert.equal(judge(status({ errors: 3 }), [status({ errors: 3 })]).level, "green");
});

test("errors counted again after a restart are not growth", () => {
  const before = status({ errors: 5 });
  const after = status({ pid: 7, uptime_seconds: 3, errors: 1 });
  assert.equal(judge(after, [before]).level, "green");
});

test("quarantined documents are red", () => {
  const h = judge(withSink({ documents_quarantined: 4 }));
  assert.equal(h.level, "red");
  assert.deepEqual(h.reasons[0].vars, { sink: "primary", count: 4 });
});

test("a refused or blocked lane is red", () => {
  for (const lane of ["refused", "blocked"]) {
    const h = judge(withLane({ health: lane, reason: `${lane}: x` }));
    assert.equal(h.level, "red", lane);
    assert.deepEqual(h.reasons[0].vars, { index: "users", sink: "primary", health: lane });
  }
});

test("a detached lane is red, once, whether the lane or the top-level list says so", () => {
  const byLane = judge(withLane({ health: "detached" }));
  assert.deepEqual(keys(byLane), ["health.laneDetached"]);
  const byList = judge(status({ detached: [{ index: "orders", sink: "primary" }] }));
  assert.deepEqual(keys(byList), ["health.laneDetached"]);
  const both = judge(withLane({ health: "detached" }, { detached: [{ index: "users", sink: "primary" }] }));
  assert.deepEqual(keys(both), ["health.laneDetached"]);
});

test("a starting, backfilling or stopping phase is amber; live and stopped are not", () => {
  for (const phase of ["starting", "backfilling", "stopping"]) {
    const h = judge(status({ phase }));
    assert.equal(h.level, "amber", phase);
    assert.deepEqual(h.reasons, [{ level: "amber", key: "health.phase", vars: { phase } }]);
  }
  for (const phase of ["live", "stopped"]) assert.equal(judge(status({ phase })).level, "green", phase);
});

test("a visibility wait is amber", () => {
  const h = judge(status({ visibility_wait_seconds: 6.4 }));
  assert.equal(h.level, "amber");
  assert.deepEqual(h.reasons[0].vars, { seconds: 6 });
});

test("a slot lag that rose at every change is amber; one that fell once is not", () => {
  const lags = (...values) => values.map((v) => status({ slot_lag_bytes: v }));
  const rising = lags(100, 100, 200, 200, 300, 400);
  assert.equal(LAG_RISES, 3);
  assert.deepEqual(keys(judge(rising.at(-1), rising.slice(0, -1))), ["health.lagGrowing"]);
  const fell = lags(100, 200, 150, 300, 400, 500);
  assert.equal(judge(fell.at(-1), fell.slice(0, -1)).level, "green");
  const short = lags(null, 100, 200, 300);
  assert.equal(judge(short.at(-1), short.slice(0, -1)).level, "green");
});

test("a slot lag rising across a restart counts only from the restart", () => {
  const before = [100, 200, 300].map((v) => status({ slot_lag_bytes: v }));
  const after = [400, 500].map((v, i) => status({ pid: 9, uptime_seconds: i, slot_lag_bytes: v }));
  assert.equal(judge(after.at(-1), [...before, after[0]]).level, "green");
});

test("a script failure is amber", () => {
  const failures = {
    orders: {
      count: 2,
      last: { id: "42", field: "total", message: "x", line: 1, column: 3, at: "2026-12-10T10:00:00Z" },
    },
  };
  const h = judge(status({ script_failures: failures }));
  assert.equal(h.level, "amber");
  assert.deepEqual(h.reasons[0].vars, { index: "orders", count: 2 });
});

test("a restaging, attaching or rebuilding lane is amber", () => {
  assert.deepEqual(keys(judge(withLane({ health: "restaging", reason: "x" }))), ["health.laneRestaging"]);
  assert.deepEqual(keys(judge(withLane({ attaching: true }))), ["health.laneAttaching"]);
  assert.deepEqual(keys(judge(withLane({ rebuilding: 1 }))), ["health.laneRebuilding"]);
  assert.equal(judge(withLane({ attaching: true })).level, "amber");
});

test("red wins over amber, and every reason is listed", () => {
  const h = judge(withSink({ phase: "failed" }, { phase: "starting" }));
  assert.equal(h.level, "red");
  assert.deepEqual(keys(h), ["health.sinkFailed", "health.phase"]);
});

test("every reason is a key in the English catalog", () => {
  const cases = [
    health({ kind: "down", error: "x" }, []),
    judge(withSink({ phase: "failed", documents_quarantined: 1 }, { phase: "starting", visibility_wait_seconds: 1 })),
    judge(status({ errors: 2 }), [status()]),
    judge(withLane({ health: "blocked" })),
    judge(withLane({ health: "detached" })),
    judge(withLane({ health: "restaging", attaching: true, rebuilding: 1 })),
    judge(status({ script_failures: { a: { count: 1, last: {} } } })),
    judge(...((xs) => [xs.at(-1), xs.slice(0, -1)])([1, 2, 3, 4].map((v) => status({ slot_lag_bytes: v })))),
  ];
  for (const key of cases.flatMap(keys)) assert.ok(key in en, key);
});
