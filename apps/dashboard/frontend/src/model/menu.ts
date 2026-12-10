// What a matrix row's menu offers. One menu answers both ways of asking: a right-click anywhere on
// the row, or a `⋯` button (a sink cell's, or the row's own in the last column).
//
// - Asked on a sink cell (`sink` set), the menu holds that cell's section, headed by the sink's
//   name, then the row's section, headed by the index's name. Asked anywhere else on the row, it
//   holds the row's section alone.
// - A cell section lists the cell's operations (`cellOperations`); the row section offers a reindex
//   on every sink when some cell does (`ListedRow.reindexes`).
// - A section whose target has an operation being sent offers nothing, as its `⋯` is disabled.
// - A section with nothing in it is left out. With no section at all there is no menu, and a
//   right-click gets the browser's own.
//
//   const sections = menuSections(row, "primary", (sink) => sending.has(sink));
//   // [{ kind: "cell", title: "primary", items: [...] }, { kind: "row", title: "orders", items: [...] }]

import { cellOperations } from "./matrix.ts";
import type { Target } from "./operation.ts";
import type { ListedRow } from "./rows.ts";

/// One section of the menu: a cell's (headed by its sink) or the row's (headed by its index).
export interface MenuSection {
  kind: "cell" | "row";
  title: string;
  /// The operations offered, each as the target it would be asked for.
  items: Target[];
}

/// The menu's sections for `row`, asked on `sink`'s cell or (`null`) elsewhere on the row, in the
/// order shown. `sending` tells whether an operation is being sent for a sink's cell or (`null`)
/// for the row.
export function menuSections(
  row: Pick<ListedRow, "index" | "cells" | "reindexes">,
  sink: string | null,
  sending: (sink: string | null) => boolean,
): MenuSection[] {
  const sections: MenuSection[] = [];
  if (sink !== null && !sending(sink)) {
    const cell = row.cells.find((cell) => cell?.sink === sink) ?? undefined;
    const items = cellOperations(cell).map((op) => ({ op, index: row.index, sink }));
    if (items.length > 0) sections.push({ kind: "cell", title: sink, items });
  }
  if (row.reindexes && !sending(null)) {
    sections.push({ kind: "row", title: row.index, items: [{ op: "reindex", index: row.index, sink: null }] });
  }
  return sections;
}
