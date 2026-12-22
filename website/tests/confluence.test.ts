import assert from "node:assert/strict";
import { test } from "node:test";
import { feeds, isSameFeed, reachedFeeds, strandsThrough } from "../src/scripts/confluence/flow.ts";
import { START, apply, build, resolve, type Change, type Order } from "../src/scripts/confluence/model.ts";

function order(id: number): Order {
  const found = START.orders.find((row) => row.id === id);
  assert.ok(found);
  return found;
}

test("moving an order reaches the document it left and the one it joined", () => {
  const change: Change = { table: "orders", before: order(12), after: { ...order(12), userId: 1 } };

  const after = apply(START, change);

  assert.deepEqual(resolve(change), [1, 2]);
  assert.equal(build(after, 1)?.orderCount, 3);
  assert.equal(build(after, 2)?.lifetimeCents, null);
});

test("a deleted order reaches the document it was in", () => {
  assert.deepEqual(resolve({ table: "orders", before: order(10), after: null }), [1]);
});

test("a column no document reads reaches nothing", () => {
  assert.deepEqual(resolve({ table: "orders", before: order(11), after: { ...order(11), note: "gift" } }), []);
});

test("every row feeds the document that reads it, and a moved order changes documents", () => {
  const moved = { table: "orders", row: 12, document: 1 } as const;
  const after = apply(START, { table: "orders", before: order(12), after: { ...order(12), userId: 1 } });

  assert.equal(feeds(START).length, 7);
  assert.equal(
    feeds(START).some((feed) => isSameFeed(feed, moved)),
    false,
  );
  assert.ok(feeds(after).some((feed) => isSameFeed(feed, moved)));
});

test("a moved order travels to both documents, and a deleted one still travels", () => {
  const move: Change = { table: "orders", before: order(12), after: { ...order(12), userId: 1 } };

  assert.deepEqual(reachedFeeds(move, resolve(move)), [
    { table: "orders", row: 12, document: 1 },
    { table: "orders", row: 12, document: 2 },
  ]);
  assert.deepEqual(reachedFeeds({ table: "orders", before: order(10), after: null }, [1]), [
    { table: "orders", row: 10, document: 1 },
  ]);
});

test("the strands of a bundle cross between their ends", () => {
  const strands = strandsThrough([
    { x: 0, y: 50 },
    { x: 100, y: 50 },
  ]);
  const ends = strands.map((d) => d.match(/-?[\d.]+/g)?.map(Number) ?? []);
  const [first, last] = [ends[0], ends.at(-1)];

  assert.ok(first && last);
  assert.ok((first[1] ?? 0) < (last[1] ?? 0));
  assert.ok((first.at(-1) ?? 0) > (last.at(-1) ?? 0));
});
