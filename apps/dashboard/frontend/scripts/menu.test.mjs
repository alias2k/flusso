// The matrix row's menu (issue #590): which sections it holds, asked on a sink cell or elsewhere on
// the row, and that an empty one is left out. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { menuSections } from "../src/model/menu.ts";
import { openLane } from "./fixtures.mjs";

const reindexable = (sink) => ({ index: "orders", sink, state: "seeded", liveOnly: false, lane: openLane() });
const reattachable = (sink) => ({
  index: "orders",
  sink,
  state: "detached",
  liveOnly: true,
  lane: { ...openLane(), health: "detached" },
});
const unmaintained = (sink) => ({ index: "orders", sink, state: null, liveOnly: false, lane: null });

const row = (cells, reindexes = cells.some((cell) => cell?.liveOnly === false && cell.state !== null)) => ({
  index: "orders",
  cells,
  reindexes,
});
const idle = () => false;

test("asked on a sink cell, the cell's section comes first, then the row's", () => {
  const sections = menuSections(row([reindexable("primary"), reattachable("audit")]), "primary", idle);
  assert.deepEqual(sections, [
    { kind: "cell", title: "primary", items: [{ op: "reindex", index: "orders", sink: "primary" }] },
    { kind: "row", title: "orders", items: [{ op: "reindex", index: "orders", sink: null }] },
  ]);
});

test("each cell offers its own operations under its sink's name", () => {
  const [cell] = menuSections(row([reindexable("primary"), reattachable("audit")]), "audit", idle);
  assert.deepEqual(cell, { kind: "cell", title: "audit", items: [{ op: "reattach", index: "orders", sink: "audit" }] });
});

test("asked elsewhere on the row, the row's section stands alone", () => {
  const sections = menuSections(row([reindexable("primary")]), null, idle);
  assert.deepEqual(sections, [
    { kind: "row", title: "orders", items: [{ op: "reindex", index: "orders", sink: null }] },
  ]);
});

test("a cell offering nothing leaves its section out, and the row's still shows", () => {
  const sections = menuSections(row([reindexable("primary"), unmaintained("audit")]), "audit", idle);
  assert.deepEqual(
    sections.map((section) => section.kind),
    ["row"],
  );
  assert.deepEqual(
    menuSections(row([reindexable("primary"), null]), "missing", idle).map((section) => section.kind),
    ["row"],
  );
});

test("a row reindexing nowhere leaves its section out, and the cell's still shows", () => {
  const sections = menuSections(row([reattachable("audit")]), "audit", idle);
  assert.deepEqual(
    sections.map((section) => section.kind),
    ["cell"],
  );
});

test("with nothing in either section there is no menu, so the browser's own shows", () => {
  const quiet = row([unmaintained("primary")]);
  assert.deepEqual(menuSections(quiet, "primary", idle), []);
  assert.deepEqual(menuSections(quiet, null, idle), []);
});

test("a target with an operation being sent offers nothing, as its button is disabled", () => {
  const both = row([reindexable("primary"), reindexable("audit")]);
  const cellBusy = menuSections(both, "primary", (sink) => sink === "primary");
  assert.deepEqual(
    cellBusy.map((section) => section.kind),
    ["row"],
  );
  const rowBusy = menuSections(both, "primary", (sink) => sink === null);
  assert.deepEqual(
    rowBusy.map((section) => section.kind),
    ["cell"],
  );
  assert.deepEqual(
    menuSections(both, null, () => true),
    [],
  );
});
