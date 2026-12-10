// The poll loop (issue #581) outlives an answer it can't read: that instance shows the error and
// is polled again as usual. Run with `npm test`, over a stubbed `fetch`, `document` and clock.

import assert from "node:assert/strict";
import { mock, test } from "node:test";

import { SELECTED_EVERY_MS, Monitor } from "../src/monitor.ts";
import { status, without } from "./fixtures.mjs";

/// Let the loop's awaits run, past the fetch and the body read.
const settle = () => new Promise((resolve) => setImmediate(resolve));

/// How flusso answers `/metrics` with metrics turned off.
const metricsDisabled = { ok: false, status: 404, json: async () => ({}), text: async () => "" };

const isMetrics = (url) => String(url).endsWith("/metrics");

/// How many `/status` polls the stubbed `fetch` answered.
const statusPolls = () => globalThis.fetch.mock.calls.filter((call) => !isMetrics(call.arguments[0])).length;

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
  globalThis.fetch = mock.fn(async (url) => {
    if (isMetrics(url)) return metricsDisabled;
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
  assert.equal(statusPolls(), 3);
  monitor.stop();
});

/// Stub the page and answer each poll with the next of `answers`.
const serve = (t, answers) => {
  globalThis.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
  globalThis.fetch = mock.fn(async (url) => {
    if (isMetrics(url)) return metricsDisabled;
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
  assert.equal(statusPolls(), 2);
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

/// Stub the page: `/status` answers a healthy instance, `/metrics` answers `metrics(url)`.
const serveWithMetrics = (t, metrics) => {
  globalThis.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
  globalThis.fetch = mock.fn(async (url) =>
    isMetrics(url) ? metrics(url) : { ok: true, status: 200, json: async () => status() },
  );
  t.after(() => {
    delete globalThis.document;
    delete globalThis.fetch;
  });
};

test("only the selected instance's metrics are polled, read into its sample", async (t) => {
  const text = 'flusso_flush_duration_seconds_count{sink="primary"} 7\nflusso_batches_total{sink="primary"} 3\n';
  serveWithMetrics(t, async () => ({ ok: true, status: 200, text: async () => text }));

  const monitor = new Monitor(["a", "b"]);
  monitor.select("a");
  monitor.start();
  await settle();

  const metricsUrls = globalThis.fetch.mock.calls.map((call) => call.arguments[0]).filter(isMetrics);
  assert.deepEqual(metricsUrls, ["/api/instances/a/metrics"]);
  assert.deepEqual(monitor.view("a").window.samples()[0].metrics, {
    kind: "ok",
    flush: { primary: { buckets: [], count: 7, sum: 0 } },
  });
  assert.equal(monitor.view("b").window.samples()[0].metrics, undefined);
  monitor.stop();
});

test("metrics turned off or failing leave the instance healthy and say so on the sample", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const answers = [
    async () => metricsDisabled,
    async () => ({ ok: false, status: 502, json: async () => ({ error: "bad gateway" }) }),
    async () => {
      throw new Error("connection reset");
    },
  ];
  serveWithMetrics(t, () => answers.shift()());

  const monitor = new Monitor(["a"]);
  monitor.select("a");
  monitor.start();
  await settle();
  t.mock.timers.tick(SELECTED_EVERY_MS);
  await settle();
  t.mock.timers.tick(SELECTED_EVERY_MS);
  await settle();

  assert.deepEqual(
    monitor
      .view("a")
      .window.samples()
      .map((s) => s.metrics),
    [
      { kind: "disabled" },
      { kind: "failed", error: "HTTP 502: bad gateway" },
      { kind: "failed", error: "connection reset" },
    ],
  );
  assert.equal(monitor.view("a").poll.kind, "ok");
  assert.equal(monitor.view("a").health.level, "green");
  monitor.stop();
});

/// A request that never answers: it ends only when its signal aborts, as `fetch` does.
const hung = (signal) =>
  new Promise((_, reject) => signal.addEventListener("abort", () => reject(new Error("aborted"))));

const metricsCalls = () => globalThis.fetch.mock.calls.filter((call) => isMetrics(call.arguments[0]));

test("a hung /metrics holds back neither the status, the next poll nor a stop", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  globalThis.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
  globalThis.fetch = mock.fn(async (url, { signal }) =>
    isMetrics(url) ? hung(signal) : { ok: true, status: 200, json: async () => status() },
  );
  t.after(() => {
    delete globalThis.document;
    delete globalThis.fetch;
  });

  const monitor = new Monitor(["a"]);
  monitor.select("a");
  monitor.start();
  await settle();
  assert.equal(monitor.view("a").poll.kind, "ok");
  assert.equal(monitor.view("a").window.samples().length, 1);

  t.mock.timers.tick(SELECTED_EVERY_MS - 1);
  await settle();
  assert.equal(statusPolls(), 1);
  t.mock.timers.tick(1);
  await settle();
  assert.equal(statusPolls(), 2);
  assert.equal(monitor.view("a").window.samples().length, 2);
  assert.equal(metricsCalls().length, 1, "no second /metrics while the first is out");

  const metricsSignal = metricsCalls()[0].arguments[1].signal;
  assert.equal(metricsSignal.aborted, false);
  monitor.stop();
  assert.equal(metricsSignal.aborted, true);
});

test("a stop aborts both requests in flight", async (t) => {
  globalThis.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
  globalThis.fetch = mock.fn(async (_url, { signal }) => hung(signal));
  t.after(() => {
    delete globalThis.document;
    delete globalThis.fetch;
  });

  const monitor = new Monitor(["a"]);
  monitor.select("a");
  monitor.start();
  await settle();
  const signals = globalThis.fetch.mock.calls.map((call) => call.arguments[1].signal);
  assert.equal(signals.length, 2);
  monitor.stop();
  assert.deepEqual(
    signals.map((s) => s.aborted),
    [true, true],
  );
});

test("a /metrics answer arriving after its status is put on that poll's sample", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let answer;
  const text = 'flusso_flush_duration_seconds_count{sink="primary"} 7\n';
  serveWithMetrics(
    t,
    () =>
      new Promise((resolve) => {
        answer = () => resolve({ ok: true, status: 200, text: async () => text });
      }),
  );

  const monitor = new Monitor(["a"]);
  monitor.select("a");
  monitor.start();
  await settle();
  const before = monitor.view("a");
  const samplesBefore = before.window.samples();
  assert.equal(samplesBefore[0].metrics, undefined);

  answer();
  await settle();
  const after = monitor.view("a");
  const metrics = { kind: "ok", flush: { primary: { buckets: [], count: 7, sum: 0 } } };
  assert.notEqual(after, before, "a new view, so the page renders again");
  assert.notEqual(after.window.samples(), samplesBefore, "a new samples list, so the charts read again");
  assert.deepEqual(after.window.samples()[0].metrics, metrics);
  assert.deepEqual(after.metrics, metrics);
  monitor.stop();
});

test("the latest /metrics answer is kept while /status keeps failing", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  globalThis.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
  globalThis.fetch = mock.fn(async (url) =>
    isMetrics(url) ? metricsDisabled : { ok: false, status: 502, json: async () => ({ error: "bad gateway" }) },
  );
  t.after(() => {
    delete globalThis.document;
    delete globalThis.fetch;
  });

  const monitor = new Monitor(["a"]);
  monitor.select("a");
  monitor.start();
  await settle();
  t.mock.timers.tick(SELECTED_EVERY_MS);
  await settle();

  assert.equal(monitor.view("a").poll.kind, "down");
  assert.equal(monitor.view("a").window.samples().length, 0);
  assert.deepEqual(monitor.view("a").metrics, { kind: "disabled" });
  monitor.stop();
});
