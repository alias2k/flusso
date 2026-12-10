import { ArrowDown, ArrowUp, ChevronDown, ChevronRight, Lock, MoreHorizontal, X } from "lucide-react";
import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
  type ReactNode,
} from "react";
import { Button } from "@flusso/ui/components/button";
import { Input } from "@flusso/ui/components/input";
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
  type Waiting,
} from "../model/matrix";
import { followMenu, menuKey, menuSections, type MenuAnchor } from "../model/menu";
import { requestDone, rowKey, type Mark, type Target } from "../model/operation";
import {
  arrange,
  bodyLines,
  listRows,
  markedIndexes,
  nextSort,
  sameRowView,
  type ListedRow,
  type Sort,
  type SortKey,
} from "../model/rows";
import type { ScriptFailure } from "../model/status";
import { operations, sessions, useMarks, useSession } from "../operations";
import { HealthDot } from "./HealthDot";
import { ConfirmDialog, LoginDialog } from "./OperationDialogs";
import { span } from "./grid";
import { RowMenu } from "./RowMenu";
import { SinkCards } from "./SinkCards";
import { WordText } from "./WordText";

type Dialog = { kind: "login"; then: Target | null } | { kind: "confirm"; target: Target } | null;

/// An open row menu: asked on `index`'s row, on `sink`'s cell or (`null`) elsewhere on it. `serial`
/// tells one opening from the next; `fromButton` says `returnTo` is the `⋯` it was opened from,
/// which it follows (`followMenu`).
interface OpenMenu {
  serial: number;
  index: string;
  sink: string | null;
  anchor: MenuAnchor;
  returnTo: HTMLElement | null;
  fromButton: boolean;
}

/// Open the row menu of `index` (on `sink`'s cell, or the row's own) from its `⋯` button.
type OnMenu = (index: string, sink: string | null, button: HTMLElement) => void;

