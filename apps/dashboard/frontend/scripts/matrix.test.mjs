// The sinks × indexes matrix, its operations and the login (issue #584): what each cell shows and
// offers, a column's searchable gap and rate, how each answer is read, when a requested mark is
// done, and the login per instance. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { cellKey, cellOperations, readMatrix, rowReindexes, stateShown, laneShown } from "../src/model/matrix.ts";
import { marksAfter, QUIET_MS, readAnswer, requestDone, rowKey } from "../src/model/operation.ts";
import { readStatus } from "../src/model/read.ts";
import { basicAuthorization, Sessions, storageKey } from "../src/model/session.ts";
import { RollingWindow } from "../src/model/window.ts";
import { openLane, status, withLane, withSink, without } from "./fixtures.mjs";

const cell = (s, index = "users", sink = "primary") => readMatrix(s).cells.get(cellKey(index, sink));

/// `status()` with a second sink `audit` (`backfill = false`) beside `primary`.
const twoSinks = (auditLane = {}, auditStates = { orders: "live_only", users: "live_only" }) => {
  const s = status();
  return {
    ...s,
    sinks: {
      ...s.sinks,
      audit: {
        ...s.sinks.primary,
        indexes: auditStates,
        lanes: { orders: openLane(), users: { ...openLane(), ...auditLane } },
      },
    },
  };
};

// --- the column's searchable gap -------------------------------------------------------------

test("a column's gap is how many bytes searchable trails applied, across the LSN's two halves", () => {
  const s = withSink({ applied_position: "1/00000010", searchable_position: "0/FFFFFFF0" });
  assert.equal(readMatrix(s).columns[0].searchableGapBytes, 0x20);
});

test("a column's gap is zero when both positions agree, and null while either is null or no LSN", () => {
  assert.equal(readMatrix(status()).columns[0].searchableGapBytes, 0);
  assert.equal(readMatrix(withSink({ searchable_position: null })).columns[0].searchableGapBytes, null);
  assert.equal(readMatrix(withSink({ applied_position: "24" })).columns[0].searchableGapBytes, null);
});

test("a column shows the sink's phase, a word this dashboard doesn't know raw, and its changes in flight", () => {
  const column = readMatrix(withSink({ phase: "failed", changes_in_flight: 7 })).columns[0];
  assert.deepEqual(column.phase, { key: "phase.failed" });
  assert.equal(column.inFlight, 7);
  assert.deepEqual(readMatrix(withSink({ phase: "draining" })).columns[0].phase, { unknown: "draining" });
});

test("a column's write rate is read over the last 30 s of the latest series", () => {
  const window = new RollingWindow();
  const committed = [0, 100, 200, 400, 600];
  committed.forEach((n, i) =>
    window.push(i * 10_000, withSink({ changes_committed: n }, { uptime_seconds: 412 + i * 10 })),
  );
  const latest = window.series().at(-1).status;
  assert.equal(readMatrix(latest, window.series()).columns[0].committedPerSecond, (600 - 100) / 30);
  assert.equal(readMatrix(latest, []).columns[0].committedPerSecond, null);
});

// --- what a cell shows -----------------------------------------------------------------------

test("rows are every index, disabled ones included; columns every sink; both sorted", () => {
  const s = twoSinks();
  const m = readMatrix({ ...s, indexes: { ...s.indexes, archive: "disabled" } });
  assert.deepEqual(
    m.rows.map((r) => [r.index, r.state]),
    [
      ["archive", "disabled"],
      ["orders", "seeded"],
      ["users", "seeded"],
    ],
  );
  assert.deepEqual(
    m.columns.map((c) => c.sink),
    ["audit", "primary"],
  );
  assert.equal(m.cells.get(cellKey("archive", "primary")).state, null);
});

test("a cell holds the sink's state for the index and its lane, and a sink without lanes has none", () => {
  const c = cell(withLane({ health: "blocked", reason: "blocked: closed", stall_seconds: 412 }));
  assert.equal(c.state, "seeded");
  assert.equal(c.lane.health, "blocked");
  assert.equal(c.lane.reason, "blocked: closed");
  assert.equal(cell(withSink({ lanes: undefined, phase: "starting" })).lane, null);
});

test("state words and lane healths this dashboard doesn't know are shown raw", () => {
  for (const state of ["pending", "seeded", "backfilling", "rebuilding", "unseeded", "live_only", "detached"]) {
    assert.ok("key" in stateShown(state), state);
  }
  assert.deepEqual(stateShown("live_only"), { key: "state.liveOnly" });
  assert.deepEqual(stateShown("hibernating"), { unknown: "hibernating" });
  assert.deepEqual(laneShown("refused"), { key: "lane.refused" });
  assert.deepEqual(laneShown("frozen"), { unknown: "frozen" });
  assert.deepEqual(stateShown("constructor"), { unknown: "constructor" });
});

