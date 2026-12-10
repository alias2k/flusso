// The four charts of an instance page, as columns drawn straight from the rolling window: one
// shared time axis, then one column of values per line, `null` where the line has a gap.
//
// - throughput: changes captured per second, and committed per second per sink;
// - in flight: `changes_in_flight` per sink;
// - slot lag: `slot_lag_bytes`, with the drain ETA (`drainEta`);
// - flush latency: p50 and p99 per sink, from the flush-duration histogram's deltas.
//
// A rate is read between two consecutive samples of one series only, a percentile between two
// consecutive `/metrics` answers of one series, so a restart never gives a negative rate. Between
// two series the axis gets an extra point where every line is `null`, so no line joins two runs of
// flusso.
//
// The axis is in seconds since the epoch for the labels, but spaced by the monotonic clock: each
// point sits as far before the newest one's wall time as its `at` sits before the newest `at`.
//
//   const chart = throughput(window.samples()); // { x, lines: [{ key, sink, values }] }

import { flushQuantile } from "./metrics.ts";
import type { Status } from "./status.ts";
import type { Sample } from "./window.ts";

/// One line: what it shows (`key`, a catalog key) and of which sink (`null`: the deployment).
export interface Line {
  key: string;
  sink: string | null;
  values: (number | null)[];
}

/// A chart's columns: `x` in seconds since the epoch, one value per point in every line.
export interface Chart {
  x: number[];
  lines: Line[];
}

/// The slot lag the drain ETA ignores: the slot's idle floor, as in the
/// `flusso:backlog_drain_eta_seconds` recording rule.
export const DRAIN_FLOOR_BYTES = 4 * 1024 * 1024;

/// How far back the drain rate is fitted, as the recording rule's `deriv(…[2m])`.
export const DRAIN_RATE_RANGE_MS = 2 * 60 * 1000;

/// A sample, or `null` for the gap point between two series.
type Point = Sample | null;

function timeline(samples: readonly Sample[]): { x: number[]; points: Point[] } {
  const last = samples[samples.length - 1];
  const x: number[] = [];
  const points: Point[] = [];
  if (!last) return { x, points };
  const seconds = (at: number) => (last.wall - (last.at - at)) / 1000;
  let previous: Sample | undefined;
  for (const sample of samples) {
    if (previous && previous.series !== sample.series) {
      x.push((seconds(previous.at) + seconds(sample.at)) / 2);
      points.push(null);
    }
    x.push(seconds(sample.at));
    points.push(sample);
    previous = sample;
  }
  return { x, points };
}

/// Every sink named in `samples`, sorted.
function sinksOf(samples: readonly Sample[]): string[] {
  const names = new Set<string>();
  for (const sample of samples) for (const name of Object.keys(sample.status.sinks)) names.add(name);
  return [...names].sort();
}

/// Each point's value of `pick`, from the point and the one before it (`null` after a gap).
function column(points: readonly Point[], pick: (now: Sample, before: Sample | null) => number | null) {
  return points.map((point, i) => (point ? pick(point, points[i - 1] ?? null) : null));
}

/// Per second, how much `pick` grew from `before` to `now`; `null` without both, with no time
/// between them, or when it went down.
function perSecond(now: Sample, before: Sample | null, pick: (status: Status) => number | undefined) {
  if (!before) return null;
  const a = pick(before.status);
  const b = pick(now.status);
  const seconds = (now.at - before.at) / 1000;
  if (a === undefined || b === undefined || seconds <= 0 || b < a) return null;
  return (b - a) / seconds;
}

/// Changes captured per second, then changes committed per second on each sink.
export function throughput(samples: readonly Sample[]): Chart {
  const { x, points } = timeline(samples);
  const lines: Line[] = [
    {
      key: "chart.captured",
      sink: null,
      values: column(points, (now, before) => perSecond(now, before, (s) => s.changes_captured)),
    },
    ...sinksOf(samples).map((sink) => ({
      key: "chart.committed",
      sink,
      values: column(points, (now, before) => perSecond(now, before, (s) => s.sinks[sink]?.changes_committed)),
    })),
  ];
  return { x, lines };
}

