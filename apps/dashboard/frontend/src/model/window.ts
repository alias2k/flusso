// The rolling window: the last 15 minutes of one instance's `/status`, in memory only.
//
// Samples sit in a ring of fixed capacity, oldest first, so a long session never grows it. A
// restart of the instance (`breaks`: a new `pid`, or less uptime than the time since the last
// sample allows) starts a new **series**:
// counters begin again from zero, so rates and growth are read within the latest series only,
// and a chart draws a gap between two.
//
// Every time between samples is read off a monotonic clock (`at`), so a jump of the wall clock
// can't fake a restart, a rate or a flat lag; the wall clock (`wall`) is only shown.
//
//   const window = new RollingWindow();
//   window.push(performance.now(), status, Date.now());
//   rate(window.series(), (s) => s.changes_captured); // changes per second, or null

import type { MetricsPoll } from "./metrics.ts";
import type { Status } from "./status.ts";

/// How far back the window reaches.
export const WINDOW_MS = 15 * 60 * 1000;

/// Room for the whole window at the fastest poll (2 s), with slack for the extra polls a click or
/// a returning tab asks for.
export const WINDOW_CAPACITY = 600;

/// One poll's answer, numbered by the series it belongs to: `at` on a monotonic clock (ms), `wall`
/// the wall-clock time it landed (ms since the epoch). `metrics` is the `/metrics` answer asked
/// beside it, absent while none was asked or it hasn't arrived.
export interface Sample {
  at: number;
  wall: number;
  series: number;
  status: Status;
  metrics?: MetricsPoll;
}

/// How far `uptime_seconds` may fall short of the time between two polls before it means a
/// restart: whole seconds on flusso's side, and the polls' own latency (up to their 5 s timeout).
export const UPTIME_SLACK_SECONDS = 10;

/// Whether `next`, polled `elapsedSeconds` after `prev`, comes from another run of flusso: a new
/// `pid`, an uptime that went down, one that didn't grow with the time between them, or a counter
/// that only grows within a run going down. The uptime test catches a restart during a gap in the
/// samples (a hidden tab, an instance that didn't answer), where the new run's uptime can already
/// exceed the last one seen; the counters catch one the monotonic clock slept through (a suspended
/// laptop), when the new run keeps its pid, as pid 1 in a container does.
export function breaks(prev: Status, next: Status, elapsedSeconds: number): boolean {
  return (
    next.pid !== prev.pid ||
    next.uptime_seconds < prev.uptime_seconds ||
    next.uptime_seconds < prev.uptime_seconds + elapsedSeconds - UPTIME_SLACK_SECONDS ||
    next.changes_captured < prev.changes_captured ||
    next.documents_built < prev.documents_built ||
    next.errors < prev.errors
  );
}

/// The bounded ring of samples.
export class RollingWindow {
  private readonly ring: (Sample | undefined)[];
  private readonly span: number;
  private head = 0;
  private size = 0;
  private latestSeries = 0;
  private cached: readonly Sample[] | null = null;

  constructor(capacity = WINDOW_CAPACITY, span = WINDOW_MS) {
    this.ring = new Array<Sample | undefined>(capacity);
    this.span = span;
  }

  /// Add the answer that landed at `at` (ms, monotonic) and `wall` (ms since the epoch; tests that
  /// keep one clock leave it out) with the `/metrics` poll that went with it, drop what fell out
  /// of the window, and return the sample.
  push(at: number, status: Status, wall = at, metrics?: MetricsPoll): Sample {
    const last = this.at(this.size - 1);
    if (last && breaks(last.status, status, (at - last.at) / 1000)) this.latestSeries++;
    const sample: Sample = { at, wall, series: this.latestSeries, status };
    if (metrics) sample.metrics = metrics;
    if (this.size === this.ring.length) this.dropOldest();
    this.ring[(this.head + this.size) % this.ring.length] = sample;
    this.size++;
    while (this.size > 0 && (this.at(0)?.at ?? at) < at - this.span) this.dropOldest();
    this.cached = null;
    return sample;
  }

  /// Put `metrics` on `sample`, the `/metrics` answer that arrived after it landed; nothing once
  /// it left the window.
  attach(sample: Sample, metrics: MetricsPoll): void {
    for (let i = this.size - 1; i >= 0; i--) {
      if (this.at(i) !== sample) continue;
      this.ring[(this.head + i) % this.ring.length] = { ...sample, metrics };
      this.cached = null;
      return;
    }
  }

  /// Take back the newest sample, as if it never landed: the health rules couldn't read it.
  dropNewest(): void {
    if (this.size === 0) return;
    this.ring[(this.head + this.size - 1) % this.ring.length] = undefined;
    this.size--;
    this.latestSeries = this.at(this.size - 1)?.series ?? this.latestSeries;
    this.cached = null;
  }

  /// Every sample in the window, oldest first.
  samples(): readonly Sample[] {
    if (this.cached === null) {
      const out: Sample[] = [];
      for (let i = 0; i < this.size; i++) {
        const sample = this.at(i);
        if (sample) out.push(sample);
      }
      this.cached = out;
    }
    return this.cached;
  }

  /// The samples of the latest series, oldest first.
  series(): readonly Sample[] {
    const all = this.samples();
    const last = all[all.length - 1];
    if (!last) return all;
    let first = all.length - 1;
    while (first > 0 && all[first - 1]?.series === last.series) first--;
    return all.slice(first);
  }

  private at(i: number): Sample | undefined {
    return i < 0 || i >= this.size ? undefined : this.ring[(this.head + i) % this.ring.length];
  }

  private dropOldest(): void {
    this.ring[this.head] = undefined;
    this.head = (this.head + 1) % this.ring.length;
    this.size--;
  }
}

/// How fast `pick` grew per second from the first to the last of `samples` (one series), or `null`
/// with fewer than two samples or no time between them.
export function rate(samples: readonly Sample[], pick: (status: Status) => number): number | null {
  const first = samples[0];
  const last = samples[samples.length - 1];
  if (!first || !last || last.at <= first.at) return null;
  return (pick(last.status) - pick(first.status)) / ((last.at - first.at) / 1000);
}