/// The sink cards, then the sinks × indexes matrix of one instance: what each sink found of each
/// index, its lane when it isn't written as usual, what waits and failed on the ingest side, the
/// index's state across sinks, and the reindex and reattach operations behind a per-instance
/// login. Viewing needs no login; while signed out the operations are shown locked and open the
/// login. The operations are in one menu (`RowMenu`), opened by a right-click on a row or its
/// cells' and its own `⋯`. Rows needing a look come first; with many indexes the settled ones fold
/// behind one line (`model/rows.ts`), a name filter narrows the rows, and a click on a sortable
/// header sorts them. A row highlights on hover and while focus is inside it, by CSS alone, so
/// neither re-renders it.
export function Matrix({ name, view }: { name: string; view: InstanceView }) {
  const { t } = useT();
  const session = useSession(name);
  const marks = useMarks(name);
  const [dialog, setDialog] = useState<Dialog>(null);
  const [filter, setFilter] = useState("");
  const [unfolded, setUnfolded] = useState(false);
  const [sort, setSort] = useState<Sort | null>(null);
  const [menu, setMenu] = useState<OpenMenu | null>(null);
  const openings = useRef(0);
  const table = useRef<HTMLTableElement>(null);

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
  const onMenu = useCallback<OnMenu>((index, sink, button) => {
    const serial = ++openings.current;
    setMenu((was) =>
      was?.returnTo === button
        ? null
        : { serial, index, sink, anchor: boxOf(button), returnTo: button, fromButton: true },
    );
  }, []);
  const closeMenu = useCallback(() => setMenu(null), []);
  const [shifts, setShifts] = useState(0);
  const menuShifted = useCallback(() => setShifts((n) => n + 1), []);
  const shownMark = (key: string) => (done.has(key) ? undefined : marks.get(key));
  const sending = (index: string) => (sink: string | null) =>
    shownMark(sink === null ? rowKey(index) : cellKey(index, sink))?.kind === "sending";
  const sectionsOf = (index: string, sink: string | null) => {
    const row = rows.find((row) => row.index === index);
    return row ? menuSections(row, sink, sending(index)) : [];
  };
  const menuShown = menu === null ? [] : sectionsOf(menu.index, menu.sink);
  // A menu whose operations went away on a poll is closed for good, so it can't come back on its
  // own when they return and take the focus from whatever has it then.
  const menuGone = menu !== null && menuShown.length === 0;
  useEffect(() => {
    if (!menuGone || menu === null) return;
    if (focusLost()) {
      if (menu.returnTo?.isConnected) menu.returnTo.focus({ preventScroll: true });
      else landOnRow(table.current, menu.index);
    }
    setMenu(null);
  }, [menuGone, menu]);
  // A row can be mounted anew or moved while its menu is open: the menu follows the `⋯` with its
  // key, or closes when none is left. Measured after each poll, change of the list or scroll the
  // page made on its own, before paint.
  useLayoutEffect(() => {
    if (menu === null || !menu.fromButton || menu.returnTo === null) return;
    const key = menuKey(menu.index, menu.sink);
    const next = followMenu(
      menu.returnTo,
      menu.anchor,
      (button) => button.isConnected,
      () => table.current?.querySelector<HTMLElement>(`[data-menu-key="${CSS.escape(key)}"]`) ?? null,
      boxOf,
      (box) => inSight(box, table.current),
    );
    if (next.kind === "stay") return;
    if (next.kind === "hidden") {
      if (focusLost()) next.button.focus({ preventScroll: true });
      setMenu(null);
      return;
    }
    if (next.kind === "close") {
      if (focusLost()) landOnRow(table.current, menu.index);
      setMenu(null);
      return;
    }
    setMenu({ ...menu, anchor: next.anchor, returnTo: next.button });
  }, [menu, rows, filter, sort, unfolded, shifts]);
  if (!matrix) return null;

  const send = (target: Target) => {
    setDialog(null);
    void operations.run(name, target, matrix.cells).then((answer) => {
      if (answer.kind === "signedOut") setDialog({ kind: "login", then: target });
    });
  };
  const { open, folded, matching, hidden } = arrange(rows, filter, sort);
  const sortBy = (key: SortKey) => setSort((was) => nextSort(was, key));
  const ask = (target: Target) => setDialog(signedIn ? { kind: "confirm", target } : { kind: "login", then: target });
  const onContextMenu = (event: MouseEvent<HTMLTableSectionElement>) => {
    if (!(event.target instanceof Element)) return;
    const index = event.target.closest("tr[data-index]")?.getAttribute("data-index");
    if (index === undefined || index === null) return;
    const sink = event.target.closest("td[data-sink]")?.getAttribute("data-sink") ?? null;
    if (sectionsOf(index, sink).length === 0) return;
    event.preventDefault();
    const focused = document.activeElement;
    setMenu({
      serial: ++openings.current,
      index,
      sink,
      anchor: { left: event.clientX, top: event.clientY, width: 0, height: 0 },
      returnTo: focused instanceof HTMLElement && focused !== document.body ? focused : null,
      fromButton: false,
    });
  };
  const rowView = (row: ListedRow, key: string) => (
    <MatrixRow
      key={key}
      instance={name}
      row={row}
      marks={[
        shownMark(rowKey(row.index)),
        ...row.cells.map((cell) => cell && shownMark(cellKey(row.index, cell.sink))),
      ]}
      onMenu={onMenu}
    />
  );

  return (
    <>
      <SinkCards columns={matrix.columns} />
      <section
        aria-labelledby="matrix-title"
        className={cn(span("full"), "min-w-0 rounded-lg border border-border bg-card p-4")}
      >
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
          className={cn("relative overflow-x-auto", stale && "opacity-60")} // colours: state fade
        >
          <table ref={table} className="w-full border-collapse text-sm">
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
                <th scope="col" className={cn(HEADER, "w-0")}>
                  <span className="sr-only">{t("matrix.operations")}</span>
                </th>
              </tr>
            </thead>
            <tbody onContextMenu={onContextMenu}>
              {bodyLines({ open, folded }, unfolded).map((line) =>
                line.row === null ? (
                  <tr key={line.key}>
                    <td colSpan={matrix.columns.length + 5} className="border-b border-border px-2 py-1">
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
                ) : (
                  rowView(line.row, line.key)
                ),
              )}
            </tbody>
          </table>
        </div>
        {menu !== null && menuShown.length > 0 && (
          <RowMenu
            key={menu.serial}
            sections={menuShown}
            label={
              menu.sink === null
                ? t("matrix.rowMenu", { index: menu.index })
                : t("matrix.cellMenu", { index: menu.index, sink: menu.sink })
            }
            anchor={menu.anchor}
            returnTo={menu.returnTo}
            locked={!signedIn}
            onPick={ask}
            onClose={closeMenu}
            onShift={menuShifted}
          />
        )}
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
  onMenu: OnMenu;
}

/// Re-rendered only when what the row shows changed (`sameRowView`): its signature or a mark. Its
/// highlight is CSS, and its menu lives in the matrix, so neither re-renders it.
const MatrixRow = memo(function MatrixRow({ instance, row, marks, onMenu }: RowProps) {
  const { t } = useT();
  const [rowMark, ...cellMarks] = marks;
  const flagged = row.standing === "red" || row.standing === "amber" ? row.standing : null;
  return (
    <tr data-index={row.index} className="align-top hover:bg-row-hover focus-within:bg-row-hover">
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
        </div>
        <MarkLine instance={instance} markKey={rowKey(row.index)} mark={rowMark ?? undefined} />
      </th>
      {row.cells.map((cell, i) => (
        <td key={cell?.sink ?? i} data-sink={cell?.sink} className={CELL}>
          {cell && <CellView instance={instance} cell={cell} mark={cellMarks[i] ?? undefined} onMenu={onMenu} />}
        </td>
      ))}
      <td className={cn(CELL, "whitespace-nowrap tabular-nums")}>
        {row.waiting ? <WaitingView waiting={row.waiting} /> : row.waitingReported ? <Zero /> : <NotReported />}
      </td>
      <td className={cn(CELL, "tabular-nums")}>
        {row.failures && row.failures.count > 0 ? <FailuresView failures={row.failures} /> : <Zero />}
      </td>
      <td className={cn(CELL, "whitespace-nowrap")}>
        {row.state !== null && <StateWord state={row.state} />}
        {row.backfill && <BackfillView detail={row.backfill} afterState={row.state !== null} />}
      </td>
      <td className={cn(CELL, "w-0")}>
        {row.reindexes && (
          <MenuButton
            label={t("matrix.rowMenu", { index: row.index })}
            menuKey={menuKey(row.index, null)}
            busy={rowMark?.kind === "sending"}
            onOpen={(button) => onMenu(row.index, null, button)}
          />
        )}
      </td>
    </tr>
  );
}, sameRowView);

/// A muted `0`, where nothing waits or failed.
function Zero() {
  const { lang } = useT();
  return <span className="text-muted-foreground">{zeroIn(lang)}</span>;
}

const ZEROS = new Map<string, string>();

/// `0` as `lang` writes it, formatted once per language.
function zeroIn(lang: string): string {
  let zero = ZEROS.get(lang);
  if (zero === undefined) {
    zero = new Intl.NumberFormat(lang).format(0);
    ZEROS.set(lang, zero);
  }
  return zero;
}

/// A muted dash, where the instance doesn't say the figure (an older flusso).
function NotReported() {
  const { t } = useT();
  return (
    <span className="text-muted-foreground" title={t("matrix.notReported")}>
      <span aria-hidden>–</span>
      <span className="sr-only">{t("matrix.notReported")}</span>
    </span>
  );
}

function CellView({
  instance,
  cell,
  mark,
  onMenu,
}: {
  instance: string;
  cell: Cell;
  mark: Mark | undefined;
  onMenu: OnMenu;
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
          <MenuButton
            label={t("matrix.cellMenu", { index: cell.index, sink: cell.sink })}
            menuKey={menuKey(cell.index, cell.sink)}
            busy={mark?.kind === "sending"}
            onOpen={(button) => onMenu(cell.index, cell.sink, button)}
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

/// A `⋯` opening the row menu (`RowMenu`), disabled while its operation is being sent. It renders
/// closed; the open menu sets its `aria-expanded` and `aria-controls`.
function MenuButton({
  label,
  menuKey,
  busy,
  onOpen,
}: {
  label: string;
  menuKey: string;
  busy: boolean;
  onOpen: (button: HTMLElement) => void;
}) {
  return (
    <Button
      data-menu-key={menuKey}
      variant="ghost"
      size="icon-xs"
      aria-label={label}
      aria-haspopup="menu"
      aria-expanded={false}
      disabled={busy}
      onClick={(event) => onOpen(event.currentTarget)}
    >
      <MoreHorizontal aria-hidden />
    </Button>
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

function boxOf(element: HTMLElement): MenuAnchor {
  const { left, top, width, height } = element.getBoundingClientRect();
  return { left, top, width, height };
}

/// Whether some of `box` lies inside the viewport and the part of the page that scrolls around `table`.
function inSight(box: MenuAnchor, table: HTMLTableElement | null): boolean {
  const view = table?.closest("main")?.getBoundingClientRect();
  const top = Math.max(0, view?.top ?? 0);
  const bottom = Math.min(window.innerHeight, view?.bottom ?? Infinity);
  return box.top + box.height > top && box.top < bottom;
}

/// Whether nothing holds the focus, or a menu does, which is about to go.
function focusLost(): boolean {
  const active = document.activeElement;
  return active === null || active === document.body || active.closest('[role="menu"]') !== null;
}

/// Focus `index`'s row, else the table: where a menu whose `⋯` is gone hands the focus. The row or
/// table takes the focus only until it moves on, so a click never focuses it.
function landOnRow(table: HTMLTableElement | null, index: string) {
  if (table === null) return;
  const row = table.querySelector<HTMLElement>(`tr[data-index="${CSS.escape(index)}"]`) ?? table;
  if (!row.hasAttribute("tabindex")) {
    row.tabIndex = -1;
    row.addEventListener("blur", () => row.removeAttribute("tabindex"), { once: true });
  }
  row.focus({ preventScroll: true });
}
