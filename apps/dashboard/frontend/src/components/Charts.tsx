import { type ReactNode, useMemo } from "react";
import { formatBytes, formatDuration } from "../format";
import { type Translate, useT } from "../i18n";
import type { InstanceView } from "../monitor";
import { type Chart, drainEta, flushLatency, inFlight, lineLook, slotLag, throughput } from "../model/charts";
import type { ValueScale } from "../model/ticks";
import { cn } from "@flusso/ui/cn";
import { LineChart, type LineStyle } from "./LineChart";
import { span } from "./grid";

/// The instance's four live charts, drawn from its rolling window: throughput, changes in flight,
/// slot lag with its drain ETA, and flush latency, each on half the page grid. Each sink keeps one
/// colour across the charts.
export function Charts({ view }: { view: InstanceView }) {
  const { t, lang } = useT();
  const { window } = view;
  const samples = window.samples();
  const charts = useMemo(
    () => ({
      throughput: throughput(samples),
      inFlight: inFlight(samples),
      slotLag: slotLag(samples),
      flushLatency: flushLatency(samples),
      eta: drainEta(window.series()),
    }),
    [samples, window],
  );

  const sinks = JSON.stringify(charts.inFlight.lines.map((line) => line.sink));
  const formats = useMemo(() => {
    const number = new Intl.NumberFormat(lang, { maximumFractionDigits: 1 });
    return {
      rate: (v: number) => t("unit.perSecond", { n: number.format(v) }),
      count: (v: number) => number.format(v),
      bytes: (v: number) => formatBytes(v, lang, t),
      seconds: (v: number) =>
        v >= 1 ? formatDuration(v, lang, t) : t("unit.milliseconds", { n: number.format(v * 1000) }),
    };
  }, [lang, t]);
  const metrics = view.metrics;

  return (
    <section aria-label={t("charts.label")} className="contents">
      <Card title={t("charts.throughput")}>
        <Plot chart={charts.throughput} sinks={sinks} format={formats.rate} scale="real" resolution={0.1} />
      </Card>
      <Card title={t("charts.inFlight")}>
        <Plot chart={charts.inFlight} sinks={sinks} format={formats.count} scale="whole" />
      </Card>
      <Card
        title={t("charts.slotLag")}
        note={
          charts.eta !== null && (
            <span className="text-muted-foreground">
              {t("charts.drainEta", { duration: formatDuration(charts.eta, lang, t) })}
            </span>
          )
        }
      >
        <Plot chart={charts.slotLag} sinks={sinks} format={formats.bytes} scale="binary" />
      </Card>
      <Card
        title={t("charts.flushLatency")}
        note={
          metrics?.kind === "failed" && (
            <span className="text-warn">
              {metrics.error === null
                ? t("charts.metricsTimeout")
                : t("charts.metricsFailed", { error: metrics.error })}
            </span>
          )
        }
      >
        {metrics === undefined ? (
          <Empty>{t("charts.metricsWaiting")}</Empty>
        ) : metrics.kind === "disabled" ? (
          <Empty>{t("charts.metricsDisabled")}</Empty>
        ) : charts.flushLatency.lines.length === 0 ? (
          <Empty>{t("charts.noFlushes")}</Empty>
        ) : (
          <Plot chart={charts.flushLatency} sinks={sinks} format={formats.seconds} scale="real" resolution={0.0001} />
        )}
      </Card>
    </section>
  );
}

/// One chart, its lines labelled and coloured, each sink by its place in `sinks` (a JSON list of
/// the window's sink names), its value axis stepping as `scale` says and no finer than `resolution`,
/// the smallest difference `format` shows. The style is built again only
/// when the lines change, so a poll that only adds values doesn't build the plot again.
function Plot({
  chart,
  sinks,
  format,
  scale,
  resolution = 0,
}: {
  chart: Chart;
  sinks: string;
  format: (value: number) => string;
  scale: ValueScale;
  resolution?: number;
}) {
  const { t } = useT();
  const lines = JSON.stringify(chart.lines.map((line) => [line.key, line.sink]));
  const style = useMemo(
    () => lineStyle(lines, sinks, format, scale, resolution, t),
    [lines, sinks, format, scale, resolution, t],
  );
  return <LineChart chart={chart} style={style} label={style.labels.join(", ")} />;
}

function lineStyle(
  lines: string,
  sinks: string,
  format: (value: number) => string,
  scale: ValueScale,
  resolution: number,
  t: Translate,
): LineStyle {
  const order = JSON.parse(sinks) as (string | null)[];
  const parsed = JSON.parse(lines) as [string, string | null][];
  const looks = parsed.map(([key, sink], i) =>
    lineLook(sink === null ? 0 : order.indexOf(sink) + 1 || i + 1, key === "chart.p99"),
  );
  return {
    labels: parsed.map(([key, sink]) => t(key, { sink: sink ?? "" })),
    colours: looks.map((look) => look.colour),
    dashes: looks.map((look) => look.dash),
    format,
    scale,
    resolution,
  };
}

function Card({ title, note, children }: { title: string; note?: ReactNode; children: ReactNode }) {
  return (
    <div className={cn(span("half"), "min-w-0 rounded-lg border border-border bg-card p-4")}>
      <div className="mb-2 flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
        <h2 className="text-2xs tracking-caps text-muted-foreground uppercase">{title}</h2>
        {note && <p className="text-xs">{note}</p>}
      </div>
      {children}
    </div>
  );
}

function Empty({ children }: { children: ReactNode }) {
  return <p className="flex h-40 items-center justify-center text-sm text-muted-foreground">{children}</p>;
}
