/**
 * A liquid's surface seen from the side: one height and one velocity per column, each column pulled towards its
 * neighbours. The walls reflect. Heights are measured from the resting level and every disturbance adds up to nothing,
 * so however hard the surface is hit, the liquid's volume stays the same.
 */
const STEP = 1 / 120;
const MOST_STEPS = 12;
const TENSION = 3600;
const VISCOSITY = 14;
const DRAG = 0.9;
/** Gravity pulling the surface level again. */
const LEVELLING = 26;

export class Surface {
  readonly heights: Float32Array;
  readonly #velocities: Float32Array;
  readonly #forces: Float32Array;
  #owed = 0;

  constructor(columns: number) {
    this.heights = new Float32Array(columns);
    this.#velocities = new Float32Array(columns);
    this.#forces = new Float32Array(columns);
  }

  /** The height at a share of the width, 0 at the left wall and 1 at the right. */
  at(share: number): number {
    return this.heights[this.#column(share)] ?? 0;
  }

  /** Gives the liquid around a place some speed, upwards when positive; the rest of the surface makes up for it. */
  push(share: number, speed: number, reach = 2.5): void {
    this.#disturb(share, speed, reach, 0);
  }

  /** What a drop does: the ring around it rises as its middle sinks, so steady rain never tilts the surface. */
  ripple(share: number, speed: number, reach = 1.5): void {
    this.#disturb(share, -speed, reach, 2);
  }

  /** Throws the whole liquid towards the right wall, or the left when negative. */
  slosh(speed: number): void {
    const last = this.heights.length - 1;
    for (let column = 0; column <= last; column += 1) {
      this.#velocities[column] = (this.#velocities[column] ?? 0) + speed * ((2 * column) / last - 1);
    }
  }

  advance(seconds: number): void {
    this.#owed = Math.min(this.#owed + seconds, STEP * MOST_STEPS);
    for (; this.#owed >= STEP; this.#owed -= STEP) this.#step();
  }

  settle(): void {
    this.heights.fill(0);
    this.#velocities.fill(0);
    this.#owed = 0;
  }

  #disturb(share: number, speed: number, reach: number, ring: number): void {
    const velocities = this.#velocities;
    const centre = this.#column(share);
    const columns = velocities.length;
    let given = 0;
    for (let column = 0; column < columns; column += 1) {
      const square = ((column - centre) / reach) ** 2;
      if (square > 9) continue;
      const added = speed * (1 - ring * square) * Math.exp(-square);
      velocities[column] = (velocities[column] ?? 0) + added;
      given += added;
    }
    for (let column = 0; column < columns; column += 1) {
      velocities[column] = (velocities[column] ?? 0) - given / columns;
    }
  }

  #step(): void {
    const { heights } = this;
    const velocities = this.#velocities;
    const forces = this.#forces;
    const last = heights.length - 1;
    for (let column = 0; column <= last; column += 1) {
      const left = Math.max(0, column - 1);
      const right = Math.min(last, column + 1);
      const height = heights[column] ?? 0;
      const velocity = velocities[column] ?? 0;
      forces[column] =
        TENSION * ((heights[left] ?? 0) + (heights[right] ?? 0) - 2 * height) +
        VISCOSITY * ((velocities[left] ?? 0) + (velocities[right] ?? 0) - 2 * velocity) -
        DRAG * velocity -
        LEVELLING * height;
    }
    for (let column = 0; column <= last; column += 1) {
      const velocity = (velocities[column] ?? 0) + (forces[column] ?? 0) * STEP;
      velocities[column] = velocity;
      heights[column] = (heights[column] ?? 0) + velocity * STEP;
    }
  }

  #column(share: number): number {
    const last = this.heights.length - 1;
    return Math.min(last, Math.max(0, Math.round(share * last)));
  }
}
