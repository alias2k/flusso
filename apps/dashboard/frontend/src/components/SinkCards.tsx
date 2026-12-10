import type { ReactNode } from "react";
import { formatBytes } from "../format";
import { useT } from "../i18n";
import { sinkPhaseLevel, type Column } from "../model/matrix";
import { HealthDot } from "./HealthDot";
import { WordText } from "./WordText";

/// One card per sink, wrapping: its phase (with a health dot when it isn't `live`), its changes in
/// flight, its write rate and how far its searchable position trails its applied one.
export function SinkCards({ columns }: { columns: readonly Column[] }) {
  const { t } = useT();
  if (columns.length === 0) return null;
  return (
    <section aria-label={t("sinks.title")} className="flex flex-wrap gap-3">
      {columns.map((column) => (
        <SinkCard key={column.sink} column={column} />
      ))}
    </section>
  );
}

function SinkCard({ column }: { column: Column }) {
  const { t, lang } = useT();
  const rate = column.committedPerSecond;
  const level = sinkPhaseLevel(column.phase);
  return (
    <div className="min-w-52 rounded-lg border border-border bg-card px-3 py-2">
      <div className="flex items-baseline justify-between gap-3">
        <h3 className="font-medium">{column.sink}</h3>
        <span className="flex items-center gap-1 text-xs">
          {level && <HealthDot level={level} />}
          <WordText word={column.phase} className={level ? undefined : "text-muted-foreground"} />
        </span>
      </div>
      <dl className="mt-1 flex flex-col text-xs text-muted-foreground">
        <Figure label={t("matrix.inFlight")}>{new Intl.NumberFormat(lang).format(column.inFlight)}</Figure>
        <Figure label={t("matrix.committed")}>
          {rate === null
            ? t("header.none")
            : t("matrix.perSecond", { n: new Intl.NumberFormat(lang, { maximumFractionDigits: 1 }).format(rate) })}
        </Figure>
        <Figure label={t("matrix.searchableGap")}>
          {column.searchableGapBytes === null ? t("header.none") : formatBytes(column.searchableGapBytes, lang, t)}
        </Figure>
      </dl>
    </div>
  );
}

function Figure({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex justify-between gap-3">
      <dt>{label}</dt>
      <dd className="text-foreground">{children}</dd>
    </div>
  );
}
