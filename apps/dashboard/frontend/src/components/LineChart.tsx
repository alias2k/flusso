import { useEffect, useMemo, useRef, useSyncExternalStore } from "react";
import uPlot from "uplot";
import "uplot/dist/uPlot.min.css";
import { useT } from "../i18n";
import { type Chart, PALETTE_SIZE } from "../model/charts";
import { labelPlotArea } from "../model/plot";
import { timeRange, timeSplits, valueSplits, type ValueScale } from "../model/ticks";
import { WINDOW_MS } from "../model/window";

/// The plot's height, in rem, so it scales with the page's font size.
const HEIGHT_REM = 10;

/// The axis labels' font size, in rem.
const AXIS_FONT_REM = 0.75;

/// The space between an axis's labels and the plot, and around a value label, in rem.
const AXIS_GAP_REM = 0.5;

/// The least space between two value ticks, in rem.
const VALUE_SPACE_REM = 2;

/// How one chart shows its lines: each line's label, palette colour and dash pattern (`lineLook`),
/// how a value of its axis reads, and how that axis steps (`model/ticks.ts`).
export interface LineStyle {
  labels: string[];
  colours: number[];
  dashes: (number[] | undefined)[];
  format: (value: number) => string;
  scale: ValueScale;
  /// The smallest step a `real` axis takes: the smallest difference `format` shows.
  resolution: number;
}

/// A uPlot line chart of `chart`, sized to its container's width, in the page's theme. The plot is
/// built again only when its lines, their style or the theme change; a new poll only hands it the
/// new columns. Time is labelled `HH:mm:ss` in the reader's language, its ticks spaced by that
/// label's width, so no two labels overlap and none is clipped.
export function LineChart({ chart, style, label }: { chart: Chart; style: LineStyle; label: string }) {
  const { t, lang } = useT();
  const palette = usePalette();
  const host = useRef<HTMLDivElement>(null);
  const plot = useRef<uPlot | null>(null);
  const data = useMemo(() => [chart.x, ...chart.lines.map((line) => line.values)] as uPlot.AlignedData, [chart]);
  const latest = useRef(data);

  const options = useMemo(() => {
    const instant = new Intl.DateTimeFormat(lang, {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
      hourCycle: "h23",
    });
    const font = `${remToPixels(AXIS_FONT_REM)}px ${getComputedStyle(document.body).fontFamily}`;
    const gap = remToPixels(AXIS_GAP_REM);
    const timeWidth = Math.max(...WIDEST_INSTANTS.map((at) => textWidth(instant.format(at), font)));
    const axis = {
      font,
      gap,
      stroke: palette.muted,
      grid: { stroke: palette.border, width: 1 },
      ticks: { show: false },
    };
    const opts: Omit<uPlot.Options, "width" | "height"> = {
      series: [
        { label: t("charts.time"), value: (_, v) => (v === null ? "–" : instant.format(v * 1000)) },
        ...style.labels.map((label, i) => ({
          label,
          stroke: palette.lines[style.colours[i] ?? 0],
          width: 1.5,
          dash: style.dashes[i],
          value: (_: uPlot, v: number | null) => (v === null ? "–" : style.format(v)),
        })),
      ],
      scales: {
        x: { range: (_, min, max) => timeRange(min, max, WINDOW_MS / 1000, Date.now() / 1000) },
        y: { range: (_, __, max) => [0, max > 0 ? max * 1.1 : 1] },
      },
      axes: [
        {
          ...axis,
          splits: (self, _, min, max) => timeSplits(min, max, plotSize(self).width, timeWidth, zoneOffset(min)),
          values: (_, splits) => splits.map((s) => instant.format(s * 1000)),
        },
        {
          ...axis,
          size: (_, values) => Math.ceil(Math.max(0, ...(values ?? []).map((v) => textWidth(v, font)))) + 2 * gap,
          splits: (self, _, min, max) =>
            valueSplits(min, max, plotSize(self).height, remToPixels(VALUE_SPACE_REM), style.scale, style.resolution),
          values: (_, splits) => splits.map((s) => style.format(s)),
        },
      ],
      cursor: { drag: { x: false, y: false } },
    };
    return opts;
  }, [style, t, lang, palette]);

  // Before the build below, so a plot built on this render starts from these columns.
  useEffect(() => {
    latest.current = data;
    if (plot.current) showData(plot.current, data);
  }, [data]);

  useEffect(() => {
    const element = host.current;
    if (!element) return;
    const size = () => ({ width: element.clientWidth, height: remToPixels(HEIGHT_REM) });
    const built = new uPlot({ ...options, ...size() }, [], element);
    showData(built, latest.current);
    plot.current = built;
    const observer = new ResizeObserver(() => built.setSize(size()));
    observer.observe(element);
    return () => {
      observer.disconnect();
      built.destroy();
      plot.current = null;
    };
  }, [options]);

  useEffect(() => {
    if (plot.current) labelPlotArea(plot.current.root, label);
  }, [label, options]);

  return <div ref={host} className="w-full min-w-0" />;
}