// --- which operations a cell offers ----------------------------------------------------------

test("every index state of a sink that can backfill offers a reindex", () => {
  for (const state of ["pending", "seeded", "backfilling", "rebuilding", "unseeded", "detached", "hibernating"]) {
    const s = withSink({ indexes: { orders: "seeded", users: state } });
    assert.deepEqual(cellOperations(cell(s)), ["reindex"], state);
  }
});

test("every lane health of a sink that can backfill offers a reindex, detached included", () => {
  for (const health of ["open", "refused", "blocked", "restaging", "detached", "frozen"]) {
    assert.deepEqual(cellOperations(cell(withLane({ health, reason: "r" }))), ["reindex"], health);
  }
});

test("a lane whose rebuild is under way offers nothing: flusso would skip the reindex", () => {
  assert.deepEqual(cellOperations(cell(withLane({ health: "detached", attaching: true }))), []);
  assert.deepEqual(cellOperations(cell(withLane({ health: "open", rebuilding: 1 }))), []);
  assert.deepEqual(cellOperations(cell(withLane({ health: "restaging", rebuilding: 2 }))), []);
});

test("a sink with backfill = false offers no reindex, and a reattach only on a detached lane not attaching", () => {
  assert.deepEqual(cellOperations(cell(twoSinks(), "users", "audit")), []);
  for (const health of ["refused", "blocked", "restaging"]) {
    assert.deepEqual(cellOperations(cell(twoSinks({ health, reason: "r" }), "users", "audit")), [], health);
  }
  const detached = twoSinks(
    { health: "detached", reason: "the detach record says detached, live only" },
    {
      orders: "live_only",
      users: "detached",
    },
  );
  assert.deepEqual(cellOperations(cell(detached, "users", "audit")), ["reattach"]);
  const attaching = twoSinks({ health: "detached", attaching: true }, { orders: "live_only", users: "detached" });
  assert.deepEqual(cellOperations(cell(attaching, "users", "audit")), []);
});

test("a detached lane's reason shows backfill = false when the sink's other indexes don't", () => {
  const only = (reason) =>
    withLane({ health: "detached", reason }, { indexes: { orders: "detached", users: "detached" } });
  const alone = (reason) => {
    const s = only(reason);
    return { ...s, sinks: { primary: { ...s.sinks.primary, indexes: { orders: "seeded", users: "detached" } } } };
  };
  assert.deepEqual(cellOperations(cell(alone("the detach record says detached, live only"))), ["reattach"]);
  assert.deepEqual(
    cellOperations(cell(alone("a rebuild of this index was under way … can't seed it (backfill = false): put back"))),
    ["reattach"],
  );
  assert.deepEqual(cellOperations(cell(alone("the detach record says detached"))), ["reindex"]);
});

test("a sink that doesn't maintain the index offers nothing on it", () => {
  const s = twoSinks();
  const m = readMatrix({ ...s, indexes: { ...s.indexes, archive: "disabled" } });
  assert.deepEqual(cellOperations(m.cells.get(cellKey("archive", "primary"))), []);
  assert.equal(rowReindexes(m, "archive"), false);
});

test("a row reindexes on every sink when any of its cells offers a reindex", () => {
  assert.equal(rowReindexes(readMatrix(twoSinks()), "users"), true);
  const rebuilding = withLane({ health: "open", rebuilding: 1 });
  assert.equal(rowReindexes(readMatrix(rebuilding), "users"), false);
});

// --- how each answer is read ------------------------------------------------------------------

test("a 202 to a reindex names the sinks it was queued on, and the sinks it skipped", () => {
  const body = {
    index: "users",
    sink: null,
    queued: true,
    queued_on: ["primary"],
    skipped: [{ sink: "audit", reason: "the index is being rebuilt" }],
  };
  assert.deepEqual(readAnswer("reindex", null, 202, body), {
    kind: "accepted",
    sinks: ["primary"],
    skipped: [{ sink: "audit", reason: "the index is being rebuilt" }],
  });
  assert.deepEqual(readAnswer("reindex", "primary", 202, { queued: true }), {
    kind: "accepted",
    sinks: ["primary"],
    skipped: [],
  });
});

test("a 202 to a reattach names its one sink", () => {
  assert.deepEqual(readAnswer("reattach", "audit", 202, { index: "users", sink: "audit", started: true }), {
    kind: "accepted",
    sinks: ["audit"],
    skipped: [],
  });
});

