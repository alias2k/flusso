// The matrix row's menu (issue #590): which sections it holds, asked on a sink cell or elsewhere on
// the row, and that an empty one is left out. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { followMenu, menuKey, menuSections } from "../src/model/menu.ts";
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

// --- following the `⋯` it was opened from ------------------------------------------------------

const box = (top) => ({ left: 900, top, width: 24, height: 24 });
const button = (key, top, connected = true) => ({ key, top, connected });
const follow = (from, anchor, page) =>
  followMenu(
    from,
    anchor,
    (b) => b.connected,
    () => page.find((b) => b.key === from.key) ?? null,
    (b) => box(b.top),
    (seen) => seen.top + seen.height > 0 && seen.top < 800,
  );

test("a menu whose `⋯` stays put stays", () => {
  const b = button(menuKey("orders", "primary"), 300);
  assert.deepEqual(follow(b, box(300), [b]), { kind: "stay" });
});

test("a menu moves with its `⋯` when the row moves, and to the new `⋯` when the row is mounted anew", () => {
  const b = button(menuKey("orders", "primary"), 300);
  assert.deepEqual(follow({ ...b, top: 120 }, box(300), []), {
    kind: "move",
    button: { ...b, top: 120 },
    anchor: box(120),
  });
  const gone = { ...b, connected: false };
  const fresh = button(b.key, 640);
  assert.deepEqual(follow(gone, box(300), [button(menuKey("orders", null), 640), fresh]), {
    kind: "move",
    button: fresh,
    anchor: box(640),
  });
});

test("a menu whose `⋯` is gone from the page closes", () => {
  const gone = { ...button(menuKey("orders", "primary"), 300), connected: false };
  assert.deepEqual(follow(gone, box(300), [button(menuKey("orders", "audit"), 300)]), { kind: "close" });
});

test("a menu whose `⋯` moves out of sight closes onto it", () => {
  const b = button(menuKey("orders", "primary"), 300);
  const below = { ...b, top: 900 };
  assert.deepEqual(follow(below, box(300), [below]), { kind: "hidden", button: below });
  const gone = { ...b, connected: false };
  const fresh = button(b.key, -40);
  assert.deepEqual(follow(gone, box(300), [fresh]), { kind: "hidden", button: fresh });
});

test("a row's and each cell's `⋯` carry different keys", () => {
  const keys = [
    menuKey("orders", null),
    menuKey("orders", "primary"),
    menuKey("orders", "audit"),
    menuKey("users", null),
  ];
  assert.equal(new Set(keys).size, keys.length);
});
