// The matrix's row facts and sorting (issue #588): the ingest tags after an index's name, what
// waits, the backfill's detail in the "All sinks" column, failed documents, the muted settled
// words, the sink card's dot, a sort the reader picks, and the row signature over all of them.
// Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { health } from "../src/model/health.ts";
import {
  backfillDetail,
  ingestTags,
  readMatrix,
  settledWord,
  sinkPhaseLevel,
  waiting,
  warningWord,
} from "../src/model/matrix.ts";
import { readStatus } from "../src/model/read.ts";
import { arrange, listRows, nextSort } from "../src/model/rows.ts";
import { atScale, runningIndex, scaledName, status, without } from "./fixtures.mjs";

const listed = (s) => listRows(readMatrix(s), health({ kind: "ok", status: s }, []).problems, new Set());
const names = (rows) => rows.map((r) => r.index);
const row = (s, index) => listed(s).find((r) => r.index === index);

/// `atScale()` with the ingest entries of some indexes overridden.
const withIngest = (patches) => {
  const s = atScale();
  for (const [index, patch] of Object.entries(patches)) s.ingest.indexes[index] = { ...runningIndex(), ...patch };
  return s;
};

// --- the ingest tags -------------------------------------------------------------------------

test("an index built as usual carries no tag", () => {
  assert.deepEqual(ingestTags(runningIndex()), []);
});

test("a down index is tagged with its last live failure and live restarts, and isn't also tagged not working", () => {
  const error = { message: "connection reset", at: "2026-12-10T10:00:00Z" };
  const tags = ingestTags({
    ...runningIndex(),
    state: "down",
    working: false,
    last_error: { live: error, backfill: null },
    restarts: { live: 3, backfill: 1 },
  });
  assert.deepEqual(tags, [{ kind: "down", error, restarts: 3 }]);
});

test("an exemption, a hold and not working are each a tag, in that order", () => {
  const tags = ingestTags({ ...runningIndex(), exemption: "frozen", held_by: "budget", working: false });
  assert.deepEqual(tags, [
    { kind: "exemption", word: { key: "exemption.frozen" } },
    { kind: "held", by: "budget" },
    { kind: "notWorking" },
  ]);
  assert.deepEqual(ingestTags({ ...runningIndex(), exemption: "parked" })[0].word, { unknown: "parked" });
});

test("an older flusso's ingest entry, without the per-index figures, reads and carries no tag", () => {
  const old = { state: "running", last_error: { live: null, backfill: null }, backfill: null };
  const s = status({ ingest: { indexes: { orders: old, users: old } } });
  assert.equal(readStatus(s), s);
  assert.deepEqual(ingestTags(old), []);
  assert.equal(waiting(old), null);
  assert.deepEqual(ingestTags({ ...old, state: "down" }), [{ kind: "down", error: null, restarts: null }]);
});

test("an ingest figure out of shape is a misfit naming it", () => {
  const s = status();
  s.ingest.indexes.users = { ...runningIndex(), working: "yes" };
  assert.deepEqual(readStatus(s), { misfit: "ingest.indexes.users.working" });
  s.ingest.indexes.users = { ...runningIndex(), restarts: { live: 1 } };
  assert.deepEqual(readStatus(s), { misfit: "ingest.indexes.users.restarts.backfill" });
});

// --- what waits, failures, the backfill's detail ---------------------------------------------

test("what waits shows once the oldest change has waited a whole second, in whole seconds", () => {
  assert.equal(waiting({ ...runningIndex(), documents_waiting: 40, backlog_seconds: 0.4 }), null);
  assert.deepEqual(waiting({ ...runningIndex(), documents_waiting: 1204, backlog_seconds: 12.7 }), {
    documents: 1204,
    seconds: 12,
  });
  assert.deepEqual(waiting({ ...runningIndex(), documents_waiting: 0, backlog_seconds: 3 }), {
    documents: 0,
    seconds: 3,
  });
});

