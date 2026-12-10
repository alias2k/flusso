// The chart columns (issue #585): rates and percentiles between consecutive samples of one series,
// a gap at a restart, and the drain ETA as the recording rule reads it. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  DRAIN_FLOOR_BYTES,
  drainEta,
  flushLatency,
  inFlight,
  slotLag,
  throughput,
  lineLook,
} from "../src/model/charts.ts";
import { parseFlushDurations } from "../src/model/metrics.ts";
import { RollingWindow } from "../src/model/window.ts";
import { status } from "./fixtures.mjs";

const MiB = 1024 * 1024;

/// A status of run `pid`, `uptime` seconds in, having captured and committed `changes`.
const run = (pid, uptime, changes, patch = {}) => {
  const base = status({ pid, uptime_seconds: uptime, changes_captured: changes });
  return { ...base, sinks: { primary: { ...base.sinks.primary, changes_committed: changes } }, ...patch };
};

const flushText = (count) =>
  `flusso_flush_duration_seconds_bucket{sink="primary",le="0.1"} ${count}\n` +
  `flusso_flush_duration_seconds_bucket{sink="primary",le="+Inf"} ${count}\n` +
  `flusso_flush_duration_seconds_count{sink="primary"} ${count}\n`;
const metrics = (count) => ({ kind: "ok", flush: parseFlushDurations(flushText(count)) });

/// `values` to six decimals, so float noise doesn't fail a comparison.
const rounded = (values) => values.map((v) => (v === null ? null : Math.round(v * 1e6) / 1e6));

test("throughput is the growth per second between consecutive samples", () => {
  const window = new RollingWindow();
  window.push(0, run(1, 100, 1000), 1_700_000_000_000);
  window.push(2000, run(1, 102, 1100), 1_700_000_002_000);
  window.push(4000, run(1, 104, 1500), 1_700_000_004_000);

  const chart = throughput(window.samples());

  assert.deepEqual(chart.x, [1_700_000_000, 1_700_000_002, 1_700_000_004]);
  assert.deepEqual(
    chart.lines.map((line) => [line.key, line.sink, line.values]),
    [
      ["chart.captured", null, [null, 50, 200]],
      ["chart.committed", "primary", [null, 50, 200]],
    ],
  );
});

test("the axis is spaced by the monotonic clock, not by a wall clock that jumped", () => {
  const window = new RollingWindow();
  window.push(0, run(1, 100, 0), 1_700_000_000_000);
  window.push(2000, run(1, 102, 0), 1_600_000_000_000);

  assert.deepEqual(slotLag(window.samples()).x, [1_599_999_998, 1_600_000_000]);
});

test("a restart puts a gap between the two series and draws no negative rate", () => {
  const window = new RollingWindow();
  window.push(0, run(1, 100, 5000));
  window.push(2000, run(1, 102, 5200));
  window.push(4000, run(2, 1, 10));
  window.push(6000, run(2, 3, 110));

  const chart = throughput(window.samples());
  const lag = slotLag(window.samples());
  const flight = inFlight(window.samples());

  assert.deepEqual(chart.x, [0, 2, 3, 4, 6]);
  assert.deepEqual(chart.lines[0].values, [null, 100, null, null, 50]);
  assert.deepEqual(chart.lines[1].values, [null, 100, null, null, 50]);
  assert.deepEqual(lag.lines[0].values, [3211264, 3211264, null, 3211264, 3211264]);
  assert.deepEqual(flight.lines[0].values, [0, 0, null, 0, 0]);
});

test("a counter that went down within a series draws a gap, never a negative rate", () => {
  const window = new RollingWindow();
  const committed = (n) => {
    const s = run(1, 100, 1000);
    return { ...s, sinks: { primary: { ...s.sinks.primary, changes_committed: n } } };
  };
  window.push(0, committed(900));
  window.push(2000, committed(800));

  assert.deepEqual(throughput(window.samples()).lines[1].values, [null, null]);
});

