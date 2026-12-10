// What the header and the instance menu say of each instance (issue #593). Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { health } from "../src/model/health.ts";
import { problemsText, worstOf } from "../src/model/instances.ts";
import { en } from "../src/locales/en.ts";
import { status, withLane } from "./fixtures.mjs";

const judged = (answer) => health({ kind: "ok", status: answer }, []);

test("one red instance among the troubled makes the worst level red, and each troubled one counts", () => {
  assert.deepEqual(worstOf(["green", "amber", "red", "amber"]), { level: "red", count: 3 });
});

test("with no red instance the worst level is amber", () => {
  assert.deepEqual(worstOf(["amber", "green"]), { level: "amber", count: 1 });
});

test("instances that are fine or not known yet are no trouble", () => {
  assert.equal(worstOf(["green", "unknown"]), null);
  assert.equal(worstOf([]), null);
});

test("an instance not yet known shows its wait, never that it has no problems", () => {
  assert.deepEqual(problemsText(health({ kind: "waiting" }, [])), { key: "level.unknown" });
});

test("a healthy instance has no problems", () => {
  assert.deepEqual(problemsText(judged(status())), { key: "menu.noProblems" });
});

test("an instance that doesn't answer has one red problem", () => {
  assert.deepEqual(problemsText(health({ kind: "down", error: null }, [])), { key: "menu.red", vars: { red: 1 } });
});

test("only the levels an instance has problems of are counted", () => {
  assert.deepEqual(problemsText(judged(status({ phase: "starting" }))), { key: "menu.amber", vars: { amber: 1 } });
  assert.deepEqual(problemsText(judged(withLane({ health: "blocked" }))), { key: "menu.red", vars: { red: 1 } });
  assert.deepEqual(
    problemsText(judged(withLane({ health: "blocked" }, { phase: "starting", visibility_wait_seconds: 5 }))),
    {
      key: "menu.redAndAmber",
      vars: { red: 1, amber: 2 },
    },
  );
});

test("every key a row may show is in the catalog", () => {
  const rows = [
    health({ kind: "waiting" }, []),
    judged(status()),
    judged(status({ phase: "starting" })),
    judged(withLane({ health: "blocked" })),
    judged(withLane({ health: "blocked" }, { phase: "starting" })),
  ];
  for (const row of rows) assert.ok(problemsText(row).key in en, problemsText(row).key);
});
