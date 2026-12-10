import type { ReactNode } from "react";
import { cn } from "@flusso/ui/cn";
import { formatDuration, formatInstant } from "../format";
import { useT } from "../i18n";
import type { Problem } from "../model/health";
import { summary } from "./summary";

/// What needs a look on this instance, each coloured by its level; nothing at all when nothing does.
export function ProblemList({ problems }: { problems: Problem[] }) {
  const { t } = useT();
  if (problems.length === 0) return null;
  const red = problems.some((p) => p.level === "red");
  return (
    <section
      aria-labelledby="problems-title"
      className={cn("rounded-lg border bg-card p-4", red ? "border-destructive/40" : "border-warn/40")}
    >
      <h2 id="problems-title" className="mb-3 text-sm font-semibold">
        {t("problems.title", { count: problems.length })}
      </h2>
      <ul className="flex flex-col gap-3">
        {problems.map((problem, i) => (
          <li
            key={i}
            className={cn(
              "min-w-0 border-l-2 pl-3 text-sm",
              problem.level === "red" ? "border-destructive/60" : "border-warn/60",
            )}
          >
            <span className="sr-only">{t(problem.level === "red" ? "level.red" : "level.amber")}: </span>
            <ProblemItem problem={problem} />
          </li>
        ))}
      </ul>
    </section>
  );
}

function ProblemItem({ problem }: { problem: Problem }) {
  const { t, lang } = useT();
  const title = <Title>{summary(t, problem)}</Title>;
  switch (problem.kind) {
    case "unreachable":
      return (
        <>
          {title}
          <Detail>{problem.error ?? t("problem.timeout")}</Detail>
        </>
      );
    case "unreadable":
      return (
        <>
          {title}
          <Detail>
            {problem.field !== null
              ? t("problem.unreadableField", { field: problem.field })
              : (problem.error ?? t("problem.notAnObject"))}
          </Detail>
        </>
      );
    case "indexDown":
      return (
        <>
          {title}
          {problem.since !== null && (
            <Note>{t("problem.downSince", { time: formatInstant(problem.since, lang) })}</Note>
          )}
          {problem.error !== null && <Detail>{problem.error.message}</Detail>}
        </>
      );
    case "backfillRetrying":
      return (
        <>
          {title}
          {problem.retryAt !== null && (
            <Note>{t("problem.retryAt", { time: formatInstant(problem.retryAt, lang) })}</Note>
          )}
          {problem.error !== null && <Detail>{problem.error.message}</Detail>}
        </>
      );
    case "errorsGrew":
      return (
        <>
          {title}
          {problem.lastError !== null && (
            <>
              <Note>{t("problem.lastError")}</Note>
              <Detail>{problem.lastError}</Detail>
            </>
          )}
        </>
      );
    case "quarantined":
      return (
        <>
          {title}
          <Note>{t("problem.quarantinedNote")}</Note>
        </>
      );
    case "lane":
      return (
        <>
          <Title>
            {summary(t, problem)}
            {problem.stallSeconds !== null && problem.stallSeconds > 0 && (
              <span className="ml-2 text-xs font-normal text-muted-foreground">
                {t("problem.stalled", { duration: formatDuration(problem.stallSeconds, lang, t) })}
              </span>
            )}
          </Title>
          {problem.health === "detached" && <Note>{t("problem.readsFrozen")}</Note>}
          {problem.reason !== null && <Detail>{problem.reason}</Detail>}
        </>
      );
    case "script": {
      const last = problem.failures.last;
      if (last === null) return title;
      const where =
        last.line === null ? null : t("problem.scriptPosition", { line: last.line, column: last.column ?? "?" });
      return (
        <>
          {title}
          <Note>
            {t("problem.scriptLast", { id: last.id, field: last.field, time: formatInstant(last.at, lang) })}
            {where !== null && ` · ${where}`}
          </Note>
          <Detail>{last.message}</Detail>
        </>
      );
    }
    default:
      return title;
  }
}

function Title({ children }: { children: ReactNode }) {
  return <p className="font-medium">{children}</p>;
}

function Note({ children }: { children: ReactNode }) {
  return <p className="text-xs text-muted-foreground">{children}</p>;
}

function Detail({ children }: { children: ReactNode }) {
  return (
    <pre className="mt-1 overflow-x-auto rounded-md bg-muted px-2 py-1 font-mono text-xs whitespace-pre-wrap text-muted-foreground">
      {children}
    </pre>
  );
}
