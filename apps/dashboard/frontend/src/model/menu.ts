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
// - An open menu follows the `⋯` it was opened from (`followMenu`): a row re-rendered elsewhere, or
//   mounted anew, still carries the same key (`menuKey`), so the menu moves with it and hands it
//   its state; a `⋯` gone from the page, or moved out of sight, closes the menu.
//
//   const sections = menuSections(row, "primary", (sink) => sending.has(sink));
//   // [{ kind: "cell", title: "primary", items: [...] }, { kind: "row", title: "orders", items: [...] }]

import { cellKey, cellOperations } from "./matrix.ts";
import { rowKey, type Target } from "./operation.ts";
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

/// A box in viewport pixels: a `⋯` button's, or the pointer of a right-click (no size).
export interface MenuAnchor {
  left: number;
  top: number;
  width: number;
  height: number;
}

/// The key a `⋯` carries in the page: its row's (`sink` null) or its cell's.
export function menuKey(index: string, sink: string | null): string {
  return sink === null ? rowKey(index) : cellKey(index, sink);
}

/// What an open menu does after a render: stay, move to its `⋯` where it is now (another element
/// when its row was mounted anew), close when no `⋯` with its key is left, or close onto its `⋯`
/// when that is out of sight (`hidden`), so no key acts on a row the reader can't see.
export type Follow<E> =
  | { kind: "stay" }
  | { kind: "move"; button: E; anchor: MenuAnchor }
  | { kind: "close" }
  | { kind: "hidden"; button: E };

/// Where the menu opened from `button` at `anchor` goes now: `find` looks its key up in the page,
/// `box` measures a button, `seen` tells whether a box is in sight.
export function followMenu<E>(
  button: E,
  anchor: MenuAnchor,
  connected: (button: E) => boolean,
  find: () => E | null,
  box: (button: E) => MenuAnchor,
  seen: (box: MenuAnchor) => boolean,
): Follow<E> {
  const live = connected(button) ? button : find();
  if (live === null) return { kind: "close" };
  const now = box(live);
  if (!seen(now)) return { kind: "hidden", button: live };
  if (live === button && sameBox(now, anchor)) return { kind: "stay" };
  return { kind: "move", button: live, anchor: now };
}

function sameBox(a: MenuAnchor, b: MenuAnchor): boolean {
  return (
    Math.abs(a.left - b.left) < 0.5 &&
    Math.abs(a.top - b.top) < 0.5 &&
    Math.abs(a.width - b.width) < 0.5 &&
    Math.abs(a.height - b.height) < 0.5
  );
}
