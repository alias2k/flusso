/** Runs the demo: commits a change, sends it into the documents it reaches, and sends each rebuilt document to every sink. */
import { splashAt } from "../current/splash";
import { motionIsReduced, onMotionChange, whileVisible } from "../motion";
import { ACTIONS, commitFor, type Action, type ActionLabel } from "./actions";
import { documentPanel, draw, sinkPanel, type Drawing, type Progress, type Strand } from "./drawing";
import { SINKS, isSameFeed, reachedFeeds, type Feed } from "./flow";
import { DOCUMENTS, TABLES } from "./lines";
import { START, apply, resolve, type Change, type Tables } from "./model";
import { clearMarks, find, printActions, printDocument, printTable } from "./print";
import { water } from "./water";

interface Words {
  readonly actions: Record<ActionLabel, string>;
  readonly outcome: Record<"one" | "moved" | "none" | "reset", string>;
}

/** One leg of a change's way: the droplets on it, and what the page shows once they are in. */
interface Leg {
  readonly release: (arrived: () => void) => void;
  readonly arrive: () => void;
}

const DROPLETS = 52;
const AT_REST: Progress = { feeds: [], isBuilt: false, sent: [] };

export function start(root: HTMLElement): void {
  const stage = find(root, "[data-stage]");
  const outcome = find(root, "[data-outcome]");
  const words = JSON.parse(find(root, "[data-words]").textContent ?? "") as Words;
  const buttons = new Map(ACTIONS.map((action) => [action, find(root, `[data-action="${action}"]`)]));

  let tables = START;
  let progress = AT_REST;
  let drawing: Drawing;
  let ahead: Leg[] = [];

  const canvas = root.querySelector<HTMLCanvasElement>("canvas[data-water]");
  const panels = new Map([
    ...DOCUMENTS.map((id) => [documentPanel(id), find(stage, `[data-document="${id}"]`)] as const),
    ...SINKS.map((sink) => [sinkPanel(sink), find(stage, `[data-sink="${sink}"]`)] as const),
  ]);
  const current = canvas && water(canvas, panels);

  const redraw = (next: Progress): void => {
    progress = next;
    // A panel in recoil would be measured where the spring has it.
    current?.settle();
    drawing = draw(stage, tables, progress);
    current?.lay(drawing.strands, drawing);
  };
  redraw(progress);

  const isMoving = (): boolean => current?.isRunning() ?? false;

  /** Ends the change on its way, if any: every leg it still had ahead arrives at once. */
  const land = (): void => {
    const legs = ahead;
    ahead = [];
    current?.drain();
    for (const leg of legs) leg.arrive();
  };

  const travel = (): void => {
    const [leg] = ahead;
    if (!leg) return;
    leg.release(() => {
      ahead = ahead.slice(1);
      leg.arrive();
      travel();
    });
  };

  const commit = (action: Action): void => {
    const { change } = commitFor(action, tables);
    if (!change) return;
    land();
    const before = tables;
    const reached = resolve(change);
    tables = apply(tables, change);
    clearMarks(stage);
    printTable(stage, change.table, before, tables);
    printActions(buttons, tables, words.actions);
    outcome.textContent = "";
    const changed = reachedFeeds(change, reached);
    redraw({ feeds: changed, isBuilt: false, sent: [] });
    const row = find(stage, `[data-table="${change.table}"]`);
    splashAt(row.querySelector(".changed") ?? row, 2, `--stream-${change.table}`);

    const isRead = reached.length > 0;
    const releaseAlong = (isOn: (strand: Strand) => boolean, count: number, arrived: () => void): void => {
      const keys = new Set(drawing.strands.filter(isOn).map(({ key }) => key));
      current?.release(keys, count, !isRead, arrived);
    };

    const rebuild: Leg = {
      release: (arrived) => {
        // A change no document reads leaves its row all the same, and gets no further.
        const leaving = isRead ? changed : drawing.strands.flatMap(({ feed }) => feed ?? []).filter(isRowOf(change));
        releaseAlong(isAmong(leaving), DROPLETS, arrived);
      },
      arrive: () => {
        for (const user of reached) printDocument(stage, before, tables, user);
        redraw({ feeds: changed, isBuilt: true, sent: [] });
        if (isMoving()) for (const user of reached) splashAt(find(stage, `[data-document="${user}"]`), 1.6);
      },
    };
    const deliver: Leg = {
      release: (arrived) =>
        releaseAlong(({ feed, document }) => feed === null && reached.includes(document), DROPLETS, arrived),
      arrive: () => {
        for (const user of reached) markLandings(stage, user);
        redraw({ feeds: changed, isBuilt: true, sent: reached });
        outcome.textContent = outcomeOf(reached, words);
      },
    };
    ahead = [rebuild, deliver];
    if (isMoving()) travel();
    else land();
  };

  for (const [action, button] of buttons) button.addEventListener("click", () => commit(action));
  find(root, "[data-reset]").addEventListener("click", () => {
    land();
    tables = START;
    clearMarks(stage);
    for (const table of TABLES) printTable(stage, table, START, START);
    for (const user of DOCUMENTS) printDocument(stage, START, START, user);
    printActions(buttons, tables, words.actions);
    redraw(AT_REST);
    outcome.textContent = words.outcome.reset;
  });

  new ResizeObserver(() => redraw(progress)).observe(stage);

  let isVisible = false;
  const flow = (): void => {
    const moves = isVisible && !motionIsReduced();
    stage.classList.toggle("live", current !== null && !motionIsReduced());
    if (moves) current?.start();
    else {
      current?.stop();
      land();
    }
  };
  const see = (next: boolean) => (): void => {
    isVisible = next;
    flow();
  };
  whileVisible(stage, see(true), see(false));
  onMotionChange(flow);

  if (!current) return;
  let origin = { x: 0, y: 0 };
  let pointer: { readonly x: number; readonly y: number } | null = null;
  stage.addEventListener("pointerenter", () => {
    const box = stage.getBoundingClientRect();
    origin = { x: box.left + scrollX, y: box.top + scrollY };
    pointer = null;
  });
  stage.addEventListener("pointermove", ({ pageX, pageY }) => {
    const next = { x: pageX - origin.x, y: pageY - origin.y };
    if (pointer) current.pluck(pointer, next);
    pointer = next;
  });
  stage.addEventListener("pointerover", ({ target }) => {
    const row = rowOf(target);
    row?.classList.toggle("ready", actionOn(row, tables) !== undefined);
    current.light(strandsOf(target));
  });
  stage.addEventListener("pointerleave", () => current.light(() => false));
  stage.addEventListener("click", ({ target }) => {
    const row = rowOf(target);
    const action = row && actionOn(row, tables);
    if (action && getSelection()?.isCollapsed !== false) commit(action);
  });

  // A button shows the strands its change would take, for a visitor on the keyboard too.
  for (const [action, button] of buttons) {
    const show = (): void => {
      const { change } = commitFor(action, tables);
      const taken = change ? reachedFeeds(change, resolve(change)) : [];
      current.light(isAmong(taken));
    };
    const hide = (): void => current.light(() => false);
    button.addEventListener("pointerenter", show);
    button.addEventListener("focus", show);
    button.addEventListener("pointerleave", hide);
    button.addEventListener("blur", hide);
  }
}

