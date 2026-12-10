// The poll loops: one per instance, outside React, each with its own rolling window.
//
// The selected instance is polled every 2 s, the others every 10 s. A loop waits for its
// `/status` answer before scheduling the next poll, so one slow instance never stacks requests.
//
// Beside a `/status` poll of the selected instance, `/metrics` is asked once no earlier `/metrics`
// request of that instance is still out. It never holds the status back: the status lands as soon
// as it answers, and the `/metrics` answer (`MetricsPoll`, the text dropped) is put on that poll's
// sample when it arrives, and kept as the view's latest. A failed one shows on the charts alone,
// never in the instance's health.
// While the tab is hidden nothing is polled; on return every instance is polled at once.
//
// Components subscribe to one instance (`useInstance`) and get a new `InstanceView` only when that
// instance's `/status` or `/metrics` answer lands, so an answer re-renders that instance's dot and
// page, nothing else.
//
// A loop outlives any answer: one that isn't a `/status` document as flusso writes it shows as
// `unreadable`, and the next poll is scheduled as usual.

import { useCallback, useSyncExternalStore } from "react";
import { health, type Health, type Level } from "./model/health.ts";
import { parseFlushDurations, type MetricsPoll } from "./model/metrics.ts";
import { readStatus } from "./model/read.ts";
import type { Poll } from "./model/status.ts";
import { RollingWindow, type Sample } from "./model/window.ts";

export const SELECTED_EVERY_MS = 2000;
export const OTHERS_EVERY_MS = 10_000;
const REQUEST_TIMEOUT_MS = 5000;

/// What the UI shows of one instance, replaced as a whole on every poll.
export interface InstanceView {
  poll: Poll;
  health: Health;
  window: RollingWindow;
  /// The latest `/metrics` answer, absent until one arrived.
  metrics?: MetricsPoll;
}

interface Loop {
  view: InstanceView;
  listeners: Set<() => void>;
  timer: ReturnType<typeof setTimeout> | null;
  request: AbortController | null;
  metricsRequest: AbortController | null;
}

/// One poll: the sample its `/status` answer landed as, and its `/metrics` answer, whichever
/// comes first.
interface Round {
  sample?: Sample;
  metrics?: MetricsPoll;
}

/// Every instance's poll loop.
export class Monitor {
  private readonly loops = new Map<string, Loop>();
  private selected: string | null = null;
  private running = false;

  constructor(names: readonly string[]) {
    for (const name of names) {
      this.loops.set(name, {
        view: {
          poll: { kind: "waiting" },
          health: health({ kind: "waiting" }, []),
          window: new RollingWindow(),
        },
        listeners: new Set(),
        timer: null,
        request: null,
        metricsRequest: null,
      });
    }
  }

  /// Start polling every instance, and follow the tab's visibility.
  start(): void {
    if (this.running) return;
    this.running = true;
    document.addEventListener("visibilitychange", this.onVisibility);
    if (!document.hidden) this.pollAll();
  }

  /// Stop every loop and drop the requests in flight.
  stop(): void {
    this.running = false;
    document.removeEventListener("visibilitychange", this.onVisibility);
    for (const loop of this.loops.values()) {
      this.clearTimer(loop);
      loop.request?.abort();
      loop.request = null;
      loop.metricsRequest?.abort();
      loop.metricsRequest = null;
    }
  }

  /// Poll `name` at the fast rate from now on, at once if it isn't being polled already.
  select(name: string): void {
    if (this.selected === name) return;
    this.selected = name;
    const loop = this.loops.get(name);
    if (loop && this.running && !document.hidden && !loop.request) {
      this.clearTimer(loop);
      void this.poll(name, loop);
    }
  }

  subscribe(name: string, listener: () => void): () => void {
    const loop = this.loops.get(name);
    loop?.listeners.add(listener);
    return () => loop?.listeners.delete(listener);
  }

  view(name: string): InstanceView | undefined {
    return this.loops.get(name)?.view;
  }

  private readonly onVisibility = () => {
    if (document.hidden) {
      for (const loop of this.loops.values()) this.clearTimer(loop);
    } else {
      this.pollAll();
    }
  };

  private pollAll(): void {
    for (const [name, loop] of this.loops) {
      if (loop.request) continue;
      this.clearTimer(loop);
      void this.poll(name, loop);
    }
  }

  private async poll(name: string, loop: Loop): Promise<void> {
    const request = new AbortController();
    loop.request = request;
    const timeout = setTimeout(() => request.abort(), REQUEST_TIMEOUT_MS);
    const round: Round = {};
    if (name === this.selected && !loop.metricsRequest) void this.pollMetrics(name, loop, round);
    const answer = await fetchStatus(name, request.signal);
    clearTimeout(timeout);
    if (loop.request !== request) return;
    loop.request = null;
    if (!this.running) return;
    this.land(loop, answer, round);
    if (!document.hidden) {
      const every = name === this.selected ? SELECTED_EVERY_MS : OTHERS_EVERY_MS;
      loop.timer = setTimeout(() => {
        loop.timer = null;
        void this.poll(name, loop);
      }, every);
    }
  }