test("what waits is known only where the instance says it, so nothing waiting isn't told from unknown", () => {
  const s = status();
  s.ingest.indexes.orders = { ...runningIndex(), documents_waiting: 0, backlog_seconds: 0 };
  s.ingest.indexes.users = { state: "running", last_error: { live: null, backfill: null }, backfill: null };
  s.indexes.products = "seeded";
  const rows = readMatrix(s).rows;
  const of = (index) => rows.find((r) => r.index === index);
  assert.deepEqual([of("orders").waiting, of("orders").waitingReported], [null, true]);
  assert.deepEqual([of("users").waiting, of("users").waitingReported], [null, false]);
  assert.deepEqual([of("products").waiting, of("products").waitingReported], [null, false]);
});

test("a backfill's detail: running, a retry with its due time, waiting for the index, or a word unknown", () => {
  const with_ = (backfill) => backfillDetail({ ...runningIndex(), backfill });
  assert.equal(with_(null), null);
  assert.deepEqual(with_({ state: "walking", sinks: ["primary"] }), { kind: "walking" });
  assert.deepEqual(with_({ state: "retrying", retry_at: "2026-12-10T10:00:30Z" }), {
    kind: "retrying",
    retryAt: "2026-12-10T10:00:30Z",
  });
  assert.deepEqual(with_({ state: "retrying" }), { kind: "retrying", retryAt: null });
  assert.deepEqual(with_({ state: "waiting" }), { kind: "waiting" });
  assert.deepEqual(with_({ state: "queued" }), { kind: "unknown", word: "queued" });
});

test("a row carries its index's script failures, and none until one fails", () => {
  const last = { id: "42", field: "total", message: "boom", line: 1, column: 2, at: "2026-12-10T10:00:00Z" };
  const s = status({ script_failures: { users: { count: 3, last } } });
  const rows = readMatrix(s).rows;
  assert.deepEqual(rows.find((r) => r.index === "users").failures, { count: 3, last });
  assert.equal(rows.find((r) => r.index === "orders").failures, null);
});

test("a script failure without its last fields is a misfit", () => {
  const s = status({ script_failures: { users: { count: 1, last: { id: "1" } } } });
  assert.deepEqual(readStatus(s), { misfit: "script_failures.users.last.field" });
});

// --- how words and dots are shown ------------------------------------------------------------

test("seeded, live only and disabled are settled words; unseeded and detached are warnings", () => {
  for (const word of ["seeded", "live_only", "disabled"]) assert.ok(settledWord(word), word);
  for (const word of ["pending", "backfilling", "rebuilding", "unseeded", "detached", "new"]) {
    assert.ok(!settledWord(word), word);
  }
  assert.deepEqual(["unseeded", "detached", "pending", "seeded"].map(warningWord), [true, true, false, false]);
});

test("a sink card has no dot while live, red when failed or stopped, amber otherwise", () => {
  const level = sinkPhaseLevel;
  assert.equal(level({ key: "phase.live" }), null);
  assert.equal(level({ key: "phase.failed" }), "red");
  assert.equal(level({ key: "phase.stopped" }), "red");
  assert.equal(level({ key: "phase.starting" }), "amber");
  assert.equal(level({ unknown: "draining" }), "amber");
});

// --- standing and sorting --------------------------------------------------------------------

test("a row with a tag or waiting documents isn't settled, so it isn't folded", () => {
  const s = withIngest({
    [scaledName(8)]: { exemption: "exempt" },
    [scaledName(9)]: { documents_waiting: 10, backlog_seconds: 5 },
    [scaledName(10)]: { documents_waiting: 10, backlog_seconds: 0.2 },
  });
  const { open } = arrange(listed(s), "");
  assert.deepEqual(names(open), [scaledName(8), scaledName(9)]);
});

test("a held row stays folded, and holds coming and going move no row", () => {
  const held = {};
  for (let n = 0; n < 149; n += 5) held[scaledName(n)] = { held_by: n % 2 ? "lane" : "budget" };
  const before = arrange(listed(withIngest({})), "");
  const after = arrange(listed(withIngest(held)), "");
  assert.ok(after.folded.some((row) => row.index === scaledName(0) && row.tags.length === 1));
  assert.deepEqual(names(after.open), names(before.open));
  assert.deepEqual(names(after.folded), names(before.folded));
  const standings = (rows) => rows.map((row) => [row.index, row.standing]);
  assert.deepEqual(standings(listed(withIngest(held))), standings(listed(withIngest({}))));
});

