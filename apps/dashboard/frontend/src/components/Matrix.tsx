import { ArrowDown, ArrowUp, ChevronDown, ChevronRight, Lock, MoreHorizontal, X } from "lucide-react";
import { memo, useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { Button } from "@flusso/ui/components/button";
import { Input } from "@flusso/ui/components/input";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@flusso/ui/components/dropdown-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "@flusso/ui/components/tooltip";
import { cn } from "@flusso/ui/cn";
import { formatDuration, formatInstant } from "../format";
import { useT } from "../i18n";
import { useSecondTick } from "../tick";
import type { InstanceView } from "../monitor";
import { LEVEL_KEY } from "../model/health";
import {
  cellKey,
  cellOperations,
  laneShown,
  laneTroubled,
  readMatrix,
  settledWord,
  stateShown,
  warningWord,
  type BackfillDetail,
  type Cell,
  type IngestTag,
  type Operation,
  type Waiting,
} from "../model/matrix";
import { requestDone, rowKey, type Mark, type Target } from "../model/operation";
import { arrange, listRows, markedIndexes, nextSort, type ListedRow, type Sort, type SortKey } from "../model/rows";
import type { ScriptFailure } from "../model/status";
import { operations, sessions, useMarks, useSession } from "../operations";
import { HealthDot } from "./HealthDot";
import { ConfirmDialog, LoginDialog } from "./OperationDialogs";
import { SinkCards } from "./SinkCards";
import { WordText } from "./WordText";

type Dialog = { kind: "login"; then: Target | null } | { kind: "confirm"; target: Target } | null;

/// The sink cards, then the sinks × indexes matrix of one instance: what each sink found of each
/// index, its lane when it isn't written as usual, what waits and failed on the ingest side, the
/// index's state across sinks, and the reindex and reattach operations behind a per-instance
/// login. Viewing needs no login; while signed out the operations are shown locked and open the
/// login. Rows needing a look come first; with many indexes the settled ones fold behind one line
/// (`model/rows.ts`), a name filter narrows the rows, and a click on a sortable header sorts them.
export function Matrix({ name, view }: { name: string; view: InstanceView }) {
  const { t } = useT();
  const session = useSession(name);
  const marks = useMarks(name);
  const [dialog, setDialog] = useState<Dialog>(null);
  const [filter, setFilter] = useState("");
  const [unfolded, setUnfolded] = useState(false);
  const [sort, setSort] = useState<Sort | null>(null);

  const samples = view.window.samples();
  const last = samples[samples.length - 1];
  useEffect(() => {
    operations.marks.settle(name, view.window.samples());
  }, [name, view.window, last?.at]);
  const status = view.poll.kind === "ok" ? view.poll.status : last?.status;
  const stale = view.poll.kind !== "ok";
  const matrix = useMemo(() => (status ? readMatrix(status, view.window.series()) : null), [status, view.window]);
  const rows = useMemo(
    () => (matrix ? listRows(matrix, view.health.problems, markedIndexes(marks)) : []),
    [matrix, view.health, marks],
  );
  const done = useMemo(() => {
    const keys = new Set<string>();
    for (const [key, mark] of marks) if (mark.kind === "requested" && requestDone(mark.request, samples)) keys.add(key);
    return keys;
  }, [marks, samples]);

  const signedIn = session.kind === "signedIn";
  const ask = useCallback(
    (target: Target) => setDialog(signedIn ? { kind: "confirm", target } : { kind: "login", then: target }),
    [signedIn],
  );
  if (!matrix) return null;

  const send = (target: Target) => {
    setDialog(null);
    void operations.run(name, target, matrix.cells).then((answer) => {
      if (answer.kind === "signedOut") setDialog({ kind: "login", then: target });
    });
  };
  const { open, folded, matching, hidden } = arrange(rows, filter, sort);
  const sortBy = (key: SortKey) => setSort((was) => nextSort(was, key));
  const shownMark = (key: string) => (done.has(key) ? undefined : marks.get(key));
  const rowView = (row: ListedRow) => (
    <MatrixRow
      key={row.index}
      instance={name}
      row={row}
      marks={[
        shownMark(rowKey(row.index)),
        ...row.cells.map((cell) => cell && shownMark(cellKey(row.index, cell.sink))),
      ]}
      locked={!signedIn}
      onAsk={ask}
    />
  );

  return (
    <>
      <SinkCards columns={matrix.columns} />
      <section aria-labelledby="matrix-title" className="rounded-lg border border-border bg-card p-4">
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
          <h2 id="matrix-title" className="text-sm font-semibold">
            {t("matrix.title")}
          </h2>
          <div className="flex items-center gap-2 text-xs text-muted-foreground">
            {signedIn ? (
              <>
                <span>{t("login.signedInAs", { user: session.user })}</span>
                <Button variant="ghost" size="xs" onClick={() => sessions.signOut(name)}>
                  {t("login.signOut")}
                </Button>
              </>
            ) : (
              <Button variant="secondary" size="xs" onClick={() => setDialog({ kind: "login", then: null })}>
                <Lock aria-hidden />
                {t("login.signIn")}
              </Button>
            )}
          </div>
        </div>
        <div className="mb-3 flex flex-wrap items-center gap-2">
          <Input
            type="search"
            value={filter}
            onChange={(event) => setFilter(event.target.value)}
            aria-label={t("matrix.filter")}
            placeholder={t("matrix.filterPlaceholder")}
            className="max-w-xs"
          />
          <span role="status" className="text-xs text-muted-foreground">
            {filter.trim() === ""
              ? ""
              : matching === 0
                ? t("matrix.noMatch")
                : t("matrix.matching", { count: matching })}
            {hidden > 0 && <span className="ml-2 text-warn">{t("matrix.hiddenTroubled", { count: hidden })}</span>}
          </span>
        </div>
        <div
          className={cn("overflow-x-auto", stale && "opacity-60")} // colours: state fade
        >
          <table className="w-full border-collapse text-sm">
            <thead>
              <tr>
                <SortHeader label={t("matrix.index")} sortKey="index" sort={sort} onSort={sortBy} />
                {matrix.columns.map(({ sink }) => (
                  <th key={sink} scope="col" className={HEADER}>
                    <span className={CAPS}>{sink}</span>
                  </th>
                ))}
                <SortHeader label={t("matrix.waiting")} sortKey="waiting" sort={sort} onSort={sortBy} />
                <SortHeader label={t("matrix.failedDocs")} sortKey="failures" sort={sort} onSort={sortBy} />
                <th scope="col" className={HEADER}>
                  <span className={CAPS}>{t("matrix.allSinks")}</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {open.map(rowView)}
              {folded.length > 0 && (
                <tr>
                  <td colSpan={matrix.columns.length + 4} className="border-b border-border px-2 py-1">
                    <Button
                      variant="ghost"
                      size="xs"
                      aria-expanded={unfolded}
                      onClick={() => setUnfolded((was) => !was)}
                      className="text-muted-foreground"
                    >
                      {unfolded ? <ChevronDown aria-hidden /> : <ChevronRight aria-hidden />}
                      {t("matrix.folded", { count: folded.length })}
                      <span className="text-foreground">
                        {unfolded ? t("matrix.hideFolded") : t("matrix.showFolded")}
                      </span>
                    </Button>
                  </td>
                </tr>
              )}
              {unfolded && folded.map(rowView)}
            </tbody>
          </table>
        </div>
        {dialog?.kind === "login" && (
          <LoginDialog
            instance={name}
            onClose={() => setDialog(null)}
            onSignedIn={() => setDialog(dialog.then ? { kind: "confirm", target: dialog.then } : null)}
          />
        )}
        {dialog?.kind === "confirm" && (
          <ConfirmDialog
            target={dialog.target}
            sinks={
              dialog.target.sink === null
                ? matrix.columns
                    .map((c) => c.sink)
                    .filter((sink) =>
                      cellOperations(matrix.cells.get(cellKey(dialog.target.index, sink))).includes("reindex"),
                    )
                : [dialog.target.sink]
            }
            cell={
              dialog.target.sink === null
                ? null
                : (matrix.cells.get(cellKey(dialog.target.index, dialog.target.sink)) ?? null)
            }
            onCancel={() => setDialog(null)}
            onConfirm={() => send(dialog.target)}
          />
        )}
      </section>
    </>
  );
}

const CAPS = "text-2xs tracking-caps text-muted-foreground uppercase";
const HEADER = "border-b border-border px-2 py-1 text-left font-normal whitespace-nowrap";
const CELL = "border-b border-border px-2 py-1 leading-6";

/// A header the rows can be sorted by: a click moves through its directions and back to the
/// default order (`nextSort`).
function SortHeader({
  label,
  sortKey,
  sort,
  onSort,
}: {
  label: string;
  sortKey: SortKey;
  sort: Sort | null;
  onSort: (key: SortKey) => void;
}) {
  const dir = sort?.by === sortKey ? sort.dir : null;
  return (
    <th scope="col" aria-sort={dir === "asc" ? "ascending" : dir === "desc" ? "descending" : "none"} className={HEADER}>
      <button
        type="button"
        onClick={() => onSort(sortKey)}
        className={cn(CAPS, "inline-flex items-center gap-1 hover:text-foreground", dir && "text-foreground")}
      >
        {label}
        {dir === "asc" && <ArrowUp aria-hidden className="size-3" />}
        {dir === "desc" && <ArrowDown aria-hidden className="size-3" />}
      </button>
    </th>
  );
}

interface RowProps {
  instance: string;
  row: ListedRow;
  /// The row's own mark, then each cell's, in column order.
  marks: readonly (Mark | undefined | null)[];
  locked: boolean;
  onAsk: (target: Target) => void;
}

/// Re-rendered only when what the row shows changed: its signature, a mark, or the login.
const MatrixRow = memo(
  function MatrixRow({ instance, row, marks, locked, onAsk }: RowProps) {
    const { t } = useT();
    const [rowMark, ...cellMarks] = marks;
    const flagged = row.standing === "red" || row.standing === "amber" ? row.standing : null;
    return (
      <tr className="align-top hover:bg-row-hover">
        <th scope="row" className={cn(CELL, "text-left font-normal")}>
          <div className="flex items-center gap-1 whitespace-nowrap">
            {flagged && (
              <>
                <HealthDot level={flagged} />
                <span className="sr-only">{t(LEVEL_KEY[flagged])}: </span>
              </>
            )}
            <span className="font-medium">{row.index}</span>
            {row.tags.map((tag) => (
              <TagView key={tag.kind} tag={tag} />
            ))}
            {row.reindexes && (
              <OperationMenu
                label={t("matrix.rowMenu", { index: row.index })}
                operations={["reindex"]}
                locked={locked}
                busy={rowMark?.kind === "sending"}
                everySink
                onPick={() => onAsk({ op: "reindex", index: row.index, sink: null })}
              />
            )}
          </div>
          <MarkLine instance={instance} markKey={rowKey(row.index)} mark={rowMark ?? undefined} />
        </th>
        {row.cells.map((cell, i) => (
          <td key={cell?.sink ?? i} className={CELL}>
            {cell && (
              <CellView
                instance={instance}
                cell={cell}
                mark={cellMarks[i] ?? undefined}
                locked={locked}
                onPick={(op) => onAsk({ op, index: row.index, sink: cell.sink })}
              />
            )}
          </td>
        ))}
        <td className={cn(CELL, "whitespace-nowrap tabular-nums")}>
          {row.waiting && <WaitingView waiting={row.waiting} />}
        </td>
        <td className={cn(CELL, "tabular-nums")}>{row.failures && <FailuresView failures={row.failures} />}</td>
        <td className={cn(CELL, "whitespace-nowrap")}>
          {row.state !== null && <StateWord state={row.state} />}
          {row.backfill && <BackfillView detail={row.backfill} afterState={row.state !== null} />}
        </td>
      </tr>
    );
  },
  (a, b) =>
    a.row.signature === b.row.signature &&
    a.instance === b.instance &&
    a.locked === b.locked &&
    a.onAsk === b.onAsk &&
    a.marks.length === b.marks.length &&
    a.marks.every((mark, i) => mark === b.marks[i]),
);

function CellView({
  instance,
  cell,
  mark,
  locked,
  onPick,
}: {
  instance: string;
  cell: Cell;
  mark: Mark | undefined;
  locked: boolean;
  onPick: (op: Operation) => void;
}) {
  const { t, lang } = useT();
  if (cell.state === null) return <span className="text-muted-foreground">{t("matrix.notMaintained")}</span>;
  const offered = cellOperations(cell);
  const lane = laneTroubled(cell.lane) ? cell.lane : null;
  const queued = cell.lane?.outstanding ?? 0;
  return (
    <div className="flex flex-col">
      <div className="flex items-center gap-1 whitespace-nowrap">
        <StateWord state={cell.state} />
        {offered.length > 0 && (
          <OperationMenu
            label={t("matrix.cellMenu", { index: cell.index, sink: cell.sink })}
            operations={offered}
            locked={locked}
            busy={mark?.kind === "sending"}
            everySink={false}
            onPick={onPick}
          />
        )}
        {queued > 0 && (
          <span className="text-xs text-muted-foreground tabular-nums">
            {t("matrix.queued", { n: new Intl.NumberFormat(lang).format(queued) })}
          </span>
        )}
      </div>
      {lane && (
        <div className="text-xs">
          <WordText
            word={laneShown(lane.health)}
            className={
              lane.health === "restaging" || !("key" in laneShown(lane.health)) ? "text-warn" : "text-destructive"
            }
          />
          {lane.stall_seconds !== undefined && lane.stall_seconds > 0 && (
            <span className="ml-1 text-muted-foreground">
              {t("problem.stalled", { duration: formatDuration(lane.stall_seconds, lang, t) })}
            </span>
          )}
          {lane.reason !== undefined && (
            <p className="line-clamp-2 max-w-64 break-words text-muted-foreground" title={lane.reason}>
              {lane.reason}
            </p>
          )}
        </div>
      )}
      <MarkLine instance={instance} markKey={cellKey(cell.index, cell.sink)} mark={mark} />
    </div>
  );
}

/// A state word muted when settled (`settledWord`), at warning strength when it leaves the sink
/// without the index, at full strength otherwise, so what isn't settled stands out.
function StateWord({ state }: { state: string }) {
  return (
    <WordText
      word={stateShown(state)}
      className={settledWord(state) ? "text-muted-foreground" : warningWord(state) ? "text-warn" : undefined}
    />
  );
}

const TAG = "rounded bg-muted px-1 text-2xs text-muted-foreground";

/// An ingest tag after the index name; `down` names its last live failure and restarts on hover.
function TagView({ tag }: { tag: IngestTag }) {
  const { t, lang } = useT();
  switch (tag.kind) {
    case "exemption":
      return <WordText word={tag.word} className={TAG} />;
    case "held":
      return (
        <span className={TAG}>
          {tag.by === "budget"
            ? t("ingest.heldBudget")
            : tag.by === "lane"
              ? t("ingest.heldLane")
              : t("ingest.held", { by: tag.by })}
        </span>
      );
    case "notWorking":
      return <span className={TAG}>{t("ingest.notWorking")}</span>;
    case "down":
      return (
        <Tooltip>
          <TooltipTrigger asChild>
            <button type="button" className={cn(TAG, "cursor-help")}>
              {t("ingest.down")}
            </button>
          </TooltipTrigger>
          <TooltipContent className="max-w-sm">
            <p className="break-words">
              {tag.error === null
                ? t("ingest.noFailure")
                : t("ingest.lastFailure", { message: tag.error.message, time: formatInstant(tag.error.at, lang) })}
            </p>
            {tag.restarts !== null && <p>{t("ingest.restarts", { count: tag.restarts })}</p>}
          </TooltipContent>
        </Tooltip>
      );
  }
}

function WaitingView({ waiting }: { waiting: Waiting }) {
  const { t, lang } = useT();
  return (
    <>
      {t("matrix.waitingValue", {
        documents: new Intl.NumberFormat(lang).format(waiting.documents),
        duration: formatDuration(waiting.seconds, lang, t),
      })}
    </>
  );
}

/// How many documents failed to build, the last failure on hover.
function FailuresView({ failures }: { failures: ScriptFailure }) {
  const { t, lang } = useT();
  if (failures.count === 0) return null;
  const count = new Intl.NumberFormat(lang).format(failures.count);
  const last = failures.last;
  if (last === null) return <span className="text-warn">{count}</span>;
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button type="button" className="cursor-help text-warn">
          {count}
        </button>
      </TooltipTrigger>
      <TooltipContent className="max-w-sm">
        <p>{t("problem.scriptLast", { id: last.id, field: last.field, time: formatInstant(last.at, lang) })}</p>
        <p className="break-words">{last.message}</p>
      </TooltipContent>
    </Tooltip>
  );
}

