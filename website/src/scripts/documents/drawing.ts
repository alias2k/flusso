/** Draws the strands wherever the layout has put the tables, the documents and the sinks, and sends packets along them. */
import type { Stop } from "../strands/strands";
import { SINKS, feeds, isSameFeed, lineOf, strandsThrough, type Feed, type Sink } from "./flow";
import { DOCUMENTS, TABLES } from "./lines";
import type { TableName, Tables } from "./model";
import { find } from "./print";

export interface Drawing {
  readonly intoDocument: (feed: Feed) => readonly string[];
  readonly intoSink: (document: number, sink: Sink) => readonly string[];
}

/** How far the last change has come. Its strands stay lit once its packets are through. */
export interface Progress {
  readonly feeds: readonly Feed[];
  readonly isBuilt: boolean;
  /** The documents every sink has. */
  readonly sent: readonly number[];
}

interface Box {
  readonly start: number;
  readonly end: number;
  readonly low: number;
  readonly high: number;
}

/** A box along the way the data runs: left to right, or top to bottom once the page stacks. */
type Measure = (element: Element) => Box;

const SVG = "http://www.w3.org/2000/svg";
const LINE = 20;
/** Where each table's strands leave on a stacked page, as shares of the width. */
const LEAVES: Record<TableName, number> = { users: 0.14, orders: 0.46, addresses: 0.84 };
const ROW_GAP = 14;
/** On a stacked page the second document's strands pass behind the first, clear of the first one's own. */
const ENTERS = [0.4, 0.72] as const;
const LEAVES_DOCUMENT = [0.24, 0.6] as const;

export function draw(stage: HTMLElement, tables: Tables, progress: Progress): Drawing {
  const frame = stage.getBoundingClientRect();
  const upstream = find(stage, "[data-upstream]");
  const downstream = find(stage, "[data-downstream]");
  const isStacked = downstream.getBoundingClientRect().top >= upstream.getBoundingClientRect().bottom;
  const measure: Measure = (element) => {
    const { left, right, top, bottom } = element.getBoundingClientRect();
    return isStacked
      ? { start: top - frame.top, end: bottom - frame.top, low: left - frame.left, high: right - frame.left }
      : { start: left - frame.left, end: right - frame.left, low: top - frame.top, high: bottom - frame.top };
  };
  const from = measure(upstream);
  const to = measure(downstream);
  // Stacked, a caption stands between the strands and what they feed: they end above it.
  const aboveDocuments = measure(find(stage, "[data-documents]")).start;
  const aboveSinks = measure(find(stage, "[data-delivery]")).start;

  // A deleted row leaves an empty one behind, and its strands start there.
  const leavesTable = ({ table, row }: Feed): Stop => {
    if (isStacked) return { x: from.end, y: frame.width * LEAVES[table] + (row % 4) * ROW_GAP - ROW_GAP };
    const panel = find(stage, `[data-table="${table}"]`);
    const spot = measure(panel.querySelector(`[data-row="${row}"]`) ?? find(panel, "tbody tr:not([data-row])"));
    return { x: measure(panel).end, y: middle(spot) };
  };
  const intoDocument = (feed: Feed): string[] => {
    const panel = find(stage, `[data-document="${feed.document}"]`);
    const box = measure(panel);
    if (isStacked) {
      const y = share(box, pick(ENTERS, feed.document)) + (feed.row % 4) * 5 + TABLES.indexOf(feed.table) * 12;
      const stops = [leavesTable(feed), { x: aboveDocuments, y }];
      return strandsThrough(box.start > to.start ? [...stops, { x: box.start, y }] : stops);
    }
    const line = panel.querySelector(`[data-line="${lineOf(feed)}"]`) ?? find(panel, '[data-line="orders"]');
    return strandsThrough([leavesTable(feed), { x: box.start, y: measure(line).low + LINE / 2 }]);
  };
  const intoSink = (document: number, sink: Sink): string[] => {
    const box = measure(find(stage, `[data-document="${document}"]`));
    const card = find(stage, `[data-sink="${sink}"]`);
    const landing = measure(find(card, `[data-landing="${document}"]`));
    if (!isStacked) {
      return strandsThrough([
        { x: box.end, y: middle(box) },
        { x: measure(card).start, y: middle(landing) },
      ]);
    }
    const y = share(box, pick(LEAVES_DOCUMENT, document));
    const across = share(measure(card), document === DOCUMENTS[0] ? 0.35 : 0.65);
    const stops = [
      { x: to.end, y },
      { x: aboveSinks, y: across },
    ];
    return strandsThrough(box.end < to.end ? [{ x: box.end, y }, ...stops] : stops);
  };

  const canvas = find(stage, "[data-flow]");
  canvas.setAttribute("viewBox", `0 0 ${frame.width} ${frame.height}`);
  // On a stacked page the whole drawing is flipped over its diagonal, so left to right becomes top to bottom.
  if (isStacked) find(canvas, "g").setAttribute("transform", "matrix(0 1 1 0 0 0)");
  else find(canvas, "g").removeAttribute("transform");
  for (const gradient of canvas.querySelectorAll("linearGradient")) {
    gradient.setAttribute("x1", `${from.end}`);
    gradient.setAttribute("x2", `${isStacked ? aboveDocuments : to.start}`);
  }

  const drawn = [
    ...feeds(tables),
    ...progress.feeds.filter((feed) => !feeds(tables).some((own) => isSameFeed(own, feed))),
  ];
  find(canvas, "[data-strands]").replaceChildren(
    ...drawn.flatMap((feed) =>
      intoDocument(feed).map((d) =>
        strand(d, feed.table, progress.isBuilt && progress.feeds.some((other) => isSameFeed(other, feed))),
      ),
    ),
    ...DOCUMENTS.flatMap((id) =>
      SINKS.flatMap((sink) => intoSink(id, sink).map((d) => strand(d, "document", progress.sent.includes(id)))),
    ),
  );
  return { intoDocument, intoSink };
}

