import { Lock, MoreHorizontal, X } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { Button } from "@flusso/ui/components/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@flusso/ui/components/dropdown-menu";
import { cn } from "@flusso/ui/cn";
import { formatBytes, formatDuration } from "../format";
import { useT } from "../i18n";
import type { InstanceView } from "../monitor";
import {
  cellKey,
  cellOperations,
  laneShown,
  laneTroubled,
  readMatrix,
  rowReindexes,
  stateShown,
  type Cell,
  type Column,
  type Operation,
  type Word,
} from "../model/matrix";
import { requestDone, rowKey, type Mark, type Target } from "../model/operation";
import type { Sample } from "../model/window";
import { operations, sessions, useMarks, useSession } from "../operations";
import { ConfirmDialog, LoginDialog } from "./OperationDialogs";

type Dialog = { kind: "login"; then: Target | null } | { kind: "confirm"; target: Target } | null;

/// The sinks × indexes matrix of one instance: what each sink found of each index, its lane when
/// it isn't written as usual, and the reindex and reattach operations behind a per-instance login.
/// Viewing needs no login; while signed out the operations are shown locked and open the login.
export function Matrix({ name, view }: { name: string; view: InstanceView }) {
  const { t } = useT();
  const session = useSession(name);
  const marks = useMarks(name);
  const [dialog, setDialog] = useState<Dialog>(null);

  const samples = view.window.samples();
  const last = samples[samples.length - 1];
  useEffect(() => {
    operations.marks.settle(name, view.window.samples());
  }, [name, view.window, last?.at]);
  const status = view.poll.kind === "ok" ? view.poll.status : last?.status;
  const stale = view.poll.kind !== "ok";
  const matrix = status ? readMatrix(status, view.window.series()) : null;
  if (!matrix) return null;

  const signedIn = session.kind === "signedIn";
  const ask = (target: Target) => setDialog(signedIn ? { kind: "confirm", target } : { kind: "login", then: target });
  const send = (target: Target) => {
    setDialog(null);
    void operations.run(name, target, matrix.cells).then((answer) => {
      if (answer.kind === "signedOut") setDialog({ kind: "login", then: target });
    });
  };

  return (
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
      <div className={cn("overflow-x-auto", stale && "opacity-60")}>
        <table className="w-full border-collapse text-sm">
          <thead>
            <tr>
              <th scope="col" className="border-b border-border p-2 text-left align-bottom">
                <span className="text-2xs tracking-caps text-muted-foreground uppercase">{t("matrix.index")}</span>
              </th>
              {matrix.columns.map((column) => (
                <ColumnHeader key={column.sink} column={column} />
              ))}
            </tr>
          </thead>
          <tbody>
            {matrix.rows.map((row) => (
              <tr key={row.index} className="align-top">
                <th scope="row" className="border-b border-border p-2 text-left font-normal">
                  <div className="flex items-center gap-1">
                    <span className="font-medium">{row.index}</span>
                    {rowReindexes(matrix, row.index) && (
                      <OperationMenu
                        label={t("matrix.rowMenu", { index: row.index })}
                        operations={["reindex"]}
                        locked={!signedIn}
                        busy={marks.get(rowKey(row.index))?.kind === "sending"}
                        everySink
                        onPick={() => ask({ op: "reindex", index: row.index, sink: null })}
                      />
                    )}
                  </div>
                  {row.state !== null && <WordText word={stateShown(row.state)} className="text-xs" />}
                  <MarkLine instance={name} markKey={rowKey(row.index)} mark={marks.get(rowKey(row.index))} />
                </th>
                {matrix.columns.map(({ sink }) => {
                  const key = cellKey(row.index, sink);
                  const cell = matrix.cells.get(key);
                  return (
                    <td key={sink} className="border-b border-border p-2">
                      {cell && (
                        <CellView
                          instance={name}
                          cell={cell}
                          mark={marks.get(key)}
                          samples={samples}
                          locked={!signedIn}
                          onPick={(op) => ask({ op, index: row.index, sink })}
                        />
                      )}
                    </td>
                  );
                })}
              </tr>
            ))}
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
  );
}

function ColumnHeader({ column }: { column: Column }) {
  const { t, lang } = useT();
  const rate = column.committedPerSecond;
  return (
    <th scope="col" className="border-b border-border p-2 text-left align-bottom font-normal">
      <div className="font-medium">{column.sink}</div>
      <WordText word={column.phase} className="text-xs" />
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
    </th>
  );
}

function Figure({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex justify-between gap-2">
      <dt>{label}</dt>
      <dd className="text-foreground">{children}</dd>
    </div>
  );
}

function CellView({
  instance,
  cell,
  mark,
  samples,
  locked,
  onPick,
}: {
  instance: string;
  cell: Cell;
  mark: Mark | undefined;
  samples: readonly Sample[];
  locked: boolean;
  onPick: (op: Operation) => void;
}) {
  const { t, lang } = useT();
  if (cell.state === null) return <span className="text-muted-foreground">{t("matrix.notMaintained")}</span>;
  const offered = cellOperations(cell);
  const lane = laneTroubled(cell.lane) ? cell.lane : null;
  return (
    <div className="flex min-w-40 flex-col gap-0.5">
      <div className="flex items-center gap-1">
        <WordText word={stateShown(cell.state)} />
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
            <p className="line-clamp-2 break-words text-muted-foreground" title={lane.reason}>
              {lane.reason}
            </p>
          )}
        </div>
      )}
      <MarkLine instance={instance} markKey={cellKey(cell.index, cell.sink)} mark={mark} samples={samples} />
    </div>
  );
}

/// A state word, translated, or raw beside a translated "unknown".
function WordText({ word, className }: { word: Word; className?: string }) {
  const { t } = useT();
  if ("key" in word) return <span className={className}>{t(word.key)}</span>;
  return (
    <span className={className}>
      <code>{word.unknown}</code> <span className="text-warn">({t("header.unknown")})</span>
    </span>
  );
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
/// failed. A request `/status` shows done is not shown, and the matrix takes it from the store.
function MarkLine({
  instance,
  markKey,
  mark,
  samples = [],
}: {
  instance: string;
  markKey: string;
  mark: Mark | undefined;
  samples?: readonly Sample[];
}) {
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
      if (requestDone(mark.request, samples)) return null;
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
        <div role="alert" className="mt-1 rounded-md bg-destructive/15 px-2 py-1 text-xs text-destructive">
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

/// The time since `since` (ms, `performance.now()`), ticking every second.
function Elapsed({ since }: { since: number }) {
  const { t, lang } = useT();
  const [now, setNow] = useState(() => performance.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(performance.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  return <span>{formatDuration(Math.max(0, Math.floor((now - since) / 1000)), lang, t)}</span>;
}
