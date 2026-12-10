// The dashboard's colours (`src/index.css`) over the shared palette: the chart lines keep the
// values they had before the scales, and every Tailwind colour the dashboard declares names a
// token both themes set.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { readThemeColours, themeVariables } from "@flusso/ui/palette";

const shared = readFileSync(new URL("../../../../packages/ui/src/theme.css", import.meta.url), "utf8");
const dashboard = readFileSync(new URL("../src/index.css", import.meta.url), "utf8");
const vars = { dark: themeVariables([shared, dashboard], "dark"), light: themeVariables([shared, dashboard], "light") };

const CHARTS = {
  dark: ["#34d399", "#22d3ee", "#a78bfa", "#f472b6", "#fbbf24"],
  light: ["#047857", "#0e7490", "#6d28d9", "#be185d", "#a16207"],
};

for (const theme of ["dark", "light"]) {
  test(`the ${theme} chart lines keep their colours`, () => {
    CHARTS[theme].forEach((hex, i) => assert.equal(vars[theme].get(`--chart-${i + 1}`), hex, `--chart-${i + 1}`));
  });

  test(`every Tailwind colour the dashboard declares names a token the ${theme} theme sets`, () => {
    for (const [name, value] of readThemeColours(dashboard)) {
      const resolved = value.replace(/var\((--[\w-]+)\)/g, (_, ref) => vars[theme].get(ref) ?? `unset ${ref}`);
      assert.doesNotMatch(resolved, /unset/, `${name}: ${value}`);
    }
  });
}

test("a row hovers with the row-hover token", () => {
  assert.equal(vars.dark.get("--row-hover"), "#232a36");
  assert.equal(vars.light.get("--row-hover"), "#e4e8ef");
});
