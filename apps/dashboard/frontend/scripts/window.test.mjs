// The rolling window (issue #581): bounded, 15 minutes long, broken into series at a restart, and
// the rates read over it. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { breaks, rate, RollingWindow, WINDOW_MS } from "../src/model/window.ts";
import { lsnBytes, parseLsn } from "../src/model/lsn.ts";
import { status } from "./fixtures.mjs";

test("a new pid or an uptime going down breaks the series; an uptime going on does not", () => {
  const before = status({ pid: 10, uptime_seconds: 100 });
  assert.equal(breaks(before, status({ pid: 10, uptime_seconds: 102 }), 2), false);
  assert.equal(breaks(before, status({ pid: 10, uptime_seconds: 100 }), 2), false);
  assert.equal(breaks(before, status({ pid: 11, uptime_seconds: 102 }), 2), true);
  assert.equal(breaks(before, status({ pid: 10, uptime_seconds: 3 }), 2), true);
  assert.equal(breaks(status({ pid: 10, uptime_seconds: 5 }), status({ pid: 10, uptime_seconds: 1 }), 2), true);
});

test("a restart during a gap in the samples breaks the series, also when its uptime passed the last one", () => {
  const before = status({ pid: 1, uptime_seconds: 100 });
  const minutesLater = (uptime) => status({ pid: 1, uptime_seconds: uptime });
  assert.equal(breaks(before, minutesLater(400), 300), false, "ran through the gap");
  assert.equal(breaks(before, minutesLater(392), 300), false, "within the slack");
  assert.equal(breaks(before, minutesLater(240), 300), true, "restarted a minute into it");
  const window = new RollingWindow();
  window.push(0, before);
  window.push(300_000, minutesLater(240));
  assert.deepEqual(
    window.samples().map((s) => s.series),
    [0, 1],
  );
});

test("the window numbers each series and serves the latest one alone", () => {
  const window = new RollingWindow();
  window.push(0, status({ pid: 1, uptime_seconds: 10 }));
  window.push(2000, status({ pid: 1, uptime_seconds: 12 }));
  window.push(4000, status({ pid: 2, uptime_seconds: 1 }));
  window.push(6000, status({ pid: 2, uptime_seconds: 3 }));
  window.push(8000, status({ pid: 2, uptime_seconds: 0 }));
  assert.deepEqual(
    window.samples().map((s) => s.series),
    [0, 0, 1, 1, 2],
  );
  assert.deepEqual(
    window.series().map((s) => s.at),
    [8000],
  );
});

test("samples older than 15 minutes fall out", () => {
  const window = new RollingWindow();
  for (let at = 0; at <= WINDOW_MS + 10_000; at += 10_000) window.push(at, status({ uptime_seconds: at / 1000 }));
  const samples = window.samples();
  assert.equal(samples[0].at, 10_000);
  assert.equal(samples.at(-1).at, WINDOW_MS + 10_000);
  assert.equal(samples.length, WINDOW_MS / 10_000 + 1);
});

test("the ring keeps its capacity, dropping the oldest", () => {
  const window = new RollingWindow(4);
  for (let i = 0; i < 10; i++) window.push(i, status({ uptime_seconds: i }));
  assert.deepEqual(
    window.samples().map((s) => s.at),
    [6, 7, 8, 9],
  );
});

test("a rate is the growth per second between the series' first and last sample", () => {
  const window = new RollingWindow();
  window.push(0, status({ changes_captured: 100 }));
  window.push(2000, status({ changes_captured: 150 }));
  window.push(10_000, status({ changes_captured: 600 }));
  assert.equal(
    rate(window.series(), (s) => s.changes_captured),
    50,
  );
});

test("a rate needs two samples apart in time", () => {
  const window = new RollingWindow();
  assert.equal(
    rate(window.series(), (s) => s.changes_captured),
    null,
  );
  window.push(0, status());
  assert.equal(
    rate(window.series(), (s) => s.changes_captured),
    null,
  );
});

test("a rate after a restart starts from the restart, never across it", () => {
  const window = new RollingWindow();
  window.push(0, status({ pid: 1, uptime_seconds: 500, changes_captured: 9000 }));
  window.push(2000, status({ pid: 2, uptime_seconds: 1, changes_captured: 0 }));
  window.push(6000, status({ pid: 2, uptime_seconds: 5, changes_captured: 40 }));
  assert.equal(
    rate(window.series(), (s) => s.changes_captured),
    10,
  );
});

test("an LSN is its two hex halves, high then low", () => {
  assert.equal(parseLsn("0/16B3748"), 0x16b3748n);
  assert.equal(parseLsn("1/0"), 1n << 32n);
  assert.equal(parseLsn("FFFFFFFF/FFFFFFFF"), (1n << 64n) - 1n);
  for (const bad of ["", "16B3748", "0/", "x/1", "0/123456789", "0/1/2"]) assert.equal(parseLsn(bad), null, bad);
});

test("the difference of two LSNs is in bytes, across the 4 GiB boundary too", () => {
  assert.equal(lsnBytes("0/16B3748", "0/16B3700"), 0x48);
  assert.equal(lsnBytes("1/10", "0/FFFFFFF0"), 0x20);
  assert.equal(lsnBytes("0/10", "0/20"), -16);
  assert.equal(lsnBytes("0/10", "0/10"), 0);
  assert.equal(lsnBytes(null, "0/10"), null);
  assert.equal(lsnBytes("0/10", "not an lsn"), null);
});

test("the time between samples is read off the monotonic clock, never the wall clock", () => {
  const window = new RollingWindow();
  window.push(0, status({ pid: 1, uptime_seconds: 100, changes_captured: 0 }), 1_000);
  window.push(2000, status({ pid: 1, uptime_seconds: 102, changes_captured: 100 }), 3_601_000);
  assert.deepEqual(
    window.samples().map((s) => [s.series, s.wall]),
    [
      [0, 1_000],
      [0, 3_601_000],
    ],
  );
  assert.equal(
    rate(window.series(), (s) => s.changes_captured),
    50,
  );
});

test("dropping the newest sample takes back the series it started", () => {
  const w = new RollingWindow();
  w.push(0, status({ uptime_seconds: 100 }));
  w.push(5_000, status({ uptime_seconds: 1 }));
  assert.equal(w.series()[0].series, 1);
  w.dropNewest();
  assert.equal(w.samples().length, 1);
  w.push(10_000, status({ uptime_seconds: 110 }));
  assert.deepEqual(
    w.series().map((s) => s.at),
    [0, 10_000],
  );
});

test("a counter that went down is a restart, even with the same pid and a grown uptime", () => {
  const before = status({ uptime_seconds: 100, changes_captured: 5000, documents_built: 6000, errors: 2 });
  for (const field of ["changes_captured", "documents_built", "errors"]) {
    const after = { ...before, uptime_seconds: 3700, [field]: 0 };
    assert.equal(breaks(before, after, 2), true, field);
  }
  assert.equal(breaks(before, { ...before, uptime_seconds: 102 }, 2), false);
});
