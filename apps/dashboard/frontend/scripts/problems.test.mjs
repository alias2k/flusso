// The problems list (issue #581): what it lists for each kind of trouble, once each. Run with
// `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { problems } from "../src/model/problems.ts";
import { status, withLane, withSink } from "./fixtures.mjs";

const ok = (s) => problems({ kind: "ok", status: s });

test("a healthy instance has no problems, and neither has one not polled yet", () => {
  assert.deepEqual(ok(status()), []);
  assert.deepEqual(problems({ kind: "waiting" }), []);
});

test("an unreachable instance is one problem with its error", () => {
  assert.deepEqual(problems({ kind: "down", error: "connection refused" }), [
    { kind: "unreachable", error: "connection refused" },
  ]);
});

test("the last error and quarantined documents are listed", () => {
  assert.deepEqual(ok(withSink({ documents_quarantined: 3 }, { last_error: "sink primary: boom" })), [
    { kind: "lastError", message: "sink primary: boom" },
    { kind: "quarantined", sink: "primary", count: 3 },
  ]);
});

test("a lane not open is listed with its reason and stall age", () => {
  assert.deepEqual(ok(withLane({ health: "blocked", reason: "blocked: read-only", stall_seconds: 412 })), [
    {
      kind: "lane",
      index: "users",
      sink: "primary",
      health: "blocked",
      reason: "blocked: read-only",
      stallSeconds: 412,
    },
  ]);
});

test("a detached lane is listed once, also when only the top-level list names it", () => {
  const both = ok(withLane({ health: "detached", reason: "r" }, { detached: [{ index: "users", sink: "primary" }] }));
  assert.equal(both.length, 1);
  assert.deepEqual(ok(status({ detached: [{ index: "orders", sink: "audit" }] })), [
    { kind: "lane", index: "orders", sink: "audit", health: "detached", reason: null, stallSeconds: null },
  ]);
});

test("each index's last script failure is listed", () => {
  const last = {
    id: "42",
    field: "variants[2].gross",
    message: "boom",
    line: 3,
    column: 7,
    at: "2026-12-10T10:00:00Z",
  };
  assert.deepEqual(ok(status({ script_failures: { orders: { count: 2, last } } })), [
    { kind: "script", index: "orders", failures: { count: 2, last } },
  ]);
});