test("a 409 keeps its reason and every skipped sink", () => {
  const body = {
    error: "nothing to reindex",
    reason: "the index is being rebuilt (starting)",
    index: "users",
    skipped: [
      { sink: "primary", reason: "the index is being rebuilt (starting)" },
      { sink: "audit", reason: "this sink can't rebuild the index (backfill = false): flusso reattach …" },
      { sink: 7 },
    ],
  };
  assert.deepEqual(readAnswer("reindex", null, 409, body), {
    kind: "refused",
    reason: "the index is being rebuilt (starting)",
    error: "nothing to reindex",
    skipped: body.skipped.slice(0, 2),
  });
  assert.deepEqual(readAnswer("reattach", "audit", 409, { error: "e", reason: "the lane is not detached" }), {
    kind: "refused",
    reason: "the lane is not detached",
    error: "e",
    skipped: [],
  });
});

test("401 signs out; 400, 404, 503, 502 and no answer each read as their own error", () => {
  assert.deepEqual(readAnswer("reindex", "primary", 401, null), { kind: "signedOut" });
  const failed = (status, body) => readAnswer("reindex", "primary", status, body);
  assert.deepEqual(failed(400, { error: 'invalid sink name "x y"' }), {
    kind: "failed",
    key: "op.invalid",
    status: 400,
    error: 'invalid sink name "x y"',
  });
  assert.equal(failed(404, { error: "unknown index users", indexes: [] }).key, "op.notFound");
  assert.equal(failed(503, { error: "flusso is stopping …", reason: "stopping" }).key, "op.stopping");
  assert.deepEqual(failed(503, { error: "the operation queue is full" }), {
    kind: "failed",
    key: "op.unavailable",
    status: 503,
    error: "the operation queue is full",
  });
  assert.equal(failed(502, { error: "unreachable" }).key, "op.unreachable");
  assert.deepEqual(failed(0, null), { kind: "failed", key: "op.unreachable", status: 0, error: null });
  assert.deepEqual(failed(500, "not json"), { kind: "failed", key: "op.failed", status: 500, error: null });
});

// --- marks left by an answer -------------------------------------------------------------------

test("a 202 marks each sink it reached as requested and each it skipped with its reason", () => {
  const s = twoSinks();
  const cells = readMatrix(s).cells;
  const answer = readAnswer("reindex", null, 202, {
    queued_on: ["primary"],
    skipped: [{ sink: "audit", reason: "this sink can't rebuild the index" }],
  });
  const marks = marksAfter({ op: "reindex", index: "users", sink: null }, answer, cells, 500);
  assert.deepEqual(Object.fromEntries(marks), {
    [rowKey("users")]: null,
    [cellKey("users", "primary")]: {
      kind: "requested",
      request: { op: "reindex", index: "users", sink: "primary", at: 500, fromSettled: true },
    },
    [cellKey("users", "audit")]: {
      kind: "failed",
      op: "reindex",
      key: "op.skipped",
      detail: "this sink can't rebuild the index",
    },
  });
});

test("a 409 on a row marks the row with its reason and every skipped cell; on a cell, the cell", () => {
  const cells = readMatrix(twoSinks()).cells;
  const body = { error: "e", reason: "first", skipped: [{ sink: "primary", reason: "first" }] };
  const row = marksAfter(
    { op: "reindex", index: "users", sink: null },
    readAnswer("reindex", null, 409, body),
    cells,
    0,
  );
  assert.deepEqual(row.get(rowKey("users")), { kind: "failed", op: "reindex", key: "op.refused", detail: "first" });
  assert.equal(row.get(cellKey("users", "primary")).detail, "first");
  const one = marksAfter(
    { op: "reattach", index: "users", sink: "audit" },
    readAnswer("reattach", "audit", 409, { error: "e", reason: "the lane is not detached" }),
    cells,
    0,
  );
  assert.deepEqual(Object.fromEntries(one), {
    [cellKey("users", "audit")]: {
      kind: "failed",
      op: "reattach",
      key: "op.refused",
      detail: "the lane is not detached",
    },
  });
});

test("an error lands where the operation was asked, replacing what was there", () => {
  const cells = readMatrix(status()).cells;
  const marks = marksAfter(
    { op: "reindex", index: "users", sink: "primary" },
    readAnswer("reindex", "primary", 503, { error: "full" }),
    cells,
    0,
  );
  assert.deepEqual(Object.fromEntries(marks), {
    [cellKey("users", "primary")]: { kind: "failed", op: "reindex", key: "op.unavailable", detail: "full" },
  });
  const out = marksAfter({ op: "reindex", index: "users", sink: "primary" }, { kind: "signedOut" }, cells, 0);
  assert.deepEqual(Object.fromEntries(out), { [cellKey("users", "primary")]: null });
});

