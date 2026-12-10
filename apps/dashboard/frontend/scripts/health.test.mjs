// The health rules (issue #581), case by case: each problem with its level, and the instance's
// level from them. Run with `npm test`: Node strips the types of the imported TypeScript, so the
// model runs as is.

import assert from "node:assert/strict";
import { test } from "node:test";

import { en } from "../src/locales/en.ts";
import { it as italian } from "../src/locales/it.ts";
import { health, LAG_RISES } from "../src/model/health.ts";
import { RollingWindow } from "../src/model/window.ts";
import { runningIndex, status, withLane, withSink, without } from "./fixtures.mjs";

/// The health of `latest` after `earlier` polls, 2 s apart, through a real window.
const judge = (latest, earlier = []) => {
  const window = new RollingWindow();
  [...earlier, latest].forEach((s, i) => window.push(i * 2000, s));
  return health({ kind: "ok", status: latest }, window.series());
};

const keys = (h) => h.problems.map((p) => p.key);
const levels = (h) => h.problems.map((p) => p.level);

test("a live instance with nothing wrong is green", () => {
  assert.deepEqual(judge(status()), { level: "green", problems: [] });
});

test("before the first answer the health is unknown", () => {
  assert.equal(health({ kind: "waiting" }, []).level, "unknown");
});

test("an instance that doesn't answer is red, with its error", () => {
  const h = health({ kind: "down", error: "502" }, []);
  assert.equal(h.level, "red");
  assert.deepEqual(h.problems, [{ level: "red", key: "health.unreachable", kind: "unreachable", error: "502" }]);
});

test("an answer that can't be read is red, naming the field", () => {
  const h = health({ kind: "unreadable", field: "sinks.primary.phase", error: null }, []);
  assert.equal(h.level, "red");
  assert.deepEqual(keys(h), ["health.unreadable"]);
  assert.equal(h.problems[0].field, "sinks.primary.phase");
});

test("a failed sink is red", () => {
  const h = judge(withSink({ phase: "failed" }));
  assert.equal(h.level, "red");
  assert.deepEqual(h.problems[0], {
    level: "red",
    key: "health.sinkFailed",
    vars: { sink: "primary" },
    kind: "sinkFailed",
    sink: "primary",
  });
});

test("a stopped phase is red", () => {
  const h = judge(status({ phase: "stopped" }));
  assert.equal(h.level, "red");
  assert.deepEqual(h.problems[0].words, { phase: "phase.stopped" });
});

test("an index whose ingest is down is red, with when and why", () => {
  const down = {
    ...runningIndex(),
    state: "down",
    down_since: "2026-11-19T12:08:41Z",
    last_error: { live: { message: "boom", at: "2026-11-19T12:08:41Z" }, backfill: null },
  };
  const h = judge(status({ ingest: { indexes: { orders: down, users: runningIndex() } } }));
  assert.equal(h.level, "red");
  assert.deepEqual(h.problems, [
    {
      level: "red",
      key: "health.indexDown",
      vars: { index: "orders" },
      kind: "indexDown",
      index: "orders",
      since: "2026-11-19T12:08:41Z",
      error: { message: "boom", at: "2026-11-19T12:08:41Z" },
    },
  ]);
});

test("errors that grew within the window are red, with the last error; errors from before it are not", () => {
  const grew = judge(status({ errors: 3, last_error: "sink primary: boom" }), [status({ errors: 1 })]);
  assert.equal(grew.level, "red");
  assert.deepEqual(grew.problems[0].vars, { count: 2 });
  assert.equal(grew.problems[0].lastError, "sink primary: boom");
  assert.deepEqual(judge(status({ errors: 3, last_error: "old" }), [status({ errors: 3 })]), {
    level: "green",
    problems: [],
  });
});

test("errors counted again after a restart are not growth", () => {
  const before = status({ errors: 5 });
  const after = status({ pid: 7, uptime_seconds: 3, errors: 1 });
  assert.equal(judge(after, [before]).level, "green");
});

test("quarantined documents are red", () => {
  const h = judge(withSink({ documents_quarantined: 4 }));
  assert.equal(h.level, "red");
  assert.deepEqual(h.problems[0].vars, { sink: "primary", count: 4 });
});

test("a refused or blocked lane is red, with its reason, stall age and translated health", () => {
  for (const lane of ["refused", "blocked"]) {
    const h = judge(withLane({ health: lane, reason: `${lane}: x`, stall_seconds: 412 }));
    assert.equal(h.level, "red", lane);
    assert.deepEqual(h.problems, [
      {
        level: "red",
        key: "health.lane",
        vars: { index: "users", sink: "primary" },
        words: { health: `lane.${lane}` },
        kind: "lane",
        index: "users",
        sink: "primary",
        health: lane,
        reason: `${lane}: x`,
        stallSeconds: 412,
      },
    ]);
  }
});

test("a detached lane is red, once, whether the lane or the top-level list says so", () => {
  const byLane = judge(withLane({ health: "detached" }));
  assert.deepEqual(levels(byLane), ["red"]);
  const byList = judge(status({ detached: [{ index: "orders", sink: "audit" }] }));
  assert.deepEqual(byList.problems, [
    {
      level: "red",
      key: "health.lane",
      vars: { index: "orders", sink: "audit" },
      words: { health: "lane.detached" },
      kind: "lane",
      index: "orders",
      sink: "audit",
      health: "detached",
      reason: null,
      stallSeconds: null,
    },
  ]);
  const both = judge(withLane({ health: "detached" }, { detached: [{ index: "users", sink: "primary" }] }));
  assert.equal(both.problems.length, 1);
});