export type Colour = TableName | "document";

interface Run {
  readonly duration: number;
  readonly delay?: number;
  /** How far along the strand the packet gets before it fades: 1 is all the way. */
  readonly reach?: number;
}

const PACKET = 18;

/** One bright packet along a strand. It removes itself when it is done or cancelled. */
export function send(
  stage: HTMLElement,
  d: string,
  colour: Colour,
  { duration, delay = 0, reach = 1 }: Run,
): Animation {
  const packet = strand(d, colour, false);
  packet.classList.replace("strand", "packet");
  find(stage, "[data-packets]").append(packet);
  const length = packet.getTotalLength();
  packet.style.strokeDasharray = `${PACKET} ${length + PACKET}`;
  const stopsShort = reach < 1;
  const animation = packet.animate(
    [
      { strokeDashoffset: PACKET, opacity: 1 },
      { opacity: 1, offset: 0.75 },
      { strokeDashoffset: -length * reach, opacity: stopsShort ? 0 : 1 },
    ],
    { duration, delay, easing: stopsShort ? "ease-out" : "cubic-bezier(0.5, 0.05, 0.4, 1)", fill: "both" },
  );
  const remove = (): void => packet.remove();
  animation.finished.then(remove, remove);
  return animation;
}

function strand(d: string, colour: Colour, isLit: boolean): SVGPathElement {
  const element = document.createElementNS(SVG, "path");
  element.setAttribute("d", d);
  element.setAttribute("class", isLit ? "strand lit" : "strand");
  element.dataset["colour"] = colour;
  return element;
}

function pick(shares: readonly [number, number], document: number): number {
  return document === DOCUMENTS[0] ? shares[0] : shares[1];
}

function middle({ low, high }: Box): number {
  return (low + high) / 2;
}

function share({ low, high }: Box, along: number): number {
  return low + (high - low) * along;
}