function outcomeOf(reached: readonly number[], { outcome }: Words): string {
  if (reached.length === 0) return outcome.none;
  if (reached.length > 1) return outcome.moved;
  return outcome.one.replace("{documents}", `users/${reached[0]}`);
}

function isAmong(feeds: readonly Feed[]): (strand: Strand) => boolean {
  return ({ feed }) => feed !== null && feeds.some((other) => isSameFeed(other, feed));
}

function isRowOf(change: Change): (feed: Feed) => boolean {
  const id = (change.after ?? change.before)?.id;
  return ({ table, row }) => table === change.table && row === id;
}

function rowOf(target: EventTarget | null): HTMLElement | null {
  return target instanceof Element ? target.closest<HTMLElement>("[data-row]") : null;
}

function actionOn(row: HTMLElement, tables: Tables): Action | undefined {
  const table = row.closest<HTMLElement>("[data-table]")?.dataset["table"];
  return ACTIONS.find((action) => {
    const { change } = commitFor(action, tables);
    return change?.before && change.table === table && `${change.before.id}` === row.dataset["row"];
  });
}

/** The strands of whatever the pointer is on: a row's own, or everything in and out of a document or a sink. */
function strandsOf(target: EventTarget | null): (strand: Strand) => boolean {
  if (!(target instanceof Element)) return () => false;
  const row = target.closest<HTMLElement>("[data-row]");
  const table = target.closest<HTMLElement>("[data-table]")?.dataset["table"];
  if (row) return ({ feed }) => feed?.table === table && `${feed?.row}` === row.dataset["row"];
  const document = target.closest<HTMLElement>("[data-document]")?.dataset["document"];
  if (document) return (strand) => `${strand.document}` === document;
  const sink = target.closest<HTMLElement>("[data-sink]")?.dataset["sink"];
  return ({ to }) => sink !== undefined && to === `sink/${sink}`;
}

function markLandings(stage: HTMLElement, document: number): void {
  for (const landing of stage.querySelectorAll(`[data-landing="${document}"]`)) landing.classList.add("changed");
}
