/** The one frame loop of the floating parts. It runs while something moves and stops when all of it is at rest. */

/** Moves its part on and says whether it still has somewhere to go. */
export type Mover = (seconds: number, now: number) => boolean;

/** A frame after a pause counts as this much, so nothing leaps after the tab was in the background. */
const LONGEST_FRAME = 1 / 30;

const moving = new Set<Mover>();
let frame = 0;
let before = 0;

function tick(now: number): void {
  const seconds = Math.min(LONGEST_FRAME, Math.max(0, (now - before) / 1000));
  before = now;
  for (const move of moving) if (!move(seconds, now)) moving.delete(move);
  frame = moving.size > 0 ? requestAnimationFrame(tick) : 0;
}

export function wake(mover: Mover): void {
  moving.add(mover);
  if (frame !== 0) return;
  before = performance.now();
  frame = requestAnimationFrame(tick);
}

export function sleep(mover: Mover): void {
  moving.delete(mover);
}
