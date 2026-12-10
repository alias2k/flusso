// The poll loop (issue #581) outlives an answer it can't read: that instance shows the error and
// is polled again as usual. Run with `npm test`, over a stubbed `fetch`, `document` and clock.

import assert from "node:assert/strict";
import { mock, test } from "node:test";

import { SELECTED_EVERY_MS, Monitor } from "../src/monitor.ts";
import { status, without } from "./fixtures.mjs";

/// Let the loop's awaits run, past the fetch and the body read.
const settle = () => new Promise((resolve) => setImmediate(resolve));

test("an answer the dashboard can't read shows as unreadable, and the loop goes on", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const healthy = status();
  const noLanes = without(healthy.sinks.primary, "lanes");
  const answers = [
    { ...healthy, sinks: { primary: { ...noLanes, phase: 7 } } },
    "not json",
    { ...healthy, sinks: { primary: noLanes } },
  ];
  globalThis.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
  globalThis.fetch = mock.fn(async () => {
    const answer = answers.shift();
    return {
      ok: true,
      status: 200,
      json: async () => (typeof answer === "string" ? JSON.parse(answer) : answer),
    };
  });
  t.after(() => {
    delete globalThis.document;
    delete globalThis.fetch;
  });

  const monitor = new Monitor(["a"]);
  monitor.select("a");
  monitor.start();
  await settle();
  assert.deepEqual(monitor.view("a").poll, { kind: "unreadable", field: "sinks.primary.phase", error: null });
  assert.equal(monitor.view("a").health.level, "red");

  t.mock.timers.tick(SELECTED_EVERY_MS);
  await settle();
  assert.equal(monitor.view("a").poll.kind, "unreadable");
  assert.equal(monitor.view("a").poll.field, null);
  assert.match(monitor.view("a").poll.error, /JSON/);

  t.mock.timers.tick(SELECTED_EVERY_MS);
  await settle();
  assert.equal(monitor.view("a").poll.kind, "ok");
  assert.equal(monitor.view("a").health.level, "green");
  assert.equal(globalThis.fetch.mock.callCount(), 3);
  monitor.stop();
});
