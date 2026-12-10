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

/// Stub the page and answer each poll with the next of `answers`.
const serve = (t, answers) => {
  globalThis.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
  globalThis.fetch = mock.fn(async () => {
    const answer = answers.shift();
    return { ok: true, status: 200, json: async () => answer };
  });
  t.after(() => {
    delete globalThis.document;
    delete globalThis.fetch;
  });
};

test("a poll the health rules throw on shows as unreadable, and the loop goes on", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let reads = 0;
  const throwing = status();
  Object.defineProperty(throwing, "visibility_wait_seconds", {
    enumerable: true,
    get() {
      reads++;
      if (reads > 1) throw new Error("the health rules broke");
      return null;
    },
  });
  serve(t, [throwing, status({ uptime_seconds: 414 })]);

  const monitor = new Monitor(["a"]);
  monitor.select("a");
  monitor.start();
  await settle();
  assert.deepEqual(monitor.view("a").poll, { kind: "unreadable", field: null, error: "the health rules broke" });
  assert.equal(monitor.view("a").health.level, "red");

  t.mock.timers.tick(SELECTED_EVERY_MS);
  await settle();
  assert.equal(monitor.view("a").poll.kind, "ok");
  assert.equal(monitor.view("a").health.level, "green");
  assert.equal(globalThis.fetch.mock.callCount(), 2);
  monitor.stop();
});

test("a jump of the wall clock between two polls doesn't read as a restart", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_800_000_000_000 });
  serve(t, [status({ uptime_seconds: 412 }), status({ uptime_seconds: 414 })]);

  const monitor = new Monitor(["a"]);
  monitor.select("a");
  monitor.start();
  await settle();
  t.mock.timers.setTime(Date.now() + 3_600_000);
  t.mock.timers.tick(SELECTED_EVERY_MS);
  await settle();

  const samples = monitor.view("a").window.samples();
  assert.deepEqual(
    samples.map((s) => s.series),
    [0, 0],
  );
  assert.equal(samples[1].wall - samples[0].wall, 3_600_000 + SELECTED_EVERY_MS);
  monitor.stop();
});

test("a sample the health rules throw on is dropped, so the polls after it are judged", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let reads = 0;
  const throwing = status();
  Object.defineProperty(throwing, "errors", {
    enumerable: true,
    get() {
      reads++;
      if (reads > 1) throw new Error("the health rules broke");
      return 0;
    },
  });
  serve(t, [throwing, status({ uptime_seconds: 414 })]);

  const monitor = new Monitor(["a"]);
  monitor.select("a");
  monitor.start();
  await settle();
  assert.equal(monitor.view("a").poll.kind, "unreadable");
  assert.equal(monitor.view("a").window.samples().length, 0);

  t.mock.timers.tick(SELECTED_EVERY_MS);
  await settle();
  assert.equal(monitor.view("a").poll.kind, "ok");
  assert.equal(monitor.view("a").health.level, "green");
  assert.equal(monitor.view("a").window.samples().length, 1);
  monitor.stop();
});
