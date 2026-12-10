// The status page at hundreds of indexes (issue #587): a deployment shaped like a real one (150
// indexes on one sink, a few troubled) read as an older flusso writes it, the matrix's rows
// troubled first with the healthy rest folded and a name filter, and the problems grouped by kind.
// Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { en } from "../src/locales/en.ts";
import { it as italian } from "../src/locales/it.ts";
import { groupIsOpen, groupProblems, GROUP_KEY, GROUP_OPEN_MAX, levelCounts } from "../src/model/groups.ts";
import { health } from "../src/model/health.ts";
import { cellKey, cellOperations, readMatrix } from "../src/model/matrix.ts";
import { rowKey } from "../src/model/operation.ts";
import { readStatus } from "../src/model/read.ts";
import { arrange, bodyLines, FOLD_ABOVE, FOLD_LINE, listRows, markedIndexes, sameRowView } from "../src/model/rows.ts";
import { atScale, MIXED, runningIndex, scaledName, status, withLane, withSink, without } from "./fixtures.mjs";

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
  assert.deepEqual(arrange(rows, "nothing like it"), { open: [], folded: [], matching: 0, hidden: 4 });
});

test("the filter matches a mixed-case name whatever the case typed", () => {
  const rows = listed(troubled());
  for (const typed of ["eu", "EU", "149-Eu"]) assert.deepEqual(names(arrange(rows, typed).open), [MIXED]);
});

test("the filter says how many rows needing a look it hides", () => {
  const rows = listed(troubled());
  assert.equal(arrange(rows, "").hidden, 0);
  assert.equal(arrange(rows, "index-1").hidden, 3);
  assert.equal(arrange(rows, "index-12").hidden, 3);
  assert.equal(arrange(rows, "index-120").hidden, 3);
  assert.equal(arrange(rows, "index-0").hidden, 1);
});

// --- a sink's own problems, and disabled indexes -----------------------------------------------

/// `atScale` with a second sink, `audit`, maintaining the first ten indexes only.
const twoSinks = (phase, quarantined = 0) => {
  const s = atScale();
  const ten = Array.from({ length: 10 }, (_, i) => scaledName(i));
  s.sinks.audit = {
    ...s.sinks.primary,
    phase,
    documents_quarantined: quarantined,
    indexes: Object.fromEntries(ten.map((name) => [name, "seeded"])),
    lanes: Object.fromEntries(ten.map((name) => [name, s.sinks.primary.lanes[name]])),
  };
  return s;
};

test("rows with a cell on a failed, quarantining or unknown sink stay open; the rest fold", () => {
  for (const s of [twoSinks("failed"), twoSinks("live", 4), twoSinks("melting")]) {
    const { open, folded } = arrange(listed(s), "");
    assert.deepEqual(
      names(open),
      Array.from({ length: 10 }, (_, i) => scaledName(i)),
    );
    assert.ok(open.every((row) => row.standing === "busy"));
    assert.equal(folded.length, 140);
  }
  assert.equal(arrange(listed(twoSinks("live")), "").folded.length, 150);
});

test("a disabled index folds with the settled rows", () => {
  const s = atScale();
  for (const name of [scaledName(10), scaledName(11)]) {
    s.indexes[name] = "disabled";
    delete s.ingest.indexes[name];
    delete s.sinks.primary.indexes[name];
    delete s.sinks.primary.lanes[name];
  }
  const { open, folded } = arrange(listed(s), "");
  assert.deepEqual(open, []);
  assert.equal(folded.length, 150);
});

// --- rows keep their identity while their data holds ----------------------------------------

test("a row's signature holds across polls until its own data changes", () => {
  const before = listed(atScale());
  const after = listed(atScale({ lanes: { [scaledName(5)]: { health: "refused" } } }));
  const now = new Map(after.map((row) => [row.index, row.signature]));
  const changed = before.filter((row) => row.signature !== now.get(row.index));
  assert.deepEqual(names(changed), [scaledName(5)]);
});

/// The props the matrix draws each row from, as `Matrix.tsx` builds them on every render.
const views = (rows, onMenu, marks = new Map()) =>
  rows.map((row) => ({
    instance: "prod",
    row,
    marks: [marks.get(rowKey(row.index)), ...row.cells.map((cell) => cell && marks.get(cellKey(row.index, cell.sink)))],
    onMenu,
  }));

test("a poll that changes nothing a row shows re-renders no row, and one that does re-renders only it", () => {
  const onMenu = () => {};
  const before = views(listed(atScale()), onMenu);
  const same = views(listed(atScale()), onMenu);
  assert.deepEqual(
    before.filter((view, i) => !sameRowView(view, same[i])).map((view) => view.row.index),
    [],
  );
  const after = views(listed(atScale({ lanes: { [scaledName(5)]: { health: "refused" } } })), onMenu);
  const byIndex = new Map(after.map((view) => [view.row.index, view]));
  assert.deepEqual(
    before.filter((view) => !sameRowView(view, byIndex.get(view.row.index))).map((view) => view.row.index),
    [scaledName(5)],
  );
});

