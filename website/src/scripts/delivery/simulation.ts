/**
 * The demo's bookkeeping, with no drawing in it: changes are read at a steady rate, each is built once, and every sink
 * lands them in order at its own pace. The slot is confirmed only through what every sink has landed.
 *
 * Landing in order means one number per sink says it all: the last change it landed. It is deterministic, so the page
 * rendered at build time and the running demo start from the same numbers.
 */
export type Mode = "flowing" | "stopped" | "draining";

export const TABLES = ["users", "orders", "addresses"] as const;
export type Table = (typeof TABLES)[number];

export interface Change {
  readonly seq: number;
  readonly position: number;
  readonly table: Table;
  readonly readAt: number;
}

export interface SinkReadings {
  readonly mode: Mode;
  readonly landed: number;
  /** Changes that have reached the sink and are not landed. Those still on the way there are not counted. */
  readonly waiting: number;
}

export interface Readings {
  readonly read: number;
  readonly confirmed: number;
  readonly sinks: readonly SinkReadings[];
  /** The stopped or draining sink that is furthest behind. */
  readonly heldBy: number | undefined;
}

/** Seconds from reading a change to its document being built. */
export const BUILD_SECONDS = 0.7;
/** Seconds from the build to each sink of the demo. */
export const SINK_SECONDS = [1.5, 1.8, 1.3] as const;

const FIRST_POSITION = 0x16b3748;
const ALREADY_LANDED = 48_200;
const READ_EVERY = 0.075;
const BATCH_EVERY = 0.14;
const SMALLEST_BATCH = 7;
const BATCHES_PER_BACKLOG = 14;

interface Sink {
  readonly seconds: number;
  mode: Mode;
  landed: number;
  nextBatchAt: number;
  batchSize: number;
}

export class DeliverySimulation {
  now = 0;

  readonly #sinks: readonly Sink[];
  /** Everything read from the last confirmed change on, that one included. */
  #log: Change[] = [{ seq: ALREADY_LANDED, position: FIRST_POSITION, table: "users", readAt: -Infinity }];
  #nextReadAt = 0;
  #random = 7;

  constructor(sinkSeconds: readonly number[] = SINK_SECONDS) {
    this.#sinks = sinkSeconds.map((seconds) => ({
      seconds,
      mode: "flowing",
      landed: ALREADY_LANDED,
      nextBatchAt: 0,
      batchSize: SMALLEST_BATCH,
    }));
  }

  readings(): Readings {
    return {
      read: this.#log.at(-1)?.position ?? FIRST_POSITION,
      confirmed: this.#log[0]?.position ?? FIRST_POSITION,
      sinks: this.#sinks.map((sink) => ({
        mode: sink.mode,
        landed: sink.landed,
        waiting: this.#lastArrived(sink) - sink.landed,
      })),
      heldBy: this.#heldBy(),
    };
  }

  /** The changes a sink has not landed, oldest first. */
  unlanded(index: number): readonly Change[] {
    const sink = this.#sinks[index];
    const first = this.#log[0];
    return sink && first ? this.#log.slice(sink.landed - first.seq + 1) : [];
  }

  /** The changes read within the last seconds, oldest first, as far as some sink still needs them. */
  recent(seconds: number): readonly Change[] {
    const before = this.#log.findLastIndex((change) => change.readAt + seconds <= this.now);
    return this.#log.slice(before + 1);
  }

  stop(index: number): void {
    const sink = this.#sinks[index];
    if (sink) sink.mode = "stopped";
  }

  start(index: number): void {
    const sink = this.#sinks[index];
    if (sink?.mode !== "stopped") return;
    sink.mode = "draining";
    sink.batchSize = Math.max(SMALLEST_BATCH, Math.ceil((this.#lastArrived(sink) - sink.landed) / BATCHES_PER_BACKLOG));
    sink.nextBatchAt = this.now + BATCH_EVERY;
  }

  advance(seconds: number): void {
    this.now += seconds;
    while (this.#nextReadAt <= this.now) this.#read(this.#nextReadAt);
    for (const sink of this.#sinks) this.#land(sink);
    this.#confirm();
  }

  #read(at: number): void {
    const last = this.#log.at(-1);
    if (!last) return;
    this.#log.push({
      seq: last.seq + 1,
      position: last.position + 8 * (7 + Math.floor(this.#next() * 90)),
      table: TABLES[Math.floor(this.#next() * TABLES.length)] ?? "users",
      readAt: at,
    });
    this.#nextReadAt = at + READ_EVERY * (0.5 + this.#next());
  }

  #land(sink: Sink): void {
    if (sink.mode === "stopped") return;
    const arrived = this.#lastArrived(sink);
    if (sink.mode === "flowing") {
      sink.landed = arrived;
      return;
    }
    while (sink.nextBatchAt <= this.now && sink.landed < arrived) {
      sink.landed = Math.min(arrived, sink.landed + sink.batchSize);
      sink.nextBatchAt += BATCH_EVERY;
    }
    if (sink.landed === arrived) sink.mode = "flowing";
  }

  #lastArrived(sink: Sink): number {
    const arrived = this.#log.findLast((change) => change.readAt + BUILD_SECONDS + sink.seconds <= this.now);
    return Math.max(sink.landed, arrived?.seq ?? 0);
  }

  #confirm(): void {
    const first = this.#log[0];
    const slowest = Math.min(...this.#sinks.map((sink) => sink.landed));
    if (first && slowest > first.seq) this.#log.splice(0, slowest - first.seq);
  }

  #heldBy(): number | undefined {
    const behind = this.#sinks.map((sink, index) => ({ sink, index })).filter(({ sink }) => sink.mode !== "flowing");
    return behind.sort((a, b) => a.sink.landed - b.sink.landed)[0]?.index;
  }

  /** A small linear congruential generator: the same numbers at build time and in the browser. */
  #next(): number {
    this.#random = (this.#random * 48271) % 2147483647;
    return this.#random / 2147483647;
  }
}

/** A demo already under way, as the page first shows it. */
export function startedSimulation(): DeliverySimulation {
  const simulation = new DeliverySimulation();
  for (let step = 0; step < 60; step += 1) simulation.advance(0.1);
  return simulation;
}

/** Writes a position the way Postgres writes an LSN. */
export function formatPosition(position: number): string {
  const high = Math.floor(position / 0x100000000);
  const low = position % 0x100000000;
  return `${high.toString(16).toUpperCase()}/${low.toString(16).toUpperCase()}`;
}
