// The status page at hundreds of indexes (issue #587): a deployment shaped like a real one (150
// indexes on one sink, a few troubled) read as an older flusso writes it, the matrix's rows
// troubled first with the healthy rest folded and a name filter, and the problems grouped by kind.
// Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { en } from "../src/locales/en.ts";
import { it as italian } from "../src/locales/it.ts";
import { groupProblems, GROUP_KEY, GROUP_OPEN_MAX, levelCounts } from "../src/model/groups.ts";
import { health } from "../src/model/health.ts";
import { cellKey, cellOperations, readMatrix } from "../src/model/matrix.ts";
import { rowKey } from "../src/model/operation.ts";
import { readStatus } from "../src/model/read.ts";
import { arrange, FOLD_ABOVE, listRows, markedIndexes } from "../src/model/rows.ts";
import { atScale, runningIndex, scaledName, status, withLane, withSink, without } from "./fixtures.mjs";

const RED_LANE = scaledName(120);
const DOWN = scaledName(42);
const RESTAGING = scaledName(7);
const REBUILDING = scaledName(90);
const BACKFILLING = scaledName(3);

/// 150 indexes, one sink: a lane refused and an index down (red), a lane restaging and one being
/// rebuilt (amber), an index still backfilling with nothing wrong (busy), the rest seeded and open.
const troubled = () => {
  const s = atScale({
    lanes: {
      [RED_LANE]: { health: "refused", reason: "mapping conflict" },
      [RESTAGING]: { health: "restaging" },
      [REBUILDING]: { rebuilding: 2 },
    },
  });
  s.ingest.indexes[DOWN] = { ...runningIndex(), state: "down" };
  s.sinks.primary.indexes[BACKFILLING] = "backfilling";
  return s;
};

const listed = (s, marks = new Map()) =>
  listRows(readMatrix(s), health({ kind: "ok", status: s }, []).problems, markedIndexes(marks));
const names = (rows) => rows.map((r) => r.index);

// --- reading an older flusso ----------------------------------------------------------------

test("a status without a sink's backfill or a lane's seed_blocked reads", () => {
  const s = atScale();
  assert.equal(readStatus(s), s);
  assert.deepEqual(readStatus(withSink({ backfill: "no" })), { misfit: "sinks.primary.backfill" });
  assert.deepEqual(readStatus(withLane({ seed_blocked: 1 })), { misfit: "sinks.primary.lanes.users.seed_blocked" });
});

test("a sink without backfill offers no reattach, and still offers a reindex", () => {
  const detached = atScale({ lanes: { [scaledName(3)]: { health: "detached" } } });
  const cell = readMatrix(detached).cells.get(cellKey(scaledName(3), "primary"));
  assert.deepEqual(cellOperations(cell), ["reindex"]);
  const s = withSink({ backfill: undefined });
  delete s.sinks.primary.backfill;
  s.sinks.primary.lanes.users = { ...s.sinks.primary.lanes.users, health: "detached" };
  assert.deepEqual(cellOperations(readMatrix(s).cells.get(cellKey("users", "primary"))), ["reindex"]);
});

test("a lane without seed_blocked reads as not blocked on its seed", () => {
  const parked = (patch) => {
    const s = withLane({ health: "blocked", rebuilding: 1, ...patch });
    if (!("seed_blocked" in patch)) s.sinks.primary.lanes.users = without(s.sinks.primary.lanes.users, "seed_blocked");
    return cellOperations(readMatrix(s).cells.get(cellKey("users", "primary")));
  };
  assert.deepEqual(parked({}), ["reindex"]);
  assert.deepEqual(parked({ seed_blocked: true }), []);
});

// --- the matrix's rows: troubled first, the healthy rest folded -----------------------------

test("red rows come first, then amber, then busy ones, each by name; the settled rest folds", () => {
  const { open, folded } = arrange(listed(troubled()), "");
  assert.deepEqual(names(open), [DOWN, RED_LANE, RESTAGING, REBUILDING, BACKFILLING]);
  assert.deepEqual(
    open.map((r) => r.standing),
    ["red", "red", "amber", "amber", "busy"],
  );
  assert.equal(folded.length, 145);
  assert.ok(folded.every((r) => r.standing === "settled"));
  assert.deepEqual(names(folded).slice(0, 3), [scaledName(0), scaledName(1), scaledName(2)]);
});

test("a deployment with every index settled folds them all", () => {
  const { open, folded } = arrange(listed(atScale()), "");
  assert.deepEqual(open, []);
  assert.equal(folded.length, 150);
});

test(`a matrix of at most ${FOLD_ABOVE} rows folds nothing`, () => {
  assert.deepEqual(names(arrange(listed(status()), "").open), ["orders", "users"]);
  assert.equal(arrange(listed(atScale({ count: FOLD_ABOVE })), "").folded.length, 0);
  assert.equal(arrange(listed(atScale({ count: FOLD_ABOVE + 1 })), "").folded.length, FOLD_ABOVE + 1);
});

