// One 1 s clock for every countdown and elapsed time on the page, so hundreds of them cost one
// timer: it starts with the first subscriber and stops with the last, and each subscriber
// re-renders only itself. The time is read when the clock ticks, never during a render.
//
//   function Ago({ since }: { since: number }) {
//     const { monotonic } = useSecondTick();
//     return <>{Math.floor((monotonic - since) / 1000)}s</>;
//   }

import { useSyncExternalStore } from "react";

/// The time at the last tick: `wall` from `Date.now()`, `monotonic` from `performance.now()`.
export interface Now {
  wall: number;
  monotonic: number;
}

const listeners = new Set<() => void>();
let now: Now = read();
let timer: ReturnType<typeof setInterval> | null = null;

function read(): Now {
  return { wall: Date.now(), monotonic: performance.now() };
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  if (timer === null) {
    now = read();
    timer = setInterval(() => {
      now = read();
      for (const notify of listeners) notify();
    }, 1000);
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0 && timer !== null) {
      clearInterval(timer);
      timer = null;
    }
  };
}

// While the clock is stopped the last tick grows old, and a first subscriber renders before its
// `subscribe` runs: it reads a fresh time instead, kept for a second so repeated reads agree.
function snapshot(): Now {
  if (timer === null && performance.now() - now.monotonic >= 1000) now = read();
  return now;
}

/// The time at the page clock's last tick, re-rendering the caller once a second while mounted.
export function useSecondTick(): Now {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}