/// Hands `plot` its columns, the time axis spanning them (`timeRange`): uPlot's own pads one
/// instant to a day, labelling the first poll with one clock time on dates far apart.
function showData(plot: uPlot, data: uPlot.AlignedData) {
  plot.setData(data);
  const xs = data[0];
  const [min, max] = timeRange(xs[0] ?? null, xs[xs.length - 1] ?? null, WINDOW_MS / 1000, Date.now() / 1000);
  plot.setScale("x", { min, max });
}

/// Instants whose labels are as wide as any, in most fonts: every digit place at its widest.
const WIDEST_INSTANTS = [
  new Date(2000, 0, 1, 20, 58, 58),
  new Date(2000, 0, 1, 0, 0, 0),
  new Date(2000, 0, 1, 8, 48, 48),
];

/// The plot area's size in CSS pixels.
function plotSize(self: uPlot): { width: number; height: number } {
  return { width: self.bbox.width / uPlot.pxRatio, height: self.bbox.height / uPlot.pxRatio };
}

/// The reader's zone, in seconds east of UTC, at `at` (seconds since the epoch).
function zoneOffset(at: number): number {
  return -new Date(at * 1000).getTimezoneOffset() * 60;
}

let measure: CanvasRenderingContext2D | null = null;

/// The width of `text` in `font`, in CSS pixels.
function textWidth(text: string, font: string): number {
  measure ??= document.createElement("canvas").getContext("2d");
  if (!measure) return text.length * remToPixels(AXIS_FONT_REM);
  measure.font = font;
  return measure.measureText(text).width;
}

function remToPixels(rem: number): number {
  return rem * parseFloat(getComputedStyle(document.documentElement).fontSize);
}

interface Palette {
  theme: string | null;
  lines: string[];
  muted: string;
  border: string;
}

let cachedPalette: Palette | null = null;

/// The chart colours of the theme shown, read again only when `html[data-theme]` changes.
function currentPalette(): Palette {
  const theme = document.documentElement.getAttribute("data-theme");
  if (cachedPalette?.theme === theme) return cachedPalette;
  const style = getComputedStyle(document.documentElement);
  const read = (name: string) => style.getPropertyValue(name).trim();
  cachedPalette = {
    theme,
    lines: Array.from({ length: PALETTE_SIZE }, (_, i) => read(`--chart-${i + 1}`)),
    muted: read("--muted"),
    border: read("--border"),
  };
  return cachedPalette;
}

function subscribeTheme(listener: () => void): () => void {
  const observer = new MutationObserver(listener);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
  return () => observer.disconnect();
}

/// The theme's chart colours, re-rendering the caller when the theme switches.
function usePalette(): Palette {
  return useSyncExternalStore(subscribeTheme, currentPalette);
}
