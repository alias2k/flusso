import assert from "node:assert/strict";
import { test } from "node:test";
import { columnGap } from "../src/scripts/delivery/lanes.ts";
import { DeliverySimulation, startedSimulation, type Readings } from "../src/scripts/delivery/simulation.ts";

const STEP = 0.05;

function assertHonest(simulation: DeliverySimulation, { sinks, confirmed }: Readings): void {
  for (const index of sinks.keys()) {
    const oldest = simulation.unlanded(index)[0];
    if (oldest) assert.ok(confirmed < oldest.position, "the slot passed a change a sink has not landed");
  }
}

/** Runs the demo and returns, per sink, the changes it landed in the order it landed them. */
function run(simulation: DeliverySimulation, seconds: number): number[][] {
  const landed: number[][] = simulation.readings().sinks.map(() => []);
  let confirmed = simulation.readings().confirmed;
  for (let time = 0; time < seconds; time += STEP) {
    const before = landed.map((_, index) => simulation.unlanded(index));
    simulation.advance(STEP);
    const after = simulation.readings();
    assertHonest(simulation, after);
    assert.ok(after.confirmed >= confirmed, "the slot moved back");
    confirmed = after.confirmed;
    for (const [index, { landed: through }] of after.sinks.entries()) {
      const newly = [...(before[index] ?? []), ...simulation.unlanded(index)].filter(({ seq }) => seq <= through);
      const known = newly.map(({ seq }) => seq);
      landed[index]?.push(...known);
    }
  }
  return landed;
}

test("the slot never passes a change some sink has not landed, whatever stops and starts", () => {
  const simulation = new DeliverySimulation([1.5, 1.8, 1.3, 0.4]);
  run(simulation, 5);
  simulation.stop(1);
  run(simulation, 20);
  simulation.stop(3);
  run(simulation, 10);
  simulation.start(1);
  run(simulation, 1);
  simulation.stop(1);
  run(simulation, 5);
  simulation.start(1);
  simulation.start(3);
  run(simulation, 10);
  assert.ok(simulation.readings().sinks.every(({ mode, waiting }) => mode === "flowing" && waiting === 0));
});

test("a stopped sink holds the slot still and never changes what the others land", () => {
  const stopped = startedSimulation();
  const untouched = startedSimulation();
  stopped.stop(2);
  const { confirmed } = stopped.readings();
  run(stopped, 2);
  const held = stopped.readings().confirmed;

  for (let step = 0; step < 400; step += 1) {
    stopped.advance(STEP);
    untouched.advance(STEP);
    if (step < 40) continue;
    assert.equal(stopped.readings().confirmed, held);
  }
  run(untouched, 2);

  assert.ok(held >= confirmed);
  assert.equal(stopped.readings().heldBy, 2);
  assert.deepEqual(stopped.readings().sinks.slice(0, 2), untouched.readings().sinks.slice(0, 2));
});

test("every change reaches every sink once it runs again, once and in order", () => {
  const simulation = startedSimulation();
  const first = simulation.readings().sinks.map(({ landed }) => landed);
  simulation.stop(0);
  const during = run(simulation, 15);
  assert.deepEqual(during[0], []);
  simulation.start(0);
  const afterwards = run(simulation, 8);

  for (const [index, { landed }] of simulation.readings().sinks.entries()) {
    const start = first[index] ?? 0;
    const expected = Array.from({ length: landed - start }, (_, offset) => start + 1 + offset);
    assert.deepEqual([...(during[index] ?? []), ...(afterwards[index] ?? [])], expected);
  }
});

test("a pile gets tighter as it grows and never outgrows its room", () => {
  const gaps = [1, 10, 100, 1000].map((columns) => columnGap(columns, 400));
  assert.deepEqual(
    gaps,
    gaps.toSorted((a, b) => b - a),
  );
  assert.ok((gaps[3] ?? 0) * 1000 <= 400);
});