/// The detail a backfill adds after the state across sinks: a retry's countdown, or that it
/// waits for the index to restart. A backfill that runs adds nothing to `backfilling`. The
/// separator goes only after a state word.
function BackfillView({ detail, afterState }: { detail: BackfillDetail; afterState: boolean }) {
  const { t } = useT();
  const separator = afterState ? " · " : null;
  switch (detail.kind) {
    case "walking":
      return null;
    case "retrying":
      return (
        <span className="text-muted-foreground">
          {separator}
          {detail.retryAt === null ? t("allSinks.retrying") : <Until at={detail.retryAt} />}
        </span>
      );
    case "waiting":
      return (
        <span className="text-muted-foreground">
          {separator}
          {t("allSinks.waitsForIndex")}
        </span>
      );
    case "unknown":
      return (
        <span className="text-muted-foreground">
          {separator}
          <WordText word={{ unknown: detail.word }} />
        </span>
      );
  }
}

/// "retry in 30s" until `at` (RFC 3339), then "retry due", ticking on the page's one clock so the
/// row doesn't re-render for it.
function Until({ at }: { at: string }) {
  const { t, lang } = useT();
  const now = useSecondTick().wall;
  const due = new Date(at).getTime();
  if (Number.isNaN(due)) return <>{t("allSinks.retrying")}</>;
  const left = Math.ceil((due - now) / 1000);
  if (left <= 0) return <>{t("allSinks.retryDue")}</>;
  return <>{t("allSinks.retryIn", { duration: formatDuration(left, lang, t) })}</>;
}