test("flush latency is read between two answers that arrived, skipping polls without one", () => {
  const window = new RollingWindow();
  window.push(0, run(1, 100, 0), 0);
  window.push(2000, run(1, 102, 0), 2000, metrics(10));
  window.push(4000, run(1, 104, 0), 4000, metrics(14));
  window.push(6000, run(1, 106, 0), 6000, { kind: "disabled" });
  window.push(8000, run(1, 108, 0), 8000, metrics(20));

  const chart = flushLatency(window.samples());

  assert.deepEqual(chart.x, [2, 4, 8]);
  assert.deepEqual(
    chart.lines.map((line) => [line.key, line.sink, rounded(line.values)]),
    [
      ["chart.p50", "primary", [null, 0.05, 0.05]],
      ["chart.p99", "primary", [null, 0.099, 0.099]],
    ],
  );
});

test("a /metrics slower than the poll, answering every other sample, still draws a line", () => {
  const window = new RollingWindow();
  for (let i = 0; i < 6; i++)
    window.push(i * 2000, run(1, 100 + i * 2, 0), i * 2000, i % 2 ? undefined : metrics(i * 4));

  const values = rounded(flushLatency(window.samples()).lines[0].values);

  assert.deepEqual(values, [null, 0.05, 0.05]);
});

test("no flush latency is read across a restart between two answers", () => {
  const window = new RollingWindow();
  window.push(0, run(1, 100, 0), 0, metrics(4));
  window.push(2000, run(2, 1, 0), 2000);
  window.push(4000, run(2, 3, 0), 4000, metrics(500));
  window.push(6000, run(2, 5, 0), 6000, metrics(504));

  const values = rounded(flushLatency(window.samples()).lines[0].values);

  assert.deepEqual(values, [null, null, null, 0.05]);
});

test("the flush counters starting over at a restart draw a gap in the latency", () => {
  const window = new RollingWindow();
  window.push(0, run(1, 100, 0), 0, metrics(500));
  window.push(2000, run(2, 1, 0), 2000, metrics(4));
  window.push(4000, run(2, 3, 0), 4000, metrics(8));

  const chart = flushLatency(window.samples());

  assert.deepEqual(chart.lines[0].values, [null, null, null, 0.05]);
});

/// The latest series of a window whose lag was `lags[i]` at `i × 15 s`.
const lagSeries = (lags) => {
  const window = new RollingWindow();
  lags.forEach((lag, i) => window.push(i * 15_000, run(1, 100 + i * 15, 0, { slot_lag_bytes: lag })));
  return window.series();
};

test("the drain ETA is the lag over its shrinking rate across the last two minutes", () => {
  // From 100 MiB, 1 MiB less every 15 s: 1/15 MiB a second, 90 MiB left after 10 steps.
  const lags = Array.from({ length: 11 }, (_, i) => (100 - i) * MiB);

  const eta = drainEta(lagSeries(lags));

  assert.ok(Math.abs(eta - 90 * 15) < 1e-6, `${eta}`);
});

test("the drain ETA is absent while the lag is flat, growing, or not above 4 MiB", () => {
  assert.equal(drainEta(lagSeries([50 * MiB, 50 * MiB, 50 * MiB])), null);
  assert.equal(drainEta(lagSeries([50 * MiB, 51 * MiB, 52 * MiB])), null);
  assert.equal(drainEta(lagSeries([6 * MiB, 5 * MiB, DRAIN_FLOOR_BYTES])), null);
  assert.equal(drainEta(lagSeries([50 * MiB])), null);
  assert.equal(drainEta(lagSeries([50 * MiB, 40 * MiB, null])), null);
  assert.equal(drainEta([]), null);
});

test("the drain ETA fits only the last two minutes, so an old rise doesn't hide a drain", () => {
  // Rising for five minutes, then falling 1 MiB every 15 s for the last two.
  const rising = Array.from({ length: 20 }, (_, i) => (40 + i * 4) * MiB);
  const falling = Array.from({ length: 9 }, (_, i) => (116 - i) * MiB);

  const eta = drainEta(lagSeries([...rising, ...falling]));

  assert.ok(eta !== null && Math.abs(eta - 108 * 15) < 1e-6, `${eta}`);
});

test("every sink's line looks unlike every other, past the palette too", () => {
  const looks = [];
  for (let slot = 0; slot < 21; slot++) for (const dashed of [false, true]) looks.push(lineLook(slot, dashed));
  const seen = new Set(looks.map((look) => JSON.stringify(look)));
  assert.equal(seen.size, looks.length);
  assert.deepEqual(lineLook(0, false), { colour: 0, dash: undefined });
  assert.deepEqual(lineLook(5, false).colour, 0);
});