/// Changes in flight on each sink.
export function inFlight(samples: readonly Sample[]): Chart {
  const { x, points } = timeline(samples);
  const lines = sinksOf(samples).map((sink) => ({
    key: "chart.inFlightSink",
    sink,
    values: column(points, (now) => now.status.sinks[sink]?.changes_in_flight ?? null),
  }));
  return { x, lines };
}

/// The replication slot's lag in bytes.
export function slotLag(samples: readonly Sample[]): Chart {
  const { x, points } = timeline(samples);
  return {
    x,
    lines: [{ key: "chart.slotLag", sink: null, values: column(points, (now) => now.status.slot_lag_bytes) }],
  };
}

/// The p50 and p99 of each sink's flushes between two `/metrics` answers, in seconds. Its points
/// are the samples carrying an answer that arrived: one slower than the poll lands on some samples
/// only, and a sample without one would leave every pair beside it unread.
export function flushLatency(samples: readonly Sample[]): Chart {
  const answered = samples.filter((sample) => sample.metrics?.kind === "ok");
  const { x, points } = timeline(answered);
  const sinks = new Set<string>();
  for (const sample of answered)
    if (sample.metrics?.kind === "ok") for (const s of Object.keys(sample.metrics.flush)) sinks.add(s);
  const quantile = (sink: string, q: number) => (now: Sample, before: Sample | null) =>
    before?.metrics?.kind === "ok" && now.metrics?.kind === "ok"
      ? flushQuantile(before.metrics.flush[sink], now.metrics.flush[sink], q)
      : null;
  const lines = [...sinks].sort().flatMap((sink) => [
    { key: "chart.p50", sink, values: column(points, quantile(sink, 0.5)) },
    { key: "chart.p99", sink, values: column(points, quantile(sink, 0.99)) },
  ]);
  return { x, lines };
}

/// How many `--chart-*` colours the palette holds.
export const PALETTE_SIZE = 5;

/// The palette colour and dash pattern of the line in colour slot `slot` (0 for `captured`, then
/// one per sink), `dashed` for a second line of the same slot (p99 beside p50). A slot past the
/// palette takes its colours again with a pattern no earlier round uses: solid lines turn dotted,
/// sparser each round, and dashed ones take longer dashes, so no two lines of a chart look alike.
export function lineLook(slot: number, dashed: boolean): { colour: number; dash: number[] | undefined } {
  const round = Math.floor(slot / PALETTE_SIZE);
  const colour = slot % PALETTE_SIZE;
  if (dashed) return { colour, dash: [4 + 4 * round, 4] };
  return { colour, dash: round === 0 ? undefined : [1, 1 + 2 * round] };
}

/// Seconds until the slot lag clears at its current rate, as the `flusso:backlog_drain_eta_seconds`
/// recording rule reads it: the latest lag over its least-squares slope across the last two
/// minutes of `series` (one series). `null` unless the lag is above `DRAIN_FLOOR_BYTES` and
/// shrinking.
export function drainEta(series: readonly Sample[]): number | null {
  const last = series[series.length - 1];
  const lag = last?.status.slot_lag_bytes;
  if (!last || lag === null || lag === undefined || lag <= DRAIN_FLOOR_BYTES) return null;
  const points = series
    .filter((s) => s.at >= last.at - DRAIN_RATE_RANGE_MS && s.status.slot_lag_bytes !== null)
    .map((s) => [s.at / 1000, s.status.slot_lag_bytes ?? 0] as const);
  const slope = leastSquaresSlope(points);
  return slope === null || slope >= 0 ? null : lag / -slope;
}

function leastSquaresSlope(points: readonly (readonly [number, number])[]): number | null {
  if (points.length < 2) return null;
  const meanX = points.reduce((sum, [x]) => sum + x, 0) / points.length;
  const meanY = points.reduce((sum, [, y]) => sum + y, 0) / points.length;
  let covariance = 0;
  let variance = 0;
  for (const [x, y] of points) {
    covariance += (x - meanX) * (y - meanY);
    variance += (x - meanX) ** 2;
  }
  return variance === 0 ? null : covariance / variance;
}
