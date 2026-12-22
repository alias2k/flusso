/** Draws the strands wherever the layout has put the tables, the documents and the sinks. */
import type { Stop } from "../strands/strands";
import { SINKS, feeds, isSameFeed, lineOf, strandsThrough, type Feed, type Sink } from "./flow";
import { DOCUMENTS, TABLES } from "./lines";
import type { TableName, Tables } from "./model";
import { find } from "./print";

export type Colour = TableName | "document";

export interface Strand {
  /** Names the same strand across two layouts. */
  readonly key: string;
  readonly d: string;
  readonly element: SVGPathElement;
  readonly colour: Colour;
  /** The row it leaves, or `null` for a strand between a document and a sink. */
  readonly feed: Feed | null;
  readonly document: number;
  /** The panels at its ends, by `documentPanel` and `sinkPanel`. */
  readonly from: string | null;
  readonly to: string;
  readonly isLit: boolean;
}

export interface Drawing {
  readonly strands: readonly Strand[];
  readonly width: number;
  readonly height: number;
  readonly isStacked: boolean;
}

export function documentPanel(id: number): string {
  return `document/${id}`;
}

export function sinkPanel(sink: Sink): string {
  return `sink/${sink}`;
}

/** How far the last change has come. Its strands stay lit once it is through. */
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
  const strands = [
    ...drawn.flatMap((feed) => {
      const isLit = progress.isBuilt && progress.feeds.some((other) => isSameFeed(other, feed));
      const { table, row, document } = feed;
      return intoDocument(feed).map((d, index): Strand => {
        const key = `${table}/${row}/${document}/${index}`;
        const element = path(d, table, isLit);
        return { key, d, element, colour: table, feed, document, from: null, to: documentPanel(document), isLit };
      });
    }),
    ...DOCUMENTS.flatMap((document) => {
      const isLit = progress.sent.includes(document);
      const from = documentPanel(document);
      return SINKS.flatMap((sink) =>
        intoSink(document, sink).map((d, index): Strand => {
          const key = `${from}/${sink}/${index}`;
          const element = path(d, "document", isLit);
          return { key, d, element, colour: "document", feed: null, document, from, to: sinkPanel(sink), isLit };
        }),
      );
    }),
  ];
  find(canvas, "[data-strands]").replaceChildren(...strands.map(({ element }) => element));
  return { strands, width: frame.width, height: frame.height, isStacked };
}

function path(d: string, colour: Colour, isLit: boolean): SVGPathElement {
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
