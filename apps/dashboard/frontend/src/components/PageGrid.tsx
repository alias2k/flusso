import type { ReactNode } from "react";
import { PAGE_GRID } from "./grid";

/// The page's one grid (`grid.ts`). Every block of the page is a cell of it, placed with `span`; a
/// block lining its own parts up with the page's columns makes itself a `grid-cols-subgrid` of it.
export function PageGrid({ children }: { children: ReactNode }) {
  return <div className={PAGE_GRID}>{children}</div>;
}
