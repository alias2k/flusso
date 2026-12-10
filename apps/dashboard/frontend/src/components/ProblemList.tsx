import type { ReactNode } from "react";
import { formatDuration, formatInstant } from "../format";
import { useT } from "../i18n";
import type { Problem } from "../model/problems";

/// What needs a look on this instance; nothing at all when nothing does.
export function ProblemList({ problems }: { problems: Problem[] }) {
  const { t } = useT();
  if (problems.length === 0) return null;
  return (
    <section aria-labelledby="problems-title" className="rounded-lg border border-destructive/40 bg-card p-4">
      <h2 id="problems-title" className="mb-3 text-sm font-semibold">
        {t("problems.title", { count: problems.length })}
      </h2>
      <ul className="flex flex-col gap-3">
        {problems.map((problem, i) => (
          <li key={i} className="min-w-0 border-l-2 border-destructive/60 pl-3 text-sm">
            <ProblemItem problem={problem} />
          </li>
        ))}
      </ul>
    </section>
  );
}

function ProblemItem({ problem }: { problem: Problem }) {
  const { t, lang } = useT();
  switch (problem.kind) {
    case "unreachable":
      return (
        <>
          <Title>{t("problem.unreachable")}</Title>
          <Detail>{problem.error ?? t("problem.timeout")}</Detail>
        </>
      );
    case "lastError":
      return (
        <>
          <Title>{t("problem.lastError")}</Title>
          <Detail>{problem.message}</Detail>
        </>
      );
    case "quarantined":
      return <Title>{t("problem.quarantined", { sink: problem.sink, count: problem.count })}</Title>;
    case "lane":
      return (
        <>
          <Title>
            {t("problem.lane", { index: problem.index, sink: problem.sink })} <code>{problem.health}</code>
            {problem.stallSeconds !== null && problem.stallSeconds > 0 && (
              <span className="ml-2 text-xs font-normal text-muted-foreground">
                {t("problem.stalled", { duration: formatDuration(problem.stallSeconds, lang) })}
              </span>
            )}
          </Title>
          {problem.health === "detached" && <p className="text-xs text-muted-foreground">{t("problem.readsFrozen")}</p>}
          {problem.reason !== null && <Detail>{problem.reason}</Detail>}
        </>
      );
    case "script": {
      const last = problem.failures.last;
      const where =
        last.line === null ? null : t("problem.scriptPosition", { line: last.line, column: last.column ?? "?" });
      return (
        <>
          <Title>{t("problem.script", { index: problem.index, count: problem.failures.count })}</Title>
          <p className="text-xs text-muted-foreground">
            {t("problem.scriptLast", { id: last.id, field: last.field, time: formatInstant(last.at, lang) })}
            {where !== null && ` · ${where}`}
          </p>
          <Detail>{last.message}</Detail>
        </>
      );
    }
  }
}

function Title({ children }: { children: ReactNode }) {
  return <p className="font-medium">{children}</p>;
}

function Detail({ children }: { children: ReactNode }) {
  return (
    <pre className="mt-1 overflow-x-auto rounded-md bg-muted px-2 py-1 font-mono text-xs whitespace-pre-wrap text-muted-foreground">
      {children}
    </pre>
  );
}