// --- requested → done -----------------------------------------------------------------------

/// A window over `statuses`, one every 2 s from t = 0.
const polled = (statuses) => {
  const window = new RollingWindow();
  statuses.forEach((s, i) => window.push(i * 2000, s));
  return window.samples();
};
const request = (patch = {}) => ({
  op: "reindex",
  index: "users",
  sink: "primary",
  at: 1000,
  fromSettled: true,
  ...patch,
});
const users = (state, lane = {}) => withLane(lane, { indexes: { orders: "seeded", users: state } });
const usersOn = (state, lane = {}) => {
  const s = withLane(lane);
  return { ...s, sinks: { primary: { ...s.sinks.primary, indexes: { orders: "seeded", users: state } } } };
};

test("a reindex is done once the index left seeded and came back", () => {
  const before = usersOn("seeded");
  assert.equal(requestDone(request(), polled([before, before])), false);
  assert.equal(requestDone(request(), polled([before, usersOn("backfilling")])), false);
  assert.equal(requestDone(request(), polled([before, usersOn("backfilling"), usersOn("seeded")])), true);
  assert.equal(requestDone(request(), polled([before, usersOn("rebuilding"), usersOn("backfilling")])), false);
});

test("a sample polled before the request landed doesn't count", () => {
  const samples = polled([usersOn("backfilling"), usersOn("seeded")]);
  assert.equal(requestDone(request({ at: 1000 }), samples), false);
  assert.equal(requestDone(request({ at: -1 }), samples), true);
});

test("a reindex too quick to be seen is done once the lane stayed settled for QUIET_MS", () => {
  const steady = Array.from({ length: QUIET_MS / 2000 + 1 }, () => usersOn("seeded"));
  assert.equal(requestDone(request({ at: 0 }), polled(steady.slice(0, -1))), false);
  assert.equal(requestDone(request({ at: 0 }), polled(steady)), true);
});

test("a reindex of a lane not written is done once the lane opens and the index is seeded", () => {
  const blocked = usersOn("seeded", { health: "blocked", reason: "blocked: closed" });
  const asked = request({ fromSettled: false });
  assert.equal(requestDone(asked, polled([blocked, blocked])), false);
  assert.equal(requestDone(asked, polled([blocked, usersOn("backfilling")])), false);
  assert.equal(requestDone(asked, polled([blocked, usersOn("backfilling"), usersOn("seeded")])), true);
  assert.equal(requestDone(asked, polled([blocked, usersOn("seeded", { health: "open", rebuilding: 1 })])), false);
});

test("a reattach is done once the lane is attached and open, live only", () => {
  const asked = request({ op: "reattach", fromSettled: false });
  const detached = usersOn("detached", { health: "detached" });
  const attaching = usersOn("detached", { health: "detached", attaching: true });
  assert.equal(requestDone(asked, polled([detached, attaching])), false);
  assert.equal(requestDone(asked, polled([detached, attaching, usersOn("live_only")])), true);
});

test("a stuck reindex stays requested, and a sink no longer listing the index decides nothing", () => {
  const refused = usersOn("seeded", { health: "refused", reason: "refused: id 7" });
  const asked = request({ fromSettled: false });
  assert.equal(requestDone(asked, polled(Array.from({ length: 20 }, () => refused))), false);
  assert.equal(requestDone(asked, polled([refused, refused, status({ sinks: {} })])), false);
  assert.equal(requestDone(asked, polled([refused, users("seeded"), status({ sinks: {} })])), true);
});

// --- reading the fields the matrix shows ------------------------------------------------------

test("every field the matrix reads is checked as flusso writes it", () => {
  assert.equal(readStatus(without(status(), "indexes")).misfit, "indexes");
  assert.equal(readStatus(status({ indexes: { users: 1 } })).misfit, "indexes.users");
  assert.equal(readStatus(withSink({ indexes: { users: null } })).misfit, "sinks.primary.indexes.users");
  assert.equal(readStatus(withSink({ changes_in_flight: "0" })).misfit, "sinks.primary.changes_in_flight");
  assert.equal(readStatus(withSink({ changes_committed: null })).misfit, "sinks.primary.changes_committed");
  assert.equal(readStatus(withSink({ applied_position: 1 })).misfit, "sinks.primary.applied_position");
  assert.equal(readStatus(withSink({ searchable_position: undefined })).misfit, "sinks.primary.searchable_position");
  const nulls = withSink({ applied_position: null, searchable_position: null });
  assert.equal(readStatus(nulls), nulls);
});

