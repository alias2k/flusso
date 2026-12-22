import assert from "node:assert/strict";
import { test } from "node:test";
import { Front, Pacer, Valve, Waves } from "../src/scripts/current/motion.ts";
import { reach, route, SAMPLES, type Ground } from "../src/scripts/current/route.ts";
import { WAVES } from "../src/scripts/current/shaders.ts";
import { course } from "../src/scripts/hero/course.ts";

const ground = (width: number, margin: number): Ground => ({
  width,
  margin,
  hero: { left: 0, top: 60, width, height: 840 },
  course: course(width >= 1152 ? "wide" : "narrow"),
  sections: [900, 2300, 4000, 5100, 5900, 6700, 8300],
  end: 9200,
  open: width >= 1152 ? new Map([[3, { left: 0, top: 5300, width, height: 500 }]]) : new Map(),
});

for (const [name, width, margin] of [
  ["a desktop", 1440, 96],
  ["a phone", 390, 20],
] as const) {
  test(`on ${name} the stream runs unbroken from the tables to the foot of the page`, () => {
    const { points, strands } = route(ground(width, margin));
    for (let strand = 0; strand < strands; strand++) {
      for (let sample = 1; sample < SAMPLES; sample++) {
        const at = (strand * SAMPLES + sample) * 4;
        const step = Math.hypot(
          (points[at] ?? NaN) - (points[at - 4] ?? NaN),
          (points[at + 1] ?? NaN) - (points[at - 3] ?? NaN),
        );
        assert.ok(step < 120, `strand ${strand} jumps ${step}px at ${sample}`);
      }
      assert.ok((points[(strand * SAMPLES + SAMPLES - 1) * 4 + 1] ?? 0) >= 9200);
    }
  });

  test(`on ${name} the stream only ever goes further down the page after the hero`, () => {
    const way = route(ground(width, margin));
    let last = way.heroEnd;
    for (let y = 0; y < 9400; y += 100) {
      const share = reach(way, y);
      assert.ok(share >= last - 1e-3);
      last = share;
    }
    assert.ok(last > 0.99);
  });
}

test("the front settles where the reader is", () => {
  const front = new Front();
  for (let frame = 0; frame < 600; frame++) front.tick(1 / 60, 0.4);
  assert.ok(Math.abs(front.at - 0.4) < 1e-3);
});

test("a shut valve fills, and rushes once when it opens", () => {
  const valve = new Valve();
  valve.turn(true);
  for (let frame = 0; frame < 300; frame++) valve.tick(1 / 60);
  assert.ok(valve.filled > 0.9);
  valve.turn(false);
  assert.ok(valve.rush > 0.9);
  for (let frame = 0; frame < 300; frame++) valve.tick(1 / 60);
  assert.ok(valve.rush < 0.01);
  assert.equal(valve.filled, 0);
});

test("a new wave takes the oldest one's place and scrolls with the page", () => {
  const waves = new Waves();
  for (let wave = 0; wave <= WAVES; wave++) {
    waves.add(wave, 100, 1, [1, 1, 1]);
    waves.tick(0.01, 5);
  }
  assert.deepEqual(
    Array.from({ length: WAVES }, (_, wave) => waves.places[wave * 4]).sort((a, b) => (a ?? 0) - (b ?? 0)),
    Array.from({ length: WAVES }, (_, wave) => wave + 1),
  );
  assert.equal(waves.places[1], 95);
});

for (const [frames, verdict] of [
  [60, "fine"],
  [30, "slow"],
  [6, "hopeless"],
] as const) {
  test(`${frames} frames a second is ${verdict}`, () => {
    const pacer = new Pacer();
    pacer.restart();
    const said = new Set(Array.from({ length: 200 }, () => pacer.judge(1 / frames)));
    assert.equal(said.has(verdict), true);
    assert.equal(said.size, verdict === "fine" ? 1 : 2);
  });
}
