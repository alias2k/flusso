// Where a chart's axes put their ticks, so no two labels overlap, none is clipped, and none repeats.
//
// - Time (x): the step is the shortest of `TIME_STEPS` that leaves each label its width plus
//   `LABEL_GAP` (in CSS pixels); ticks sit on whole steps of the reader's clock (`offset`, the
//   zone's seconds east of UTC), and a tick whose label would run past either end of the plot is
//   dropped. When that leaves fewer than two labels on a plot wide enough for two, the axis shows
//   its first and last instants instead, each moved inward until its label fits.
// - Values (y): the step is the shortest "nice" one leaving `space` pixels between ticks. A `real`
//   series steps by 1, 2 or 5 times a power of ten; a `whole` one (counts) never below 1, so a label
//   never repeats ("1" twice); a `binary` one (bytes) the same below 1 KiB, then by 1, 2, 5, 10, 20,
//   50, 100, 200 or 500 of the largest binary unit it holds, so each label is a whole number of
//   its unit. A `resolution` floors the step at the smallest difference the labels can show, so
//   `0.1/s` never appears twice.
//
//   timeSplits(0, 900, 320, 52); // [300, 600]: every 5 minutes, both ends' labels would clip
//   valueSplits(0, 2.2, 160, 32, "binary"); // [0, 1, 2]

/// The time axis's steps, in seconds.
export const TIME_STEPS = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400];

/// The space left between two time labels, in CSS pixels.
export const LABEL_GAP = 16;

/// How a value axis steps: any number, whole units, or whole binary units.
export type ValueScale = "real" | "whole" | "binary";

/// The time step for `range` seconds drawn over `width` pixels with labels `labelWidth` wide.
export function timeStep(range: number, width: number, labelWidth: number): number {
  const need = ((labelWidth + LABEL_GAP) * range) / width;
  const step = TIME_STEPS.find((s) => s >= need);
  if (step !== undefined) return step;
  const day = TIME_STEPS[TIME_STEPS.length - 1] ?? 86400;
  return Math.ceil(need / day) * day;
}

/// The time axis's range (seconds since the epoch) for data from `min` to `max`: the data's own,
/// or, while one instant is all there is (the first poll), the `span` seconds ending at it, and with
/// no data yet the `span` ending `now`, where uPlot would pad to years either side or start at 1970.
export function timeRange(min: number | null, max: number | null, span: number, now: number): [number, number] {
  if (min === null || max === null || !Number.isFinite(min) || !Number.isFinite(max)) return [now - span, now];
  return max > min ? [min, max] : [max - span, max];
}

/// The time ticks (seconds since the epoch) between `min` and `max` on a plot `width` pixels wide,
/// on whole steps of the clock `offset` seconds east of UTC.
export function timeSplits(min: number, max: number, width: number, labelWidth: number, offset = 0): number[] {
  if (!(max > min) || !(width > 0)) return [];
  const step = timeStep(max - min, width, labelWidth);
  const pixels = width / (max - min);
  const half = labelWidth / 2;
  const splits: number[] = [];
  for (let at = Math.ceil((min + offset) / step) * step - offset; at <= max; at += step) {
    const x = (at - min) * pixels;
    if (x >= half && x <= width - half) splits.push(at);
  }
  if (splits.length >= 2) return splits;
  const first = Math.ceil(min + half / pixels);
  const last = Math.floor(max - half / pixels);
  return (last - first) * pixels >= labelWidth + LABEL_GAP ? [first, last] : splits;
}

/// The value step for `range` drawn over `length` pixels with at least `space` pixels per step.
export function valueStep(range: number, length: number, space: number, scale: ValueScale, resolution = 0): number {
  const need = length > 0 && range > 0 ? (space * range) / length : 1;
  if (scale === "real") return Math.max(resolution, niceStep(need));
  if (scale === "whole" || need <= 512) return Math.max(1, niceStep(need));
  const unit = 1024 ** Math.floor(Math.log(need) / Math.log(1024));
  const times = BINARY_TIMES.find((m) => m * unit >= need);
  return times === undefined ? unit * 1024 : times * unit;
}

const BINARY_TIMES = [1, 2, 5, 10, 20, 50, 100, 200, 500];

/// The smallest of 1, 2, 5 or 10 times a power of ten at least `need`.
function niceStep(need: number): number {
  const power = 10 ** Math.floor(Math.log10(need));
  const times = [1, 2, 5, 10].find((m) => m * power >= need) ?? 10;
  return times * power;
}

/// The value ticks between `min` and `max` on an axis `length` pixels long; none before the axis
/// has a length. `resolution` is the smallest step a `real` axis's labels tell apart.
export function valueSplits(
  min: number,
  max: number,
  length: number,
  space: number,
  scale: ValueScale,
  resolution = 0,
): number[] {
  if (!(max >= min) || !(length > 0)) return [];
  const step = valueStep(max - min, length, space, scale, resolution);
  const splits: number[] = [];
  const end = max + step * 1e-9;
  for (let i = Math.ceil(min / step - 1e-9); i * step <= end; i++) splits.push(Number((i * step).toPrecision(12)));
  return splits;
}
