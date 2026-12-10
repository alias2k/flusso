// The flush-latency reading (issue #585): the Prometheus text parser for the one histogram the
// charts use, and its percentiles from the bucket deltas between two polls. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { flushQuantile, parseFlushDurations } from "../src/model/metrics.ts";

const close = (actual, expected) => assert.ok(Math.abs(actual - expected) < 1e-12, `${actual} ≉ ${expected}`);

/// A `/metrics` answer holding the flush histogram of `primary` with these cumulative counts at
/// the bounds 0.01, 0.1, 1 and +Inf, among lines the parser must skip; `_count` is the +Inf
/// bucket unless given.
const exposition = ([a, b, c, inf], sum = 1.5, count = inf) => `# HELP flusso_flush_duration_seconds Flush duration
# TYPE flusso_flush_duration_seconds histogram
flusso_flush_duration_seconds_bucket{sink="primary",le="0.01"} ${a}
flusso_flush_duration_seconds_bucket{sink="primary",le="0.1"} ${b}
flusso_flush_duration_seconds_bucket{sink="primary",le="1"} ${c}
flusso_flush_duration_seconds_bucket{sink="primary",le="+Inf"} ${inf}
flusso_flush_duration_seconds_sum{sink="primary"} ${sum}
flusso_flush_duration_seconds_count{sink="primary"} ${count}
flusso_flush_documents_bucket{sink="primary",work="live",le="1"} 4
flusso_batches_total{sink="primary"} 87
flusso_replication_slot_lag_bytes 3211264
`;

test("the parser reads the flush histogram per sink and nothing else", () => {
  const text =
    exposition([1, 3, 4, 5]) +
    'flusso_flush_duration_seconds_bucket{le="+Inf",sink="audit"} 2\n' +
    'flusso_flush_duration_seconds_count{sink="audit"} 2\n' +
    'flusso_flush_duration_seconds_sum{sink="audit"} 0.25 1702198000000\n';

  const flush = parseFlushDurations(text);

  assert.deepEqual(flush, {
    primary: {
      buckets: [
        [0.01, 1],
        [0.1, 3],
        [1, 4],
        [Infinity, 5],
      ],
      count: 5,
      sum: 1.5,
    },
    audit: { buckets: [[Infinity, 2]], count: 2, sum: 0.25 },
  });
});

test("the parser reads escaped label values and skips a line it can't read", () => {
  const text = [
    'flusso_flush_duration_seconds_count{sink="a \\"quoted\\" one"} 3',
    'flusso_flush_duration_seconds_count{sink="broken} 9',
    "flusso_flush_duration_seconds_count 4",
    'flusso_flush_duration_seconds_count{sink="x"} not-a-number',
  ].join("\n");

  assert.deepEqual(parseFlushDurations(text), { 'a "quoted" one': { buckets: [], count: 3, sum: 0 } });
});

test("a metrics answer without the histogram gives no sink", () => {
  assert.deepEqual(parseFlushDurations('flusso_batches_total{sink="primary"} 1\n'), {});
  assert.deepEqual(parseFlushDurations(""), {});
});

test("a percentile interpolates inside its bucket over the flushes between two polls", () => {
  const earlier = parseFlushDurations(exposition([10, 10, 10, 10])).primary;
  const later = parseFlushDurations(exposition([10, 14, 20, 20])).primary;

  // Ten flushes between the polls: four in (0.01, 0.1], six in (0.1, 1].
  close(flushQuantile(earlier, later, 0.2), 0.01 + 0.09 * (2 / 4));
  close(flushQuantile(earlier, later, 0.5), 0.1 + 0.9 * (1 / 6));
  close(flushQuantile(earlier, later, 0.99), 0.1 + 0.9 * (5.9 / 6));
});

test("a percentile in the first bucket starts from zero, and one in +Inf is the highest finite bound", () => {
  const earlier = parseFlushDurations(exposition([0, 0, 0, 0])).primary;

  assert.equal(flushQuantile(earlier, parseFlushDurations(exposition([4, 4, 4, 4])).primary, 0.5), 0.005);
  assert.equal(flushQuantile(earlier, parseFlushDurations(exposition([0, 0, 0, 3])).primary, 0.99), 1);
});

test("no flush between two polls gives no percentile", () => {
  const same = parseFlushDurations(exposition([1, 2, 3, 4])).primary;

  assert.equal(flushQuantile(same, same, 0.5), null);
});

test("a count that went down, a restart of flusso, gives no percentile", () => {
  const beforeRestart = parseFlushDurations(exposition([50, 80, 90, 100])).primary;
  const afterRestart = parseFlushDurations(exposition([1, 2, 2, 2])).primary;

  assert.equal(flushQuantile(beforeRestart, afterRestart, 0.5), null);
  assert.equal(flushQuantile(beforeRestart, afterRestart, 0.99), null);
});

test("a bucket that went down is a restart even when the new total passes the old", () => {
  const beforeRestart = parseFlushDurations(exposition([5, 5, 5, 5])).primary;
  const afterRestart = parseFlushDurations(exposition([0, 3, 20, 20])).primary;

  assert.equal(flushQuantile(beforeRestart, afterRestart, 0.5), null);
});

test("a count that went down is a restart even when every bucket grew", () => {
  const beforeRestart = parseFlushDurations(exposition([1, 2, 3, 4], 1.5, 4)).primary;
  const afterRestart = parseFlushDurations(exposition([2, 4, 6, 8], 1.5, 3)).primary;

  assert.equal(flushQuantile(beforeRestart, afterRestart, 0.5), null);
});

test("two polls without the same buckets, or a sink missing from one, give no percentile", () => {
  const earlier = parseFlushDurations(exposition([0, 0, 0, 0])).primary;
  const other = parseFlushDurations('flusso_flush_duration_seconds_bucket{sink="primary",le="+Inf"} 5\n').primary;

  assert.equal(flushQuantile(earlier, other, 0.5), null);
  assert.equal(flushQuantile(undefined, earlier, 0.5), null);
});
