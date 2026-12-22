/** Runs the demo: commits a change, sends it into the documents it reaches, and sends each rebuilt document to every sink. */
import { motionIsReduced, whileVisible } from "../motion";
import { ACTIONS, commitFor, type Action, type ActionLabel } from "./actions";
import { draw, send, type Drawing, type Progress } from "./drawing";
import { SINKS, reachedFeeds, type Feed } from "./flow";
import { DOCUMENTS, TABLES } from "./lines";
import { START, apply, resolve, type Change } from "./model";
import { clearMarks, find, printActions, printDocument, printTable } from "./print";

interface Words {
  readonly actions: Record<ActionLabel, string>;
  readonly outcome: Record<"one" | "moved" | "none" | "reset", string>;
}

/** One leg of a change's way: the packets on it, and what the page shows once they are in. */
interface Leg {
  readonly packets: () => Animation[];
  readonly arrive: () => void;
}

const INTO_DOCUMENT = 950;
const INTO_SINK = 900;
const STOP_SHORT = 900;
const STAGGER = 70;
const AT_REST: Progress = { feeds: [], isBuilt: false, sent: [] };

export function start(root: HTMLElement): void {
  const stage = find(root, "[data-stage]");
  const outcome = find(root, "[data-outcome]");
  const words = JSON.parse(find(root, "[data-words]").textContent ?? "") as Words;
  const buttons = new Map(ACTIONS.map((action) => [action, find(root, `[data-action="${action}"]`)]));

  let tables = START;
  let progress = AT_REST;
  let drawing = draw(stage, tables, progress);
  let ahead: Leg[] = [];
  let travelling: Animation[] = [];

  const redraw = (next: Progress): void => {
    progress = next;
    drawing = draw(stage, tables, progress);
  };

  /** Ends the change on its way, if any: every leg it still had ahead arrives at once. */
  const land = (): void => {
    const legs = ahead;
    ahead = [];
    for (const animation of travelling) animation.cancel();
    travelling = [];
    for (const leg of legs) leg.arrive();
  };

  const travel = (): void => {
    const [leg] = ahead;
    if (!leg) return;
    travelling = leg.packets();
    const mine = travelling;
    void Promise.all(mine.map((animation) => animation.finished)).then(
      () => {
        if (travelling !== mine) return;
        ahead = ahead.slice(1);
        leg.arrive();
        travel();
      },
      () => undefined,
    );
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

    const rebuild: Leg = {
      packets: () => intoDocuments(stage, drawing, change, changed),
      arrive: () => {
        for (const user of reached) printDocument(stage, before, tables, user);
        redraw({ feeds: changed, isBuilt: true, sent: [] });
      },
    };
    const deliver: Leg = {
      packets: () => intoSinks(stage, drawing, reached),
      arrive: () => {
        for (const user of reached) markLandings(stage, user);
        redraw({ feeds: changed, isBuilt: true, sent: reached });
        outcome.textContent = outcomeOf(reached, words);
      },
    };
    ahead = [rebuild, deliver];
    if (motionIsReduced()) land();
    else travel();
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
  whileVisible(stage, () => undefined, land);
}

function outcomeOf(reached: readonly number[], { outcome }: Words): string {
  if (reached.length === 0) return outcome.none;
  if (reached.length > 1) return outcome.moved;
  return outcome.one.replace("{documents}", `users/${reached[0]}`);
}

function intoDocuments(stage: HTMLElement, drawing: Drawing, change: Change, changed: readonly Feed[]): Animation[] {
  if (changed.length === 0) return stopShort(stage, drawing, change);
  return changed.flatMap((feed) =>
    drawing
      .intoDocument(feed)
      .map((d, index) => send(stage, d, feed.table, { duration: INTO_DOCUMENT, delay: index * STAGGER })),
  );
}

/** The packets of a change no document reads: they fade out before they reach one. */
function stopShort(stage: HTMLElement, drawing: Drawing, change: Change): Animation[] {
  return reachedFeeds(change, [1]).flatMap((feed) =>
    drawing
      .intoDocument(feed)
      .map((d, index) => send(stage, d, feed.table, { duration: STOP_SHORT, delay: index * STAGGER, reach: 0.4 })),
  );
}

/** One packet per rebuilt document to every sink, all of them at once. */
function intoSinks(stage: HTMLElement, drawing: Drawing, reached: readonly number[]): Animation[] {
  return reached.flatMap((id) =>
    SINKS.flatMap((sink) =>
      drawing
        .intoSink(id, sink)
        .slice(1, 2)
        .map((d) => send(stage, d, "document", { duration: INTO_SINK })),
    ),
  );
}

function markLandings(stage: HTMLElement, document: number): void {
  for (const landing of stage.querySelectorAll(`[data-landing="${document}"]`)) landing.classList.add("changed");
}
