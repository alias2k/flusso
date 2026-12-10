// The page's column, and the page grid's columns and spans, in one place. The header and the page
// share `PAGE_COLUMN`, so their edges line up. `PageGrid` lays the grid out, and every block on it
// takes its place with `span`. 12 columns at `lg`, 2 at `md`, 1 on a phone, `gap-4`.
//
//   <div className={cn(PAGE_COLUMN, "py-4")}>…</div>
//   <section className={cn(span("half"), "rounded-lg border p-4")}>…</section>

/// The one column the header's content and the page's are centred in: at most `page` wide
/// (`index.css`), the whole width below that.
export const PAGE_COLUMN = "mx-auto w-full max-w-page px-4 lg:px-6";

/// How many of the page's columns a block takes: the whole width, half (a chart) or a quarter (a
/// sink card). Below `lg` a half and a quarter take one of two columns, and on a phone every block
/// takes the one column.
export type Span = "full" | "half" | "quarter";

/// The page grid's own classes.
export const PAGE_GRID = "grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-12";

const SPAN: Record<Span, string> = {
  full: "col-span-full",
  half: "lg:col-span-6",
  quarter: "lg:col-span-3",
};

/// The classes placing a block on the page grid.
export function span(of: Span): string {
  return SPAN[of];
}
