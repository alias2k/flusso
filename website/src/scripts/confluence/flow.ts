/** The strands of the demo: one bundle from every row into the document it feeds, and one from every document into every sink. */
import { bundle, path, type Stop } from "../strands/strands.ts";
import type { Change, TableName, Tables } from "./model.ts";

export const SINKS = ["primary", "backup", "stdout"] as const;
export type Sink = (typeof SINKS)[number];

/** A row and the document that reads it. */
export interface Feed {
  readonly table: TableName;
  readonly row: number;
  readonly document: number;
}

const STRANDS = 4;
const AT_SOURCE = 9;
/** The other way round from the source, so the strands of a bundle cross on their way. */
const AT_TARGET = -11;

export function feeds(tables: Tables): Feed[] {
  return [
    ...tables.users.map(({ id }): Feed => ({ table: "users", row: id, document: id })),
    ...tables.addresses.map(({ id, userId }): Feed => ({ table: "addresses", row: id, document: userId })),
    ...tables.orders.map(({ id, userId }): Feed => ({ table: "orders", row: id, document: userId })),
  ];
}

/** The feeds a change travels on: the changed row into every document it reaches. */
export function reachedFeeds(change: Change, documents: readonly number[]): Feed[] {
  const row = (change.after ?? change.before)?.id;
  return row === undefined ? [] : documents.map((document) => ({ table: change.table, row, document }));
}

export function isSameFeed(one: Feed, other: Feed): boolean {
  return one.table === other.table && one.row === other.row && one.document === other.document;
}

/** The line of the document a row shows up in. */
export function lineOf({ table, row }: Feed): string {
  switch (table) {
    case "users":
      return "fullName";
    case "addresses":
      return "addresses";
    case "orders":
      return `order.${row}`;
  }
}

/** One bundle of strands through a list of stops, as SVG paths. */
export function strandsThrough(stops: readonly Stop[]): string[] {
  const bands = stops.map((stop, index) => ({ ...stop, spread: index === 0 ? AT_SOURCE : AT_TARGET }));
  return bundle(bands, STRANDS).map(path);
}