test("a starting, backfilling or stopping phase is amber; live is not", () => {
  for (const phase of ["starting", "backfilling", "stopping"]) {
    const h = judge(status({ phase }));
    assert.equal(h.level, "amber", phase);
    assert.deepEqual(h.problems, [
      { level: "amber", key: "health.phase", words: { phase: `phase.${phase}` }, kind: "phase", phase },
    ]);
  }
  assert.equal(judge(status({ phase: "live" })).level, "green");
});

test("a visibility wait is amber", () => {
  const h = judge(status({ visibility_wait_seconds: 6.4 }));
  assert.equal(h.level, "amber");
  assert.deepEqual(h.problems[0].vars, { seconds: 6 });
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

/// The health after one poll every 2 s, the slot lag at `lag(seconds)`.
const lagOver = (seconds, lag) => {
  const window = new RollingWindow();
  let last;
  for (let s = 0; s <= seconds; s += 2) {
    last = status({ uptime_seconds: 412 + s, slot_lag_bytes: lag(s) });
    window.push(s * 1000, last);
  }
  return health({ kind: "ok", status: last }, window.series());
};

test("a slot lag held longer than about two lag samples is flat, and ends the growing streak", () => {
  const rises = (s) => 100 * (1 + Math.min(Math.floor(s / 15), 3));
  assert.deepEqual(keys(lagOver(46, rises)), ["health.lagGrowing"], "the third rise, at 46 s");
  assert.deepEqual(keys(lagOver(76, rises)), ["health.lagGrowing"], "held 30 s");
  assert.deepEqual(keys(lagOver(78, rises)), [], "held 32 s");
  const resumed = (s) => (s < 120 ? rises(s) : 400 + 100 * Math.floor((s - 105) / 15));
  assert.deepEqual(keys(lagOver(150, resumed)), ["health.lagGrowing"], "three rises after the flat");
  assert.deepEqual(keys(lagOver(148, resumed)), [], "two rises after the flat");
});

test("a slot lag rising across a restart counts only from the restart", () => {
  const before = [100, 200, 300].map((v) => status({ slot_lag_bytes: v }));
  const after = [400, 500].map((v, i) => status({ pid: 9, uptime_seconds: i, slot_lag_bytes: v }));
  assert.equal(judge(after.at(-1), [...before, after[0]]).level, "green");
});

test("a script failure is amber, also when flusso has no last failure to show", () => {
  const last = { id: "42", field: "total", message: "x", line: 1, column: 3, at: "2026-12-10T10:00:00Z" };
  const h = judge(status({ script_failures: { orders: { count: 2, last } } }));
  assert.equal(h.level, "amber");
  assert.deepEqual(h.problems, [
    {
      level: "amber",
      key: "health.scriptFailures",
      vars: { index: "orders", count: 2 },
      kind: "script",
      index: "orders",
      failures: { count: 2, last },
    },
  ]);
  assert.equal(judge(status({ script_failures: { orders: { count: 1, last: null } } })).level, "amber");
});

test("a restaging, attaching or rebuilding lane is amber", () => {
  const restaging = judge(withLane({ health: "restaging", reason: "x" }));
  assert.deepEqual(keys(restaging), ["health.lane"]);
  assert.deepEqual(levels(restaging), ["amber"]);
  assert.deepEqual(keys(judge(withLane({ attaching: true }))), ["health.laneAttaching"]);
  assert.deepEqual(keys(judge(withLane({ rebuilding: 1 }))), ["health.laneRebuilding"]);
  assert.equal(judge(withLane({ attaching: true })).level, "amber");
});

test("a sink with no enabled index has no lanes, and is read as having none", () => {
  const s = status();
  const withoutLanes = without(s.sinks.primary, "lanes");
  const h = judge({ ...s, sinks: { primary: withoutLanes } });
  assert.deepEqual(h, { level: "green", problems: [] });
  assert.equal(judge({ ...s, sinks: { primary: { ...withoutLanes, phase: "failed" } } }).level, "red");
});

test("red problems come before amber ones, and every one is listed", () => {
  const h = judge(withSink({ phase: "failed" }, { phase: "starting" }));
  assert.equal(h.level, "red");
  assert.deepEqual(keys(h), ["health.sinkFailed", "health.phase"]);
  assert.deepEqual(levels(h), ["red", "amber"]);
});

test("every problem's key and state words are in every catalog", () => {
  const down = { ...runningIndex(), state: "down" };
  const cases = [
    health({ kind: "down", error: "x" }, []),
    health({ kind: "unreadable", field: null, error: null }, []),
    judge(withSink({ phase: "failed", documents_quarantined: 1 }, { phase: "starting", visibility_wait_seconds: 1 })),
    judge(status({ phase: "stopped", ingest: { indexes: { orders: down } } })),
    judge(status({ phase: "backfilling" })),
    judge(status({ phase: "stopping" })),
    judge(status({ errors: 2 }), [status()]),
    judge(withLane({ health: "blocked" })),
    judge(withLane({ health: "refused" })),
    judge(withLane({ health: "detached" })),
    judge(withLane({ health: "restaging", attaching: true, rebuilding: 1 })),
    judge(status({ script_failures: { a: { count: 1, last: null } } })),
    judge(...((xs) => [xs.at(-1), xs.slice(0, -1)])([1, 2, 3, 4].map((v) => status({ slot_lag_bytes: v })))),
  ];
  const used = cases.flatMap((h) => h.problems.flatMap((p) => [p.key, ...Object.values(p.words ?? {})]));
  for (const key of used) {
    assert.ok(key in en, key);
    assert.ok(key in italian, key);
  }
});