  private async pollMetrics(name: string, loop: Loop, round: Round): Promise<void> {
    const request = new AbortController();
    loop.metricsRequest = request;
    const timeout = setTimeout(() => request.abort(), REQUEST_TIMEOUT_MS);
    const metrics = await fetchMetrics(name, request.signal);
    clearTimeout(timeout);
    if (loop.metricsRequest !== request) return;
    loop.metricsRequest = null;
    if (!this.running) return;
    round.metrics = metrics;
    if (round.sample) loop.view.window.attach(round.sample, metrics);
    loop.view = { ...loop.view, metrics };
    this.notify(loop);
  }

  private land(loop: Loop, poll: Poll, round: Round): void {
    const { window, metrics } = loop.view;
    let sample: Sample | undefined;
    try {
      if (poll.kind === "ok") sample = window.push(performance.now(), poll.status, Date.now(), round.metrics);
      loop.view = { poll, health: health(poll, window.series()), window, metrics };
      round.sample = sample;
    } catch (error) {
      // A sample kept here would be read by every later judgement: as the first of its series
      // it would break each one until it left the window.
      if (sample) window.dropNewest();
      const unreadable: Poll = { kind: "unreadable", field: null, error: messageOf(error) };
      loop.view = { poll: unreadable, health: health(unreadable, []), window, metrics };
    }
    this.notify(loop);
  }

  private notify(loop: Loop): void {
    for (const listener of loop.listeners) listener();
  }

  private clearTimer(loop: Loop): void {
    if (loop.timer !== null) clearTimeout(loop.timer);
    loop.timer = null;
  }
}

async function fetchStatus(name: string, signal: AbortSignal): Promise<Poll> {
  let response: Response;
  try {
    response = await fetch(`/api/instances/${encodeURIComponent(name)}/status`, { signal, cache: "no-store" });
    if (!response.ok) return { kind: "down", error: await failure(response) };
  } catch (error) {
    return { kind: "down", error: signal.aborted ? null : messageOf(error) };
  }
  let body: unknown;
  try {
    body = await response.json();
  } catch (error) {
    if (signal.aborted) return { kind: "down", error: null };
    return { kind: "unreadable", field: null, error: messageOf(error) };
  }
  const read = readStatus(body);
  return "misfit" in read
    ? { kind: "unreadable", field: read.misfit || null, error: null }
    : { kind: "ok", status: read };
}

async function fetchMetrics(name: string, signal: AbortSignal): Promise<MetricsPoll> {
  try {
    const response = await fetch(`/api/instances/${encodeURIComponent(name)}/metrics`, { signal, cache: "no-store" });
    if (response.status === 404) return { kind: "disabled" };
    if (!response.ok) return { kind: "failed", error: await failure(response) };
    return { kind: "ok", flush: parseFlushDurations(await response.text()) };
  } catch (error) {
    return { kind: "failed", error: signal.aborted ? null : messageOf(error) };
  }
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/// The dashboard's or flusso's own words for a failed call: `reason`, else `error`, else the status.
async function failure(response: Response): Promise<string> {
  const head = `HTTP ${response.status}`;
  try {
    const body = (await response.json()) as { reason?: unknown; error?: unknown };
    const words = typeof body.reason === "string" ? body.reason : typeof body.error === "string" ? body.error : null;
    return words ? `${head}: ${words}` : head;
  } catch {
    return head;
  }
}

/// One instance's view, re-rendering the caller only when that instance's poll lands.
export function useInstance(monitor: Monitor, name: string): InstanceView | undefined {
  return useSyncExternalStore(
    (listener) => monitor.subscribe(name, listener),
    () => monitor.view(name),
  );
}

/// One instance's health level, re-rendering the caller only when that level changes.
export function useLevel(monitor: Monitor, name: string): Level {
  return useSyncExternalStore(
    (listener) => monitor.subscribe(name, listener),
    () => levelOf(monitor, name),
  );
}

/// Several instances' health levels, in `names`' order, re-rendering the caller only when one of
/// them changes. `names` keeps its identity between renders, or every render subscribes again.
export function useLevels(monitor: Monitor, names: readonly string[]): Level[] {
  const subscribe = useCallback(
    (listener: () => void) => {
      const leave = names.map((name) => monitor.subscribe(name, listener));
      return () => leave.forEach((unsubscribe) => unsubscribe());
    },
    [monitor, names],
  );
  // One string, so that two reads of the same levels compare equal.
  const levels = useSyncExternalStore(subscribe, () => names.map((name) => levelOf(monitor, name)).join(" "));
  return levels.split(" ") as Level[];
}

function levelOf(monitor: Monitor, name: string): Level {
  return monitor.view(name)?.health.level ?? "unknown";
}
