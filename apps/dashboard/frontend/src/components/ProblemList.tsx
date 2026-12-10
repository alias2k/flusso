import { ChevronDown, ChevronRight } from "lucide-react";
import { useState, type ReactNode } from "react";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@flusso/ui/components/collapsible";
import { cn } from "@flusso/ui/cn";
import { formatDuration, formatInstant } from "../format";
import { useT } from "../i18n";
import { groupIsOpen, groupProblems, type ProblemGroup } from "../model/groups";
import type { Problem } from "../model/health";
import { span } from "./grid";
import { summary } from "./summary";

/// What needs a look on this instance, grouped by kind (`model/groups.ts`), each group coloured by
/// its level; nothing at all when nothing does.
export function ProblemList({ problems }: { problems: Problem[] }) {
  const { t } = useT();
  if (problems.length === 0) return null;
  const red = problems.some((p) => p.level === "red");
  return (
    <section
      aria-labelledby="problems-title"
      className={cn(span("full"), "rounded-lg border bg-card p-4", red ? "border-danger-border" : "border-warn-border")}
    >
      <h2 id="problems-title" className="mb-3 text-sm font-semibold">
        {t("problems.title", { count: problems.length })}
      </h2>
      <ul className="flex flex-col gap-3">
        {groupProblems(problems).map((group) => (
          <li
            key={group.key}
            className={cn(
              "min-w-0 border-l-2 pl-3 text-sm",
              group.level === "red" ? "border-danger-border-strong" : "border-warn-border-strong",
            )}
          >
            <span className="sr-only">{t(group.level === "red" ? "level.red" : "level.amber")}: </span>
            {group.title === null ? <ProblemItems problems={group.problems} /> : <Group group={group} />}
          </li>
        ))}
      </ul>
    </section>
  );
}

/// A group's title with its size, and its problems below it, open or folded.
function Group({ group }: { group: ProblemGroup }) {
  const { t } = useT();
  const [chosen, setChosen] = useState<boolean | null>(null);
  const open = groupIsOpen(chosen, group);
  if (group.title === null) return null;
  const words = Object.fromEntries(Object.entries(group.title.words).map(([name, key]) => [name, t(key)]));
  return (
    <Collapsible open={open} onOpenChange={setChosen}>
      <CollapsibleTrigger className="flex items-center gap-1 text-left font-medium">
        {open ? <ChevronDown aria-hidden className="size-4" /> : <ChevronRight aria-hidden className="size-4" />}
        {t(group.title.key, { ...group.title.vars, ...words })}
        <span className="ml-1 text-xs font-normal text-muted-foreground">
          {open ? t("problems.hide") : t("problems.show")}
        </span>
      </CollapsibleTrigger>
      <CollapsibleContent className="mt-2 flex flex-col gap-2 pl-5">
        <ProblemItems problems={group.problems} />
      </CollapsibleContent>
    </Collapsible>
  );
}

function ProblemItems({ problems }: { problems: Problem[] }) {
  return problems.map((problem, i) => (
    <div key={i} className="min-w-0">
      <ProblemItem problem={problem} />
    </div>
  ));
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
