// The chart's accessible name (issue #585): the plot area is the image, the legend stays a table.
// Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { labelPlotArea } from "../src/model/plot.ts";

/// An element that keeps its attributes.
const element = () => {
  const attributes = {};
  return { attributes, setAttribute: (name, value) => (attributes[name] = value) };
};

test("only the plot area is named as an image, never the legend or the whole chart", () => {
  const area = element();
  const legend = element();
  const root = {
    ...element(),
    querySelector: (selector) => ({ ".u-wrap": area, ".u-legend": legend })[selector] ?? null,
  };

  labelPlotArea(root, "captured, committed on primary");

  assert.deepEqual(area.attributes, { role: "img", "aria-label": "captured, committed on primary" });
  assert.deepEqual(legend.attributes, {});
  assert.deepEqual(root.attributes, {});
});
