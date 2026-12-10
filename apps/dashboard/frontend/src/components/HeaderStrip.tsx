import type { ReactNode } from "react";
import { cn } from "@flusso/ui/cn";
import { formatBytes, formatDuration } from "../format";
import { useT } from "../i18n";
import type { InstanceView } from "../monitor";
import { lsnBytes } from "../model/lsn";
import { LEVEL_KEY, phaseShown } from "../model/health";
import { levelCounts } from "../model/groups";
import { Figure } from "./Figure";
import { HealthDot } from "./HealthDot";
import { span } from "./grid";

/// Who the instance is and where it stands: health, its problems counted per level (the problems
/// list below has them), phase, process, slot, and positions, each figure on the page's column
/// lines (a subgrid of `PageGrid`). While the instance doesn't answer, the last answer is shown,
/// marked as such.
export function HeaderStrip({ name, view }: { name: string; view: InstanceView }) {
  const { t, lang } = useT();
  const { poll, health } = view;
  const samples = view.window.samples();
  const last = samples[samples.length - 1];
  const status = poll.kind === "ok" ? poll.status : last?.status;
  const stale = poll.kind !== "ok" && last !== undefined;
  const none = <span className="text-muted-foreground">{t("header.none")}</span>;

  const pinned = status?.pinned_by
    ? status.pinned_by.sink === null
      ? t("header.pinnedBacklog", { index: status.pinned_by.index })
      : t("header.pinnedLane", { index: status.pinned_by.index, sink: status.pinned_by.sink })
    : null;
  const phase = status ? phaseShown(status.phase) : null;
  const counts = levelCounts(health.problems);
  const trails = status ? lsnBytes(status.applied_position, status.searchable_position) : null;

  return (
    <section
      aria-label={t("header.label")}
      className={cn(span("full"), "grid grid-cols-subgrid rounded-lg border border-border bg-card py-4")}
    >
      <div className="col-span-full flex flex-wrap items-center gap-x-3 gap-y-1 px-4">
        <HealthDot level={health.level} className="size-3" />
        <span className="text-lg font-semibold">{name}</span>
        <span className="text-sm text-muted-foreground">{t(LEVEL_KEY[health.level])}</span>
        {stale && last && (
          <span className="text-xs text-warn">
            {t("header.lastAnswer", { time: new Date(last.wall).toLocaleTimeString(lang) })}
          </span>
        )}
      </div>
      {(counts.red > 0 || counts.amber > 0) && (
        <p className="col-span-full mt-2 flex flex-wrap gap-2 px-4 text-xs">
          {counts.red > 0 && (
            <span className="rounded-md bg-danger-surface px-2 py-0.5 text-destructive">
              {t("header.countRed", { count: counts.red })}
            </span>
          )}
          {counts.amber > 0 && (
            <span className="rounded-md bg-warn-surface px-2 py-0.5 text-warn">
              {t("header.countAmber", { count: counts.amber })}
            </span>
          )}
        </p>
      )}
      {status ? (
        <dl
          className={cn("col-span-full mt-4 grid grid-cols-subgrid gap-y-3", stale && "opacity-60")} // colours: state fade
        >
          <Item label={t("header.phase")}>
            {phase && "key" in phase ? (
              t(phase.key)
            ) : (
              <>
                <code>{phase?.unknown}</code> <span className="text-warn">({t("header.unknown")})</span>
              </>
            )}
          </Item>
          <Item label={t("header.pid")}>{status.pid}</Item>
          <Item label={t("header.uptime")}>{formatDuration(status.uptime_seconds, lang, t)}</Item>
          <Item label={t("header.slotLag")}>
            {status.slot_lag_bytes === null ? none : formatBytes(status.slot_lag_bytes, lang, t)}
          </Item>
          <Item label={t("header.pinnedBy")}>{pinned ?? none}</Item>
          <Item label={t("header.visibilityWait")}>
            {status.visibility_wait_seconds === null ? none : formatDuration(status.visibility_wait_seconds, lang, t)}
          </Item>
          <Item label={t("header.applied")}>
            {status.applied_position === null ? none : <code>{status.applied_position}</code>}
          </Item>
          <Item label={t("header.searchable")}>
            {status.searchable_position === null ? none : <code>{status.searchable_position}</code>}
            {trails !== null && trails > 0 && (
              <div className="text-xs text-muted-foreground">
                {t("header.trails", { bytes: formatBytes(trails, lang, t) })}
              </div>
            )}
          </Item>
          <Item label={t("header.errors")}>{status.errors}</Item>
          {status.last_error !== null && (
            <div className="col-span-full min-w-0 px-4">
              <dt className="text-2xs tracking-caps text-muted-foreground uppercase">{t("header.lastError")}</dt>
              <dd className="text-sm break-words">{status.last_error}</dd>
            </div>
          )}
        </dl>
      ) : (
        poll.kind === "waiting" && (
          <p className="col-span-full mt-4 px-4 text-sm text-muted-foreground">{t("header.waiting")}</p>
        )
      )}
    </section>
  );
}

/// A figure on three of the page's twelve columns.
function Item({ label, children }: { label: string; children: ReactNode }) {
  return (
    <Figure label={label} className="px-4 lg:col-span-3">
      {children}
    </Figure>
  );
}
