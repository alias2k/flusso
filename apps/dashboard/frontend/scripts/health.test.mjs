// The health rules (issue #581), case by case: each problem with its level, and the instance's
// level from them. Run with `npm test`: Node strips the types of the imported TypeScript, so the
// model runs as is.

import assert from "node:assert/strict";
import { test } from "node:test";

import { en } from "../src/locales/en.ts";
import { it as italian } from "../src/locales/it.ts";
import { health, LAG_RISES, phaseShown } from "../src/model/health.ts";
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

test("a slow source query is amber and says what it reads", () => {
  const reading = "building documents of index `orders`";
  const h = judge(status({ slow_query: { seconds: 41.7, reading } }));
  assert.equal(h.level, "amber");
  assert.deepEqual(h.problems[0].vars, { seconds: 42, reading });
});

test("a flusso that doesn't report slow queries is healthy", () => {
  const older = status();
  delete older.slow_query;
  assert.equal(judge(older).level, "green");
});

/// The health after polls 2 s apart whose slot lags are `values`, the last one current.
const lagsOf = (...values) => {
  const polls = values.map((v) => status({ slot_lag_bytes: v }));
  return judge(polls.at(-1), polls.slice(0, -1));
};

test("a slot lag that rose at every change is amber", () => {
  assert.equal(LAG_RISES, 3);
  assert.deepEqual(keys(lagsOf(100, 100, 200, 200, 300, 400)), ["health.lagGrowing"]);
  assert.equal(lagsOf(null, 100, 200, 300).level, "green");
});

test("a fall ends the growing streak, and rises after it count anew", () => {
  assert.deepEqual(keys(lagsOf(500, 100, 200, 300, 400)), ["health.lagGrowing"]);
  assert.deepEqual(keys(lagsOf(100, 50, 100, 50, 100, 200, 300)), ["health.lagGrowing"], "a sawtooth, then 3 rises");
  assert.equal(lagsOf(100, 50, 100, 50, 100, 200).level, "green", "a sawtooth, then 2 rises");
  assert.equal(lagsOf(100, 200, 300, 400, 350).level, "green", "rises, then a fall");
  assert.equal(lagsOf(100, 200, 150, 300, 400).level, "green", "two rises since the fall");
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

test("a retrying backfill is amber, with its error and when it retries", () => {
  const error = { message: 'relation "orders" does not exist', at: "2026-12-10T10:00:00Z" };
  const retrying = {
    ...runningIndex(),
    last_error: { live: null, backfill: error },
    backfill: { state: "retrying", retry_at: "2026-12-10T10:00:30Z" },
  };
  const h = judge(status({ ingest: { indexes: { orders: retrying } } }));
  assert.equal(h.level, "amber");
  assert.deepEqual(h.problems, [
    {
      level: "amber",
      key: "health.backfillRetrying",
      vars: { index: "orders" },
      kind: "backfillRetrying",
      index: "orders",
      retryAt: "2026-12-10T10:00:30Z",
      error,
    },
  ]);
  const walking = { ...runningIndex(), backfill: { state: "walking", sinks: ["primary"] } };
  assert.equal(judge(status({ ingest: { indexes: { orders: walking } } })).level, "green");
});

test("a phase or lane health this dashboard doesn't know is amber, naming the word", () => {
  const phase = judge(status({ phase: "hibernating" }));
  assert.equal(phase.level, "amber");
  assert.deepEqual(phase.problems, [
    {
      level: "amber",
      key: "health.unknownPhase",
      vars: { word: "hibernating" },
      kind: "unknownState",
      word: "hibernating",
      sink: null,
      index: null,
    },
  ]);
  const sink = judge(withSink({ phase: "draining" }));
  assert.deepEqual(keys(sink), ["health.unknownSinkPhase"]);
  assert.deepEqual(sink.problems[0].vars, { word: "draining", sink: "primary" });
  const lane = judge(withLane({ health: "throttled" }));
  assert.deepEqual(keys(lane), ["health.unknownLane"]);
  assert.deepEqual(lane.problems[0].vars, { word: "throttled", sink: "primary", index: "users" });
  assert.equal(lane.level, "amber");
});

test("the header shows a known phase by its catalog key, and an unknown one as its raw word", () => {
  assert.deepEqual(phaseShown("live"), { key: "phase.live" });
  assert.deepEqual(phaseShown("hibernating"), { unknown: "hibernating" });
  assert.ok("header.unknown" in en && "header.unknown" in italian);
});

test("errors that didn't grow in the window, and a last error, leave the health green", () => {
  const s = status({ errors: 4, last_error: "sink primary: connection refused" });
  assert.equal(judge(s, [s]).level, "green");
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
    judge(status({ phase: "hibernating" })),
    judge(withSink({ phase: "draining" })),
    judge(withLane({ health: "throttled" })),
    judge(status({ ingest: { indexes: { orders: { ...runningIndex(), backfill: { state: "retrying" } } } } })),
    judge(...((xs) => [xs.at(-1), xs.slice(0, -1)])([1, 2, 3, 4].map((v) => status({ slot_lag_bytes: v })))),
  ];
  const used = cases.flatMap((h) => h.problems.flatMap((p) => [p.key, ...Object.values(p.words ?? {})]));
  for (const key of used) {
    assert.ok(key in en, key);
    assert.ok(key in italian, key);
  }
});

test("an index or backfill state this dashboard doesn't know is amber, naming the word", () => {
  const odd = { ...runningIndex(), state: "paused", backfill: { state: "throttled" } };
  const h = judge(status({ ingest: { indexes: { orders: odd } } }));
  assert.deepEqual(keys(h), ["health.unknownIndexState", "health.unknownBackfillState"]);
  assert.deepEqual(h.problems[0].vars, { word: "paused", index: "orders" });
  assert.deepEqual(h.problems[1].vars, { word: "throttled", index: "orders" });
  assert.equal(h.level, "amber");
});