test("a header click sorts one way, then the other, then back to the default order", () => {
  assert.deepEqual(nextSort(null, "index"), { by: "index", dir: "asc" });
  assert.deepEqual(nextSort({ by: "index", dir: "asc" }, "index"), { by: "index", dir: "desc" });
  assert.equal(nextSort({ by: "index", dir: "desc" }, "index"), null);
  assert.deepEqual(nextSort(null, "waiting"), { by: "waiting", dir: "desc" });
  assert.deepEqual(nextSort({ by: "waiting", dir: "desc" }, "failures"), { by: "failures", dir: "desc" });
});

test("a picked sort orders every matching row, ties by name, and folds nothing", () => {
  const s = withIngest({
    [scaledName(4)]: { documents_waiting: 50, backlog_seconds: 9 },
    [scaledName(2)]: { documents_waiting: 50, backlog_seconds: 30 },
    [scaledName(7)]: { documents_waiting: 900, backlog_seconds: 2 },
  });
  const rows = listed(s);
  const desc = arrange(rows, "", { by: "waiting", dir: "desc" });
  assert.equal(desc.folded.length, 0);
  assert.equal(desc.open.length, 150);
  assert.deepEqual(names(desc.open.slice(0, 4)), [scaledName(7), scaledName(2), scaledName(4), scaledName(0)]);
  const asc = arrange(rows, "index-00", { by: "waiting", dir: "asc" });
  assert.deepEqual(names(asc.open).slice(-3), [scaledName(4), scaledName(2), scaledName(7)]);
  const byName = arrange(rows, "", { by: "index", dir: "desc" });
  assert.equal(byName.open[byName.open.length - 1].index, scaledName(0));
});

test("sorting by failed documents puts the most failures first", () => {
  const failure = (count) => ({ count, last: null });
  const s = atScale();
  s.script_failures = { [scaledName(3)]: failure(2), [scaledName(1)]: failure(40) };
  const { open } = arrange(listed(s), "", { by: "failures", dir: "desc" });
  assert.deepEqual(names(open.slice(0, 3)), [scaledName(1), scaledName(3), scaledName(0)]);
});

// --- the signature ---------------------------------------------------------------------------

test("a sub-second backlog under steady writes changes no row's signature", () => {
  const before = listed(atScale());
  const steady = {};
  for (let i = 0; i < 150; i += 3) steady[scaledName(i)] = { documents_waiting: 7, backlog_seconds: 0.3 };
  const after = listed(withIngest(steady));
  assert.deepEqual(
    before.filter((r, i) => r.signature !== after[i].signature),
    [],
  );
});

test("each new shown fact changes its row's signature", () => {
  const index = scaledName(5);
  const base = row(atScale(), index).signature;
  const ingestCases = [
    { state: "down" },
    { exemption: "exempt" },
    { held_by: "lane" },
    { working: false },
    { documents_waiting: 3, backlog_seconds: 2 },
    { backfill: { state: "waiting" } },
  ];
  for (const patch of ingestCases) {
    assert.notEqual(row(withIngest({ [index]: patch }), index).signature, base, JSON.stringify(patch));
  }
  const waited = (seconds) =>
    row(withIngest({ [index]: { documents_waiting: 3, backlog_seconds: seconds } }), index).signature;
  assert.equal(waited(2.1), waited(2.9), "shown to the second");
  assert.notEqual(waited(2.9), waited(3.0));
  const failed = atScale();
  failed.script_failures = { [index]: { count: 1, last: null } };
  assert.notEqual(row(failed, index).signature, base);
  const queued = atScale({ lanes: { [index]: { outstanding: 312 } } });
  assert.notEqual(row(queued, index).signature, base);
  const retry = (at) =>
    row(withIngest({ [index]: { backfill: { state: "retrying", retry_at: at } } }), index).signature;
  assert.notEqual(retry("2026-12-10T10:00:30Z"), retry("2026-12-10T10:01:30Z"));
});

test("an older flusso's ingest entries read as rows with nothing to tag", () => {
  const s = atScale();
  for (const name of Object.keys(s.ingest.indexes)) {
    s.ingest.indexes[name] = without(
      without(without(without(runningIndex(), "documents_waiting"), "backlog_seconds"), "working"),
      "exemption",
    );
  }
  assert.equal(readStatus(s), s);
  assert.equal(arrange(listed(s), "").open.length, 0);
});
