// The designer's colours (`src/index.css`) over the shared palette: each keeps the value it had
// before the scales, but for the one merge issue #589 approves, and every Tailwind colour the
// designer declares names a token both themes set.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { deltaE, readThemeColours, themeVariables } from "@flusso/ui/palette";

const shared = readFileSync(new URL("../../../../packages/ui/src/theme.css", import.meta.url), "utf8");
const designer = readFileSync(new URL("../src/index.css", import.meta.url), "utf8");
const vars = { dark: themeVariables([shared, designer], "dark"), light: themeVariables([shared, designer], "light") };

/// Every colour variable the designer set before the scales, with its value then.
const BEFORE = {
  dark: {
    "--diff-add-bg": "#052e16",
    "--diff-add-strong": "#166534",
    "--diff-add-fg": "#4ade80",
    "--diff-add-num": "#22c55e",
    "--diff-del-bg": "#450a0a",
    "--diff-del-strong": "#991b1b",
    "--diff-del-fg": "#f87171",
    "--diff-del-num": "#ef4444",
    "--k-root": "#fb923c",
    "--k-object": "#94a3b8",
    "--k-belongs_to": "#60a5fa",
    "--k-has_one": "#38bdf8",
    "--k-has_many": "#2dd4bf",
    "--k-many_to_many": "#22c55e",
    "--t-string": "#e2b15e",
    "--t-number": "#60a5fa",
    "--t-temporal": "#c084fc",
    "--t-bool": "#2dd4bf",
    "--t-uuid": "#f472b6",
    "--t-geo": "#fb7185",
    "--t-other": "#8a93a3",
  },
  light: {
    "--diff-add-bg": "#dcfce7",
    "--diff-add-strong": "#bbf7d0",
    "--diff-add-fg": "#15803d",
    "--diff-add-num": "#16a34a",
    "--diff-del-bg": "#fee2e2",
    "--diff-del-strong": "#fecaca",
    "--diff-del-fg": "#b91c1c",
    "--diff-del-num": "#dc2626",
    "--k-root": "#fb923c",
    "--k-object": "#94a3b8",
    "--k-belongs_to": "#60a5fa",
    "--k-has_one": "#38bdf8",
    "--k-has_many": "#2dd4bf",
    "--k-many_to_many": "#22c55e",
    "--t-string": "#b45309",
    "--t-number": "#2563eb",
    "--t-temporal": "#9333ea",
    "--t-bool": "#0f766e",
    "--t-uuid": "#be185d",
    "--t-geo": "#e11d48",
    "--t-other": "#475569",
  },
};

/// The dark string hue merges into the palette's gold-400, the dark warn.
const MOVED = { dark: { "--t-string": "#e0b341" } };

for (const theme of ["dark", "light"]) {
  test(`every ${theme} designer colour keeps its value, but for the merge`, () => {
    for (const [name, before] of Object.entries(BEFORE[theme]))
      assert.equal(vars[theme].get(name), MOVED[theme]?.[name] ?? before, name);
  });

  test(`every ${theme} designer colour is a solid colour`, () => {
    for (const [name, value] of vars[theme]) {
      if (name === "--radius" || name === "--overlay" || name.startsWith("--shadow-")) continue;
      assert.match(value, /^#[0-9a-f]{6}$/, `${name} is ${value}`);
    }
  });

  test(`every Tailwind colour the designer declares names a token the ${theme} theme sets`, () => {
    for (const [name, value] of readThemeColours(designer)) {
      const resolved = value.replace(/var\((--[\w-]+)\)/g, (_, ref) => vars[theme].get(ref) ?? `unset ${ref}`);
      assert.doesNotMatch(resolved, /unset/, `${name}: ${value}`);
    }
  });
}

test("the string hue is the warn hue in both themes", () => {
  for (const theme of ["dark", "light"]) assert.equal(vars[theme].get("--t-string"), vars[theme].get("--warn"));
});

/// `fg` laid over `bg` at `alpha`, in sRGB: the solid colour a see-through wash used to show.
const wash = (fg, bg, alpha) =>
  `#${[1, 3, 5]
    .map((i) => parseInt(fg.slice(i, i + 2), 16) * alpha + parseInt(bg.slice(i, i + 2), 16) * (1 - alpha))
    .map((c) => Math.round(c).toString(16).padStart(2, "0"))
    .join("")}`;

test("each light warm tint is the orange, amber or yellow step nearest the wash it replaces", () => {
  const light = vars.light;
  const warm = [...light].filter(([name]) => /^--(?:orange|amber|yellow)-\d+$/.test(name));
  const nearest = (hex) => warm.reduce((best, step) => (deltaE(step[1], hex) < deltaE(best[1], hex) ? step : best))[1];
  for (const [token, fg, bg, alpha] of [
    ["--t-string-border", "--t-string", "--panel", 0.3],
    ["--search-match", "--warn", "--panel-2", 0.25],
    ["--search-match-current", "--warn", "--panel-2", 0.45],
  ])
    assert.equal(light.get(token), nearest(wash(light.get(fg), light.get(bg), alpha)), token);
});
