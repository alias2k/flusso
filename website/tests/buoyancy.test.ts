import assert from "node:assert/strict";
import { test } from "node:test";
import { advance, isAtRest, push, softLimit, springAt, springEasing } from "../src/scripts/buoyancy/spring.ts";

const TUNING = { stiffness: 95, damping: 10, mass: 1 };

test("a pushed spring overshoots its rest once visibly and comes to rest", () => {
  const spring = springAt(0, TUNING);
  push(spring, 200);
  let highest = 0;
  let lowest = 0;
  for (let frame = 0; frame < 180; frame += 1) {
    advance(spring, 1 / 60);
    highest = Math.max(highest, spring.value);
    lowest = Math.min(lowest, spring.value);
  }

  assert.ok(highest > 5);
  assert.ok(lowest < 0 && -lowest < highest / 3);
  assert.ok(isAtRest(spring, 0.05));
});

test("a heavier body moves less for the same push", () => {
  const light = springAt(0, TUNING);
  const heavy = springAt(0, { ...TUNING, mass: 2 });
  for (const spring of [light, heavy]) {
    push(spring, 100);
    advance(spring, 0.1);
  }

  assert.ok(heavy.value < light.value);
});

test("the frame rate does not change where a spring goes", () => {
  const smooth = springAt(0, TUNING);
  const rough = springAt(0, TUNING);
  smooth.target = rough.target = 10;
  for (let frame = 0; frame < 24; frame += 1) advance(smooth, 1 / 120);
  for (let frame = 0; frame < 6; frame += 1) advance(rough, 1 / 30);

  assert.ok(Math.abs(smooth.value - rough.value) < 0.01);
});

test("the limit is never passed and small values pass through", () => {
  assert.ok(softLimit(1000, 14) <= 14);
  assert.ok(softLimit(-1000, 14) >= -14);
  assert.ok(Math.abs(softLimit(1, 14) - 1) < 0.01);
});

test("the easing starts at 0, ends at 1 and passes 1 on the way", () => {
  const stops = springEasing({ stiffness: 90, damping: 11.5, mass: 1 }, 1.3)
    .slice("linear(".length, -1)
    .split(", ")
    .map(Number);

  assert.equal(stops[0], 0);
  assert.equal(stops.at(-1), 1);
  assert.ok(Math.max(...stops) > 1.02);
});
