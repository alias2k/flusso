/**
 * The site's one picture of data on the move: a strand is a hairline that carries packets from left to right. Strands
 * from several tables braid into one bundle of documents, and the bundle fans out to the sinks.
 *
 * A strand is a list of stops joined by S-curves that leave and enter each stop level. `path` writes it as SVG for the
 * drawings made at build time, and `point` reads the same curve for the canvas, so the two always line up.
 */
export interface Stop {
  readonly x: number;
  readonly y: number;
}

/** A band of strands at one `x`: where its middle is, and how far apart its outermost strands are. */
export interface Band extends Stop {
  readonly spread: number;
}

/** Where strand `index` of `count` sits in a band. */
export function within(band: Band, index: number, count: number): Stop {
  const across = count > 1 ? index / (count - 1) - 0.5 : 0;
  return { x: band.x, y: band.y + across * band.spread };
}

/** The strands of one bundle through a series of bands, keeping their order all the way. */
export function bundle(bands: readonly Band[], count: number): Stop[][] {
  return Array.from({ length: count }, (_, index) => bands.map((band) => within(band, index, count)));
}

/** The strand as an SVG path. */
export function path(stops: readonly Stop[]): string {
  return stops
    .map(({ x, y }, index) => {
      const from = stops[index - 1];
      if (!from) return `M${short(x)} ${short(y)}`;
      const middle = short((from.x + x) / 2);
      return `C${middle} ${short(from.y)} ${middle} ${short(y)} ${short(x)} ${short(y)}`;
    })
    .join("");
}

/** The point `along` (0 to 1) the curve between two stops. */
export function point(from: Stop, to: Stop, along: number): Stop {
  const back = 1 - along;
  const eased = along * along * (3 - 2 * along);
  const level = along ** 3 + 1.5 * back * along;
  return { x: from.x + (to.x - from.x) * level, y: from.y + (to.y - from.y) * eased };
}

function short(value: number): string {
  return String(Math.round(value * 10) / 10);
}