test("a lone settled row is never folded behind a summary line", () => {
  const lanes = Object.fromEntries(
    Array.from({ length: FOLD_ABOVE }, (_, i) => [scaledName(i), { health: "restaging" }]),
  );
  const { open, folded } = arrange(listed(atScale({ count: FOLD_ABOVE + 1, lanes })), "");
  assert.equal(open.length, FOLD_ABOVE + 1);
  assert.deepEqual(folded, []);
});

test("a row with an operation's mark stays open", () => {
  const marks = new Map([
    [rowKey(scaledName(50)), { kind: "sending", op: "reindex" }],
    [cellKey(scaledName(60), "primary"), { kind: "failed", op: "reindex", key: "op.failed", detail: null }],
  ]);
  const { open, folded } = arrange(listed(atScale(), marks), "");
  assert.deepEqual(names(open), [scaledName(50), scaledName(60)]);
  assert.equal(folded.length, 148);
});

// --- the name filter ------------------------------------------------------------------------

test("the filter keeps the rows whose name holds it, any case, and folds what still exceeds the threshold", () => {
  const rows = listed(troubled());
  const tens = arrange(rows, "  INDEX-00 ");
  assert.deepEqual(names(tens.open).slice(0, 3), [RESTAGING, BACKFILLING, scaledName(0)]);
  assert.equal(tens.open.length, 10);
  assert.deepEqual(tens.folded, []);
  const hundred = arrange(rows, "index-0");
  assert.deepEqual(names(hundred.open), [DOWN, RESTAGING, REBUILDING, BACKFILLING]);
  assert.equal(hundred.folded.length, 96);
  assert.equal(hundred.matching, 100);
  assert.deepEqual(arrange(rows, "nothing like it"), { open: [], folded: [], matching: 0 });
});

// --- rows keep their identity while their data holds ----------------------------------------

test("a row's signature holds across polls until its own data changes", () => {
  const before = listed(atScale());
  const after = listed(atScale({ lanes: { [scaledName(5)]: { outstanding: 3 } } }));
  const changed = before.filter((row, i) => row.signature !== after[i].signature);
  assert.deepEqual(names(changed), [scaledName(5)]);
});

// --- problems grouped by kind ---------------------------------------------------------------

test("a reindex of everything is one group of 150, folded", () => {
  const lanes = Object.fromEntries(Array.from({ length: 150 }, (_, i) => [scaledName(i), { rebuilding: 1 }]));
  const s = atScale({ lanes });
  const groups = groupProblems(health({ kind: "ok", status: s }, []).problems);
  assert.equal(groups.length, 1);
  const [group] = groups;
  assert.equal(group.level, "amber");
  assert.equal(group.problems.length, 150);
  assert.deepEqual(group.title, { key: "groups.laneRebuilding", vars: { n: 150 }, words: {} });
  assert.equal(group.open, false);
});

test("groups list red before amber, split by state word, and a lone problem is its own line", () => {
  const s = troubled();
  s.sinks.primary.lanes[scaledName(8)] = { ...s.sinks.primary.lanes[scaledName(8)], health: "refused" };
  s.sinks.primary.lanes[scaledName(9)] = { ...s.sinks.primary.lanes[scaledName(9)], health: "blocked" };
  const groups = groupProblems(health({ kind: "ok", status: s }, []).problems);
  assert.deepEqual(
    groups.map((g) => [g.level, g.problems[0].key, g.problems.length]),
    [
      ["red", "health.indexDown", 1],
      ["red", "health.lane", 2],
      ["red", "health.lane", 1],
      ["amber", "health.lane", 1],
      ["amber", "health.laneRebuilding", 1],
    ],
  );
  assert.deepEqual(groups[1].title, { key: "groups.lane", vars: { n: 2 }, words: { health: "lane.refused" } });
  assert.equal(groups[0].title, null);
  assert.equal(groups[1].open, true);
});

test(`a group of up to ${GROUP_OPEN_MAX} problems is listed open, a larger one folded`, () => {
  const group = (n) => {
    const lanes = Object.fromEntries(Array.from({ length: n }, (_, i) => [scaledName(i), { attaching: true }]));
    return groupProblems(health({ kind: "ok", status: atScale({ lanes }) }, []).problems)[0];
  };
  assert.equal(group(GROUP_OPEN_MAX).open, true);
  assert.equal(group(GROUP_OPEN_MAX + 1).open, false);
});

test("problems that can repeat have a group title in every locale", () => {
  for (const key of Object.values(GROUP_KEY)) {
    assert.ok(key in en, `${key} in en`);
    assert.ok(key in italian, `${key} in it`);
  }
});

test("the header counts problems per level", () => {
  assert.deepEqual(levelCounts(health({ kind: "ok", status: troubled() }, []).problems), { red: 2, amber: 2 });
  assert.deepEqual(levelCounts([]), { red: 0, amber: 0 });
});
