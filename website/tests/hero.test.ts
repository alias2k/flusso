import assert from "node:assert/strict";
import { test } from "node:test";
import { course, SINKS, TABLES } from "../src/scripts/hero/course.ts";
import { Flow } from "../src/scripts/hero/flow.ts";
import { FLOATS, mesh } from "../src/scripts/hero/mesh.ts";

const SHAPES = ["wide", "narrow"] as const;

function after(flow: Flow, seconds: number) {
  for (let time = 0; time < seconds; time += 0.05) flow.tick(0.05);
  return flow.frame([0, 0, 0]);
}

test("every table feeds every sink with as many strands", () => {
  for (const shape of SHAPES) {
    const { strands } = course(shape);
    const pairs = Map.groupBy(strands, ({ table, sink }) => `${table} ${sink}`);
    assert.equal(pairs.size, TABLES.length * SINKS.length);
    assert.equal(new Set([...pairs.values()].map((pair) => pair.length)).size, 1);
  }
});

test("strands run left to right without turning back", () => {
  for (const { stops } of SHAPES.flatMap((shape) => course(shape).strands)) {
    stops.slice(1).forEach((stop, index) => assert.ok(stop.x > (stops[index]?.x ?? 0)));
  }
});

test("the mesh fits its index type and holds no broken number", () => {
  for (const shape of SHAPES) {
    const drawn = mesh(course(shape), 1440, 840);
    assert.ok(drawn.vertices.length / FLOATS < 2 ** 16);
    assert.ok(drawn.vertices.every(Number.isFinite));
    assert.equal(drawn.gates.length, SINKS.length);
    assert.ok(drawn.gates.every((gate) => gate > 0));
  }
});

test("a paused sink builds a queue alone and drains it once resumed", () => {
  const flow = new Flow();
  flow.pause(1, true);
  const [first, second, third] = after(flow, 3).waiting;
  assert.equal(first, 0);
  assert.ok((second ?? 0) > 0.1);
  assert.equal(third, 0);

  flow.pause(1, false);
  assert.deepEqual([...after(flow, 3).waiting], [0, 0, 0]);
});