// --- the login per instance -------------------------------------------------------------------

/// A `sessionStorage` stand-in that records what was written.
const memoryStore = () => {
  const map = new Map();
  return {
    map,
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => map.set(k, String(v)),
    removeItem: (k) => map.delete(k),
  };
};

test("the Basic header encodes the name and password as UTF-8", () => {
  assert.equal(basicAuthorization("admin", "flusso"), "Basic YWRtaW46Zmx1c3Nv");
  assert.equal(basicAuthorization("zoë", "pässword"), `Basic ${Buffer.from("zoë:pässword").toString("base64")}`);
});

test("a 200 signs in and keeps the credentials in the store, for that instance only", () => {
  const store = memoryStore();
  const sessions = new Sessions(store);
  assert.deepEqual(sessions.get("prod"), { kind: "signedOut", failure: null });
  sessions.begin("prod", "admin");
  assert.deepEqual(sessions.get("prod"), { kind: "checking", user: "admin" });
  sessions.finish("prod", "admin", "Basic abc", 200, null);
  assert.deepEqual(sessions.get("prod"), { kind: "signedIn", user: "admin" });
  assert.equal(sessions.authorization("prod"), "Basic abc");
  assert.equal(sessions.authorization("staging"), null);
  assert.deepEqual(JSON.parse(store.map.get(storageKey("prod"))), { user: "admin", authorization: "Basic abc" });
  assert.deepEqual(new Sessions(store).get("prod"), { kind: "signedIn", user: "admin" });
});

test("a 401 reports wrong credentials, anything else that the check failed; neither keeps them", () => {
  const store = memoryStore();
  const sessions = new Sessions(store);
  sessions.finish("prod", "admin", "Basic bad", 401, null);
  assert.deepEqual(sessions.get("prod"), { kind: "signedOut", failure: { kind: "wrong" } });
  sessions.finish("prod", "admin", "Basic abc", 502, "unreachable");
  assert.deepEqual(sessions.get("prod"), { kind: "signedOut", failure: { kind: "unavailable", error: "unreachable" } });
  assert.equal(store.map.size, 0);
  assert.equal(sessions.authorization("prod"), null);
});

test("a 401 on an operation signs the instance out as expired; signing out by hand says nothing", () => {
  const store = memoryStore();
  const sessions = new Sessions(store);
  sessions.finish("prod", "admin", "Basic abc", 200, null);
  sessions.finish("staging", "ops", "Basic def", 200, null);
  sessions.signOut("prod", true);
  assert.deepEqual(sessions.get("prod"), { kind: "signedOut", failure: { kind: "expired" } });
  assert.equal(store.map.has(storageKey("prod")), false);
  assert.equal(sessions.authorization("staging"), "Basic def");
  sessions.signOut("staging");
  assert.deepEqual(sessions.get("staging"), { kind: "signedOut", failure: null });
});

test("a listener hears only its own instance, and an unchanged login is the same object", () => {
  const sessions = new Sessions(memoryStore());
  const heard = [];
  const stop = sessions.subscribe("prod", () => heard.push("prod"));
  sessions.subscribe("staging", () => heard.push("staging"));
  assert.equal(sessions.get("prod"), sessions.get("prod"));
  sessions.begin("prod", "admin");
  stop();
  sessions.begin("prod", "admin");
  assert.deepEqual(heard, ["prod"]);
});

test("unreadable stored credentials read as signed out and are dropped", () => {
  const store = memoryStore();
  store.setItem(storageKey("prod"), "{not json");
  store.setItem(storageKey("staging"), JSON.stringify({ user: "admin" }));
  const sessions = new Sessions(store);
  assert.equal(sessions.get("prod").kind, "signedOut");
  assert.equal(sessions.get("staging").kind, "signedOut");
  assert.equal(store.map.size, 0);
});

test("a store that refuses keeps the login in memory for the page's life", () => {
  const refusing = {
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {
      throw new Error("denied");
    },
    removeItem: () => {
      throw new Error("denied");
    },
  };
  for (const store of [refusing, null]) {
    const sessions = new Sessions(store);
    sessions.finish("prod", "admin", "Basic abc", 200, null);
    assert.equal(sessions.authorization("prod"), "Basic abc");
    sessions.signOut("prod", true);
    assert.equal(sessions.authorization("prod"), null);
  }
});
