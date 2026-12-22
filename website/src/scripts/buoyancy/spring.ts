/** The spring behind everything that floats: a mass on a damped spring, stepped with semi-implicit Euler. */
export interface Tuning {
  /** Pull towards the target, per unit of mass at mass 1. */
  readonly stiffness: number;
  readonly damping: number;
  readonly mass: number;
}

export interface Spring {
  readonly tuning: Tuning;
  value: number;
  velocity: number;
  target: number;
}

/** The longest step the stiffest spring here takes without gaining energy, with room to spare. */
const STEP = 1 / 120;

export function springAt(value: number, tuning: Tuning): Spring {
  return { tuning, value, velocity: 0, target: value };
}

/** Moves the spring on by `seconds`, in steps small enough to stay stable whatever the frame rate. */
export function advance(spring: Spring, seconds: number): void {
  const { stiffness, damping, mass } = spring.tuning;
  const steps = Math.max(1, Math.ceil(seconds / STEP));
  const dt = seconds / steps;
  for (let step = 0; step < steps; step += 1) {
    const force = stiffness * (spring.target - spring.value) - damping * spring.velocity;
    spring.velocity += (force / mass) * dt;
    spring.value += spring.velocity * dt;
  }
}

/** Gives the spring a shove: the heavier it is, the less it moves. */
export function push(spring: Spring, impulse: number): void {
  spring.velocity += impulse / spring.tuning.mass;
}

export function isAtRest(spring: Spring, tolerance: number): boolean {
  return Math.abs(spring.target - spring.value) < tolerance && Math.abs(spring.velocity) < tolerance * 10;
}

export function settle(spring: Spring, at = spring.target): void {
  spring.target = at;
  spring.value = at;
  spring.velocity = 0;
}

/** Follows `value` closely when small and never reaches `limit`, so a hard shove has no visible stop. */
export function softLimit(value: number, limit: number): number {
  return limit * Math.tanh(value / limit);
}

/** A spring from 0 to 1 as a CSS `linear()` easing, which lets the compositor run it. */
export function springEasing(tuning: Tuning, seconds: number, points = 48): string {
  const spring = springAt(0, tuning);
  spring.target = 1;
  const stops = ["0"];
  for (let point = 1; point < points; point += 1) {
    advance(spring, seconds / points);
    stops.push(spring.value.toFixed(4));
  }
  return `linear(${[...stops, "1"].join(", ")})`;
}
