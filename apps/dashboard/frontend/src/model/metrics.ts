// What the charts read from flusso's `/metrics`: the flush-duration histogram per sink, and the
// percentiles of the flushes between two polls. The metric names are owned by the manual's
// metrics reference (`docs/src/reference/metrics.md`).
//
// The parser reads only `flusso_flush_duration_seconds_bucket`, `_sum` and `_count`, and skips
// every other line, so the raw text is never kept. A percentile is read from the bucket deltas
// between two polls, interpolated inside its bucket as Prometheus's `histogram_quantile` does; a
// count that went down (a restart) or no flush in between gives no percentile.
//
//   const flush = parseFlushDurations(text);
//   flushQuantile(earlier.primary, later.primary, 0.99); // seconds, or null

/// One sink's flush-duration histogram: cumulative counts per upper bound (`le`, seconds;
/// `Infinity` for `+Inf`), in ascending order, plus the total count and sum.
export interface Histogram {
  buckets: [number, number][];
  count: number;
  sum: number;
}

/// The flush-duration histograms of one `/metrics` answer, by sink.
export type FlushDurations = Record<string, Histogram>;

/// What the selected instance's `/metrics` gave on one poll: the histograms, `disabled` (flusso
/// answered `404`), or why it couldn't be read (`null`: no answer in time).
export type MetricsPoll =
  { kind: "ok"; flush: FlushDurations } | { kind: "disabled" } | { kind: "failed"; error: string | null };

const NAME = "flusso_flush_duration_seconds";

/// The flush-duration histograms in a Prometheus text exposition, by sink. A line of another
/// metric, or one this parser can't read, is skipped.
export function parseFlushDurations(text: string): FlushDurations {
  const out: FlushDurations = {};
  for (const line of text.split("\n")) {
    if (!line.startsWith(NAME)) continue;
    const sample = parseLine(line);
    if (!sample) continue;
    const sink = sample.labels.get("sink");
    if (sink === undefined) continue;
    const histogram = (out[sink] ??= { buckets: [], count: 0, sum: 0 });
    if (sample.suffix === "_count") histogram.count = sample.value;
    else if (sample.suffix === "_sum") histogram.sum = sample.value;
    else if (sample.suffix === "_bucket") {
      const le = sample.labels.get("le");
      const bound = le === undefined ? NaN : parseValue(le);
      if (!Number.isNaN(bound)) histogram.buckets.push([bound, sample.value]);
    }
  }
  for (const histogram of Object.values(out)) histogram.buckets.sort((a, b) => a[0] - b[0]);
  return out;
}

interface Line {
  suffix: string;
  labels: Map<string, string>;
  value: number;
}

function parseLine(line: string): Line | null {
  const match = /^flusso_flush_duration_seconds(_bucket|_sum|_count)(?:\{(.*)\})?\s+(\S+)/.exec(line);
  if (!match) return null;
  const [, suffix = "", body = "", raw = ""] = match;
  const labels = parseLabels(body);
  const value = parseValue(raw);
  if (!labels || Number.isNaN(value)) return null;
  return { suffix, labels, value };
}

/// `a="x",b="y\"z"` → its pairs, with `\\`, `\"` and `\n` unescaped; `null` when malformed.
function parseLabels(body: string): Map<string, string> | null {
  const labels = new Map<string, string>();
  const pair = /\s*([a-zA-Z_][a-zA-Z0-9_]*)\s*=\s*"((?:[^"\\]|\\.)*)"\s*(?:,|$)/y;
  while (pair.lastIndex < body.length) {
    const start = pair.lastIndex;
    const match = pair.exec(body);
    if (!match || pair.lastIndex === start) return body.slice(start).trim() === "" ? labels : null;
    const [, name = "", value = ""] = match;
    labels.set(
      name,
      value.replace(/\\(.)/g, (_, c: string) => (c === "n" ? "\n" : c)),
    );
  }
  return labels;
}

function parseValue(raw: string): number {
  if (raw === "+Inf") return Infinity;
  if (raw === "-Inf") return -Infinity;
  return Number(raw);
}

/// The `q` quantile (0–1) of the flushes `later` counted past `earlier`, in seconds: linear inside
/// the bucket the rank falls in, from 0 for the first; the highest finite bound when it falls in
/// `+Inf`. `null` with no flush in between, when a count went down (flusso restarted), or when the
/// two don't share their buckets.
export function flushQuantile(earlier: Histogram | undefined, later: Histogram | undefined, q: number): number | null {
  if (!earlier || !later) return null;
  if (earlier.buckets.length !== later.buckets.length) return null;
  const deltas: [number, number][] = [];
  for (const [i, [bound, count]] of later.buckets.entries()) {
    const before = earlier.buckets[i];
    if (before?.[0] !== bound || count < before[1]) return null;
    deltas.push([bound, count - before[1]]);
  }
  const total = deltas[deltas.length - 1]?.[1] ?? 0;
  if (total <= 0 || later.count < earlier.count) return null;
  const rank = q * total;
  let lowerBound = 0;
  let lowerCount = 0;
  for (const [bound, count] of deltas) {
    if (count >= rank) {
      if (bound === Infinity) return lowerBound;
      if (count === lowerCount) return bound;
      return lowerBound + ((bound - lowerBound) * (rank - lowerCount)) / (count - lowerCount);
    }
    lowerBound = bound;
    lowerCount = count;
  }
  return null;
}
