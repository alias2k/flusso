/** What moves the smoke: how far the stream has come, how the page is scrolled, and the waves still spreading. */
import { WAVES } from "./shaders.ts";

const STIFF = 11;
const DRAG = 5.2;

/** The stream's front. It chases the reader on a loose spring, so it runs ahead a little and settles. */
export class Front {
  at = 0;
  #speed = 0;

  /** `least` is where the screen begins: however fast the reader goes, the stream comes in from its edge at once. */
  tick(seconds: number, wanted: number, least = 0): void {
    this.at = Math.max(this.at, least);
    this.#speed += ((wanted - this.at) * STIFF - this.#speed * DRAG) * seconds;
    this.at = Math.min(1.01, Math.max(0, this.at + this.#speed * seconds));
  }
}

/** The page's scrolling, as the smoke feels it. */
export class Scrolling {
  #last: number | null = null;
  #speed = 0;
  /** The change of speed since the last frame, in pixels per second. */
  slosh = 0;
  pace = 1;

  tick(seconds: number, scroll: number): void {
    const moved = scroll - (this.#last ?? scroll);
    this.#last = scroll;
    if (seconds <= 0) return;
    const speed = clamp(moved / seconds, 5000);
    const eased = this.#speed + (speed - this.#speed) * Math.min(1, seconds * 14);
    this.slosh = clamp((eased - this.#speed) * 0.5, 420);
    this.#speed = eased;
    const wanted = 1 + Math.min(2.2, Math.abs(eased) / 900);
    this.pace += (wanted - this.pace) * Math.min(1, seconds * 5);
  }
}

/** Waves spreading from presses and commits. A new one takes the place of the oldest. */
export class Waves {
  readonly places = new Float32Array(WAVES * 4);
  readonly ages = new Float32Array(WAVES).fill(9);
  readonly colours = new Float32Array(WAVES * 3);

  add(x: number, y: number, power: number, colour: readonly [number, number, number]): void {
    const oldest = this.ages.indexOf(Math.max(...this.ages));
    this.places.set([x, y, power, 0], oldest * 4);
    this.colours.set(colour, oldest * 3);
    this.ages[oldest] = 0;
  }

  /** `scrolled` keeps a wave beside the thing that made it. */
  tick(seconds: number, scrolled: number): void {
    for (let wave = 0; wave < WAVES; wave++) {
      const age = (this.ages[wave] ?? 0) + seconds;
      this.ages[wave] = age;
      const y = wave * 4 + 1;
      this.places[y] = (this.places[y] ?? 0) - scrolled;
      if (age > 2) this.places[wave * 4 + 2] = 0;
    }
  }
}

/** A sink's valve: documents fill the pipe in front of it while it is shut, and rush out when it opens. */
export class Valve {
  shut = false;
  filled = 0;
  rush = 0;

  turn(shut: boolean): void {
    if (this.shut && !shut) this.rush = this.filled;
    this.shut = shut;
  }

  tick(seconds: number): void {
    this.filled = this.shut ? this.filled + (1 - this.filled) * Math.min(1, seconds * 0.6) : 0;
    this.rush *= Math.exp(-seconds * 1.6);
  }
}

/** Judges whether a device keeps up, about once a second. */
export class Pacer {
  #settling = 0;
  #frames = 0;
  #seconds = 0;

  /** The first frames after a start carry the page's loading, or the time the tab was away. */
  restart(): void {
    this.#settling = 12;
    this.#frames = 0;
    this.#seconds = 0;
  }

  /** `between` is the time since the last frame, in seconds. */
  judge(between: number): "fine" | "slow" | "hopeless" {
    if (this.#settling > 0) {
      this.#settling--;
      return "fine";
    }
    this.#frames++;
    this.#seconds += between;
    if (this.#seconds < 1.2) return "fine";
    const average = this.#seconds / this.#frames;
    this.restart();
    if (average > 1 / 18) return "hopeless";
    return average > 1 / 46 ? "slow" : "fine";
  }
}

function clamp(value: number, most: number): number {
  return Math.min(most, Math.max(-most, value));
}
