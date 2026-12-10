// The accessible name of a uPlot chart.
//
// uPlot builds `.uplot` holding the plot area (`.u-wrap`: the canvas and the cursor layer) and the
// legend (`.u-legend`, a table of each line's value under the cursor). Only the plot area is a
// picture, so only it is named as one: on the whole chart, `role="img"` would hide the legend's
// table from a screen reader.
//
//   labelPlotArea(plot.root, "captured, committed on primary");

/// Name the plot area under `root` as one image called `label`; the legend is left as it is.
export function labelPlotArea(root: Pick<Element, "querySelector">, label: string): void {
  const area = root.querySelector(".u-wrap");
  area?.setAttribute("role", "img");
  area?.setAttribute("aria-label", label);
}
