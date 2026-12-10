import { useEffect, useMemo, useRef, useSyncExternalStore } from "react";
import uPlot from "uplot";
import "uplot/dist/uPlot.min.css";
import { useT } from "../i18n";
import { type Chart, PALETTE_SIZE } from "../model/charts";
import { labelPlotArea } from "../model/plot";

/// The plot's height, in rem, so it scales with the page's font size.
const HEIGHT_REM = 10;

/// The width of the value axis, in rem: room for a label such as `1,023.5 KiB`.
const AXIS_REM = 4.5;

/// How one chart shows its lines: each line's label, palette colour and dash pattern (`lineLook`),
/// and how a value of its axis reads.
export interface LineStyle {
  labels: string[];
  colours: number[];
  dashes: (number[] | undefined)[];
  format: (value: number) => string;
}

/// A uPlot line chart of `chart`, sized to its container's width, in the page's theme. The plot is
/// built again only when its lines, their style or the theme change; a new poll only hands it the
/// new columns.
export function LineChart({ chart, style, label }: { chart: Chart; style: LineStyle; label: string }) {
  const { t, lang } = useT();
  const palette = usePalette();
  const host = useRef<HTMLDivElement>(null);
  const plot = useRef<uPlot | null>(null);
  const data = useMemo(() => [chart.x, ...chart.lines.map((line) => line.values)] as uPlot.AlignedData, [chart]);
  const latest = useRef(data);

  const options = useMemo(() => {
    const time = new Intl.DateTimeFormat(lang, { hour: "2-digit", minute: "2-digit" });
    const instant = new Intl.DateTimeFormat(lang, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
    const axis = { stroke: palette.muted, grid: { stroke: palette.border, width: 1 }, ticks: { show: false } };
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
      scales: { y: { range: (_, __, max) => [0, max > 0 ? max * 1.1 : 1] } },
      axes: [
        {
          ...axis,
          values: (_, splits) => {
            const step = (splits[1] ?? 0) - (splits[0] ?? 0);
            const format = splits.length > 1 && step < 60 ? instant : time;
            return splits.map((s) => format.format(s * 1000));
          },
        },
        { ...axis, size: remToPixels(AXIS_REM), values: (_, splits) => splits.map((s) => style.format(s)) },
      ],
      cursor: { drag: { x: false, y: false } },
    };
    return opts;
  }, [style, t, lang, palette]);

  // Before the build below, so a plot built on this render starts from these columns.
  useEffect(() => {
    latest.current = data;
    plot.current?.setData(data);
  }, [data]);

  useEffect(() => {
    const element = host.current;
    if (!element) return;
    const size = () => ({ width: element.clientWidth, height: remToPixels(HEIGHT_REM) });
    const built = new uPlot({ ...options, ...size() }, latest.current, element);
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