function OperationMenu({
  label,
  operations: offered,
  locked,
  busy,
  everySink,
  onPick,
}: {
  label: string;
  operations: Operation[];
  locked: boolean;
  busy: boolean;
  everySink: boolean;
  onPick: (op: Operation) => void;
}) {
  const { t } = useT();
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="icon-xs" aria-label={label} disabled={busy}>
          <MoreHorizontal aria-hidden />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start">
        {offered.map((op) => (
          <DropdownMenuItem key={op} className={cn(locked && "text-muted-foreground")} onSelect={() => onPick(op)}>
            {locked && <Lock aria-hidden />}
            {op === "reattach" ? t("op.reattach") : everySink ? t("op.reindexEverySink") : t("op.reindex")}
            {locked && <span className="sr-only">{t("login.needed")}</span>}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/// What a cell or row shows of its operation: sending, requested with the time since, or why it
/// failed. The matrix hands no request `/status` shows done, and takes it from the store.
function MarkLine({ instance, markKey, mark }: { instance: string; markKey: string; mark: Mark | undefined }) {
  const { t } = useT();
  if (!mark) return null;
  const dismiss = (
    <Button
      variant="ghost"
      size="icon-xs"
      aria-label={t("op.dismiss")}
      onClick={() => operations.dismiss(instance, markKey)}
    >
      <X aria-hidden />
    </Button>
  );
  switch (mark.kind) {
    case "sending":
      return <Note>{t("op.sending")}</Note>;
    case "requested":
      return (
        <Note>
          <span role="status">
            {mark.request.op === "reattach" ? t("op.reattachRequested") : t("op.reindexRequested")}
          </span>
          <Elapsed since={mark.request.at} />
          {dismiss}
        </Note>
      );
    case "failed":
      return (
        <div role="alert" className="mt-1 rounded-md bg-danger-surface px-2 py-1 text-xs text-destructive">
          <div className="flex items-center justify-between gap-1">
            <span className="font-medium">{t(mark.key)}</span>
            {dismiss}
          </div>
          {mark.detail !== null && <p className="break-words">{mark.detail}</p>}
        </div>
      );
  }
}

function Note({ children }: { children: ReactNode }) {
  return <div className="mt-1 flex items-center gap-1 text-xs text-accent2">{children}</div>;
}

/// The time since `since` (ms, `performance.now()`), ticking on the page's one clock.
function Elapsed({ since }: { since: number }) {
  const { t, lang } = useT();
  const now = useSecondTick().monotonic;
  return <span>{formatDuration(Math.max(0, Math.floor((now - since) / 1000)), lang, t)}</span>;
}
