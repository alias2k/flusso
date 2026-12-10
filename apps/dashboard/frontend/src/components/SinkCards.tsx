import { cn } from "@flusso/ui/cn";
import { formatBytes } from "../format";
import { useT } from "../i18n";
import { sinkPhaseLevel, type Column } from "../model/matrix";
import { Figure } from "./Figure";
import { HealthDot } from "./HealthDot";
import { span } from "./grid";
import { WordText } from "./WordText";

/// One card per sink, a quarter of the page grid each, so four sit on a row and more wrap onto the
/// same columns: its phase (with a health dot when it isn't `live`), its changes in flight, its
/// write rate and how far its searchable position trails its applied one.
export function SinkCards({ columns }: { columns: readonly Column[] }) {
  const { t } = useT();
  if (columns.length === 0) return null;
  return (
    <section aria-label={t("sinks.title")} className="contents">
      {columns.map((column) => (
        <SinkCard key={column.sink} column={column} />
      ))}
    </section>
  );
}

/// A sink's card, laid out as a chart's: the name as a caps title, the phase on the right, then
/// its figures as the header strip shows them.
function SinkCard({ column }: { column: Column }) {
  const { t, lang } = useT();
  const rate = column.committedPerSecond;
  const level = sinkPhaseLevel(column.phase);
  const none = <span className="text-muted-foreground">{t("header.none")}</span>;
  return (
    <div className={cn(span("quarter"), "min-w-0 rounded-lg border border-border bg-card p-4")}>
      <div className="flex items-baseline justify-between gap-3">
        <h3 className="truncate text-2xs tracking-caps text-muted-foreground uppercase">{column.sink}</h3>
        <span className="flex shrink-0 items-center gap-1 text-xs">
          {level && <HealthDot level={level} />}
          <WordText word={column.phase} className={level ? undefined : "text-muted-foreground"} />
        </span>
      </div>
      <dl className="mt-3 grid grid-cols-2 gap-x-4 gap-y-3">
        <Figure label={t("matrix.inFlight")}>{new Intl.NumberFormat(lang).format(column.inFlight)}</Figure>
        <Figure label={t("matrix.committed")}>
          {rate === null
            ? none
            : t("matrix.perSecond", { n: new Intl.NumberFormat(lang, { maximumFractionDigits: 1 }).format(rate) })}
        </Figure>
        <Figure label={t("matrix.searchableGap")} className="col-span-2">
          {column.searchableGapBytes === null ? none : formatBytes(column.searchableGapBytes, lang, t)}
        </Figure>
      </dl>
    </div>
  );
}