test("a mark re-renders only its row, and a new menu callback every row", () => {
  const onMenu = () => {};
  const rows = listed(atScale());
  const before = views(rows, onMenu);
  const mark = { kind: "sending", op: "reindex" };
  const marked = views(rows, onMenu, new Map([[cellKey(scaledName(7), "primary"), mark]]));
  assert.deepEqual(
    before.filter((view, i) => !sameRowView(view, marked[i])).map((view) => view.row.index),
    [scaledName(7)],
  );
  const rebuilt = views(rows, () => {});
  assert.ok(before.every((view, i) => !sameRowView(view, rebuilt[i])));
});

test("positions moving on every lane change no row's signature", () => {
  const s = troubled();
  const moved = structuredClone(s);
  for (const lane of Object.values(moved.sinks.primary.lanes)) {
    lane.applied_position = "0/9A0000";
    lane.searchable_position = "0/9B0000";
  }
  const before = listed(s);
  const after = listed(moved);
  assert.notDeepEqual(before[0].cells[0].lane, after[0].cells[0].lane);
  assert.deepEqual(
    before.filter((row, i) => row.signature !== after[i].signature),
    [],
  );
});

test("what a row shows or decides with changes its signature", () => {
  const signature = (lane) =>
    listed(atScale({ lanes: { [scaledName(5)]: lane } })).find((row) => row.index === scaledName(5)).signature;
  const base = signature({});
  for (const lane of [
    { health: "refused" },
    { reason: "why" },
    { rebuilding: 1 },
    { attaching: true },
    { seed_blocked: true },
  ]) {
    assert.notEqual(signature(lane), base, JSON.stringify(lane));
  }
  assert.notEqual(signature({ health: "refused" }), signature({ health: "blocked" }));
  assert.equal(signature({ stall_seconds: 12 }), base, "an open lane's stall is never shown");
  assert.notEqual(signature({ health: "refused", stall_seconds: 12 }), signature({ health: "refused" }));
  const renamed = atScale();
  renamed.sinks.renamed = renamed.sinks.primary;
  delete renamed.sinks.primary;
  assert.notEqual(
    listed(renamed).find((row) => row.index === scaledName(5)).signature,
    base,
    "a renamed sink reaches the cell menus",
  );
  const red = (patch) => {
    const s = twoSinks("live");
    const name = scaledName(5);
    s.sinks.primary.lanes[name] = { ...s.sinks.primary.lanes[name], health: "refused", ...patch.lane };
    Object.assign(s.sinks.audit, patch.audit);
    if (patch.state) s.sinks.audit.indexes = { ...s.sinks.audit.indexes, [name]: patch.state };
    const row = listed(s).find((r) => r.index === name);
    assert.deepEqual([row.standing, row.reindexes], ["red", true]);
    return row.signature;
  };
  for (const patch of [{ lane: { rebuilding: 1 } }, { lane: { attaching: true } }, { audit: { backfill: false } }]) {
    assert.notEqual(red(patch), red({}), JSON.stringify(patch));
  }
  assert.notEqual(red({ state: "backfilling" }), red({}));
});

// --- problems grouped by kind ---------------------------------------------------------------

test("a reindex of everything is one group of 150, folded", () => {
  const s = atScale();
  for (const lane of Object.values(s.sinks.primary.lanes)) lane.rebuilding = 1;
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

test("a group the user didn't open or close follows its size as it grows; their choice stays", () => {
  const group = (n) => {
    const lanes = Object.fromEntries(Array.from({ length: n }, (_, i) => [scaledName(i), { attaching: true }]));
    return groupProblems(health({ kind: "ok", status: atScale({ lanes }) }, []).problems)[0];
  };
  const small = group(2);
  const large = group(150);
  assert.equal(small.key, large.key);
  assert.equal(groupIsOpen(null, small), true);
  assert.equal(groupIsOpen(null, large), false);
  assert.equal(groupIsOpen(true, large), true);
  assert.equal(groupIsOpen(false, small), false);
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

test("a row keeps its key when it moves between the open rows and the folded ones", () => {
  const s = troubled();
  const before = arrange(listed(s), "");
  assert.ok(before.folded.length > 0);
  const moving = before.folded[0].index;
  const keyOf = (lines) => lines.find((line) => line.row?.index === moving)?.key;
  const folded = bodyLines(before, true);
  s.ingest.indexes[moving] = { ...runningIndex(), state: "down" };
  const after = arrange(listed(s), "");
  assert.ok(after.open.some((row) => row.index === moving));
  const opened = bodyLines(after, true);
  assert.equal(keyOf(opened), keyOf(folded));
  for (const lines of [folded, opened, bodyLines(after, false)]) {
    const keys = lines.map((line) => line.key);
    assert.equal(new Set(keys).size, keys.length);
    assert.equal(lines.filter((line) => line.key === FOLD_LINE).length, 1);
  }
  assert.ok(!bodyLines(after, false).some((line) => line.row?.index === after.folded[0].index));
  const fold = listed(status()).map((row) => ({ ...row, index: FOLD_LINE }));
  assert.ok(bodyLines({ open: fold, folded: [] }, false).every((line) => line.key !== FOLD_LINE));
});
