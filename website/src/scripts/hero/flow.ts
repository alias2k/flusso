/** What moves in the hero, apart from how it is drawn: packets, a commit on its way, and sinks that are paused. */
import { SINKS, TABLES } from "./course.ts";
import type { Frame } from "./scene.ts";

/** Packets per second passing a point of a running strand. */
const PACE = 0.95;
/** How fast a queue grows and drains, in mesh distance per second. */
const FILL = 0.05;
const DRAIN = 0.2;
const LONGEST_QUEUE = 0.28;
/** How fast a queue rushes through its sink, in dashes per second. */
const RUSH = 60;
/** How far a commit travels in a second. */
const COMMIT_SPEED = 1.7;
/** Past every strand's end, so nothing is lit. */
const NOWHERE = -1e3;

export class Flow {
  readonly #waiting = SINKS.map(() => 0);
  readonly #rush = SINKS.map(() => 0);
  readonly #paused = SINKS.map(() => 0);
  #time = 0;
  #front = NOWHERE;
  #changed = 0;

  pause(sink: number, paused: boolean): void {
    this.#paused[sink] = paused ? 1 : 0;
  }

  /** Sends one change down the strands of the next table. */
  commit(from: number): void {
    this.#changed = (this.#changed + 1) % TABLES.length;
    this.#front = from;
  }

  tick(seconds: number): void {
    this.#time += seconds;
    if (this.#front !== NOWHERE) this.#front += seconds * COMMIT_SPEED;
    SINKS.forEach((_, sink) => this.#tickSink(sink, seconds));
  }

  frame(pointer: Frame["pointer"]): Frame {
    return {
      time: this.#time,
      trunk: this.#time * PACE,
      waiting: this.#waiting,
      paused: this.#paused,
      rush: this.#rush,
      front: this.#front,
      changed: this.#changed,
      pointer,
    };
  }

  #tickSink(sink: number, seconds: number): void {
    const waiting = this.#waiting[sink] ?? 0;
    if (this.#paused[sink]) {
      this.#waiting[sink] = Math.min(LONGEST_QUEUE, waiting + seconds * FILL);
      return;
    }
    this.#waiting[sink] = Math.max(0, waiting - seconds * DRAIN);
    this.#rush[sink] = (this.#rush[sink] ?? 0) + seconds * RUSH;
  }
}
