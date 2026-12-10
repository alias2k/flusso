// The chart axes' ticks (issue #590): time labels never overlap or clip, however narrow the chart,
// and a whole or binary series never repeats a label. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { formatBytes } from "../src/format.ts";
import { LABEL_GAP, TIME_STEPS, timeRange, timeSplits, timeStep, valueSplits } from "../src/model/ticks.ts";

const t = (key, vars) =>
  `${vars.n} ${{ "unit.bytes": "B", "unit.kibibytes": "KiB", "unit.mebibytes": "MiB" }[key] ?? key}`;
const count = new Intl.NumberFormat("en", { maximumFractionDigits: 1 });

const WIDTHS = [60, 90, 120, 160, 200, 240, 320, 480, 640, 960, 1400];
const RANGES = [4, 30, 60, 125, 300, 600, 900, 3600];
const LABELS = [40, 52, 64, 90];

test("time labels never overlap and none runs past the plot, at any width", () => {
  for (const width of WIDTHS) {
    for (const range of RANGES) {
      for (const label of LABELS) {
        const min = 1_765_000_000 + 7;
        const splits = timeSplits(min, min + range, width, label, 3600);
        const xs = splits.map((at) => ((at - min) * width) / range);
        for (let i = 1; i < xs.length; i++) {
          assert.ok(xs[i] - xs[i - 1] >= label + LABEL_GAP - 1e-9, JSON.stringify({ width, range, label, xs }));
        }
        for (const x of xs) assert.ok(x >= label / 2 && x <= width - label / 2, JSON.stringify({ width, x }));
      }
    }
  }
});

test("the time step is the shortest that fits, and ticks sit on the reader's clock", () => {
  assert.equal(timeStep(900, 1400, 52), 60);
  assert.equal(timeStep(900, 320, 52), 300);
  for (const width of WIDTHS) {
    const step = timeStep(900, width, 52);
    const shorter = TIME_STEPS[TIME_STEPS.indexOf(step) - 1];
    if (shorter !== undefined) assert.ok((shorter * width) / 900 < 52 + LABEL_GAP, `${width}: ${shorter} fits`);
  }
  // Half an hour east of UTC: a 15-minute step lands on :00, :15, :30, :45 of local time.
  const offset = 5.5 * 3600;
  for (const at of timeSplits(0, 7200, 400, 52, offset)) assert.equal((at + offset) % timeStep(7200, 400, 52), 0);
});

test("a plot wide enough for two time labels shows two, its first and last instants moved inward", () => {
  for (const width of [120, 136, 150, 200]) {
    for (const min of [1_765_000_000, 1_765_000_007, 1_765_000_123]) {
      const splits = timeSplits(min, min + 900, width, 52, 3600);
      assert.equal(splits.length, 2, JSON.stringify({ width, min, splits }));
    }
  }
  const min = 1_765_000_007;
  assert.deepEqual(timeSplits(min, min + 900, 120, 52), [min + 195, min + 705]);
  assert.equal(timeSplits(min, min + 900, 110, 52).length <= 1, true);
});

test("one sample spans the chart's window ending at it, and none the window ending now", () => {
  const at = 1_765_000_000;
  assert.deepEqual(timeRange(at, at, 900, at + 2), [at - 900, at]);
  assert.deepEqual(timeRange(at - 4, at, 900, at + 2), [at - 4, at]);
  assert.deepEqual(timeRange(null, null, 900, at), [at - 900, at]);
  assert.deepEqual(timeRange(Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, 900, at), [at - 900, at]);
  const [min, max] = timeRange(at, at, 900, at + 2);
  const splits = timeSplits(min, max, 320, 52);
  assert.ok(splits.length >= 2 && splits.every((s) => s >= at - 900 && s <= at), JSON.stringify(splits));
});

test("an empty or one-instant axis has no time ticks", () => {
  assert.deepEqual(timeSplits(10, 10, 300, 52), []);
  assert.deepEqual(timeSplits(10, 20, 0, 52), []);
});

test("a whole series ticks at whole units only, so no count label repeats", () => {
  for (const max of [0.4, 1, 1.1, 2.2, 3.3, 7.7, 11, 57, 1100, 123456]) {
    for (const length of [60, 120, 160, 400]) {
      const splits = valueSplits(0, max, length, 32, "whole");
      assert.ok(splits.every(Number.isInteger), JSON.stringify({ max, splits }));
      const labels = splits.map((v) => count.format(v));
      assert.equal(new Set(labels).size, labels.length, JSON.stringify({ max, labels }));
    }
  }
  assert.deepEqual(valueSplits(0, 1.1, 160, 32, "whole"), [0, 1]);
});

test("a byte series ticks at whole bytes, then whole binary units, so no label repeats", () => {
  for (const max of [1.1, 2.2, 7, 600, 1100, 5000, 70_000, 3.3 * 1024 ** 2, 9e9]) {
    for (const length of [60, 120, 160, 400]) {
      const splits = valueSplits(0, max, length, 32, "binary");
      assert.ok(splits.every(Number.isInteger), JSON.stringify({ max, splits }));
      const labels = splits.map((v) => formatBytes(v, "en", t));
      assert.equal(new Set(labels).size, labels.length, JSON.stringify({ max, labels }));
    }
  }
  assert.deepEqual(valueSplits(0, 2.2, 160, 32, "binary"), [0, 1, 2]);
  assert.deepEqual(valueSplits(0, 5000, 160, 32, "binary"), [0, 1024, 2048, 3072, 4096]);
});

test("value ticks leave their space between them, and a real series steps below one", () => {
  for (const scale of ["real", "whole", "binary"]) {
    for (const max of [0.05, 1, 3.3, 900, 70_000]) {
      for (const length of [60, 160, 400]) {
        const splits = valueSplits(0, max, length, 32, scale);
        for (let i = 1; i < splits.length; i++) {
          assert.ok(((splits[i] - splits[i - 1]) * length) / max >= 32 - 1e-9, JSON.stringify({ scale, max, splits }));
        }
        assert.ok(splits.at(-1) <= max + 1e-9);
      }
    }
  }
  assert.deepEqual(valueSplits(0, 0.3, 160, 32, "real"), [0, 0.1, 0.2, 0.3]);
});

test("a real series steps no finer than its labels show, so no rate label repeats", () => {
  const rate = (v) => `${count.format(v)}/s`;
  for (const max of [0.02, 0.11, 0.3, 0.9, 1.7, 12, 940]) {
    for (const length of [60, 130, 160, 400]) {
      const labels = valueSplits(0, max, length, 32, "real", 0.1).map(rate);
      assert.equal(new Set(labels).size, labels.length, JSON.stringify({ max, length, labels }));
    }
  }
  assert.deepEqual(valueSplits(0, 0.11, 130, 32, "real", 0.1), [0, 0.1]);
});

test("an axis with no length yet has no value ticks", () => {
  for (const scale of ["real", "whole", "binary"]) {
    assert.deepEqual(valueSplits(0, 5e7, 0, 32, scale), []);
    assert.deepEqual(valueSplits(0, 5e7, Number.NaN, 32, scale), []);
  }
});
