// The palette in `src/theme.css`: every scale step is the hex issue #589 lists, every colour the
// apps used before the scales keeps its value (but for the changes named here), and the new
// tokens sit on the steps the issue approved.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  contrast,
  deltaE,
  hexToOklch,
  oklchToHex,
  readThemeColours,
  readVariables,
  themeVariables,
} from "./palette.mjs";

const theme = readFileSync(new URL("../src/theme.css", import.meta.url), "utf8");
const dark = themeVariables([theme], "dark");
const light = themeVariables([theme], "light");

const STEPS = [50, 100, 200, 300, 400, 500, 600, 700, 800, 900, 950];
const tailwind = (hexes) => Object.fromEntries(hexes.split(" ").map((hex, i) => [STEPS[i], `#${hex}`]));

/// Tailwind v3's scales, unchanged, and flusso's two own.
const SCALES = {
  neutral: {
    50: "#f5f7fa",
    100: "#eef1f5",
    200: "#e4e8ef",
    300: "#d3d9e2",
    350: "#afb6c3",
    400: "#8a93a3",
    500: "#5c6573",
    600: "#404856",
    700: "#262d3a",
    750: "#232a36",
    800: "#1a1f29",
    900: "#12161d",
    950: "#0a0d12",
  },
  gold: {
    50: "#fffaee",
    100: "#fff1d3",
    200: "#ffe3a6",
    300: "#f8cd65",
    400: "#e0b341",
    500: "#c39719",
    600: "#aa7902",
    700: "#8d5e01",
    800: "#744704",
    900: "#5e3403",
    950: "#3c1d00",
  },
  slate: tailwind("f8fafc f1f5f9 e2e8f0 cbd5e1 94a3b8 64748b 475569 334155 1e293b 0f172a 020617"),
  emerald: tailwind("ecfdf5 d1fae5 a7f3d0 6ee7b7 34d399 10b981 059669 047857 065f46 064e3b 022c22"),
  green: tailwind("f0fdf4 dcfce7 bbf7d0 86efac 4ade80 22c55e 16a34a 15803d 166534 14532d 052e16"),
  teal: tailwind("f0fdfa ccfbf1 99f6e4 5eead4 2dd4bf 14b8a6 0d9488 0f766e 115e59 134e4a 042f2e"),
  cyan: tailwind("ecfeff cffafe a5f3fc 67e8f9 22d3ee 06b6d4 0891b2 0e7490 155e75 164e63 083344"),
  sky: tailwind("f0f9ff e0f2fe bae6fd 7dd3fc 38bdf8 0ea5e9 0284c7 0369a1 075985 0c4a6e 082f49"),
  blue: tailwind("eff6ff dbeafe bfdbfe 93c5fd 60a5fa 3b82f6 2563eb 1d4ed8 1e40af 1e3a8a 172554"),
  violet: tailwind("f5f3ff ede9fe ddd6fe c4b5fd a78bfa 8b5cf6 7c3aed 6d28d9 5b21b6 4c1d95 2e1065"),
  purple: tailwind("faf5ff f3e8ff e9d5ff d8b4fe c084fc a855f7 9333ea 7e22ce 6b21a8 581c87 3b0764"),
  pink: tailwind("fdf2f8 fce7f3 fbcfe8 f9a8d4 f472b6 ec4899 db2777 be185d 9d174d 831843 500724"),
  rose: tailwind("fff1f2 ffe4e6 fecdd3 fda4af fb7185 f43f5e e11d48 be123c 9f1239 881337 4c0519"),
  red: tailwind("fef2f2 fee2e2 fecaca fca5a5 f87171 ef4444 dc2626 b91c1c 991b1b 7f1d1d 450a0a"),
  orange: tailwind("fff7ed ffedd5 fed7aa fdba74 fb923c f97316 ea580c c2410c 9a3412 7c2d12 431407"),
  amber: tailwind("fffbeb fef3c7 fde68a fcd34d fbbf24 f59e0b d97706 b45309 92400e 78350f 451a03"),
  yellow: tailwind("fefce8 fef9c3 fef08a fde047 facc15 eab308 ca8a04 a16207 854d0e 713f12 422006"),
};

/// Every colour variable `theme.css` set before the scales, with its value then.
const BEFORE = {
  dark: {
    "--bg": "#0a0d12",
    "--panel": "#12161d",
    "--panel-2": "#1a1f29",
    "--panel-3": "#232a36",
    "--border": "#262d3a",
    "--text": "#e4e8ef",
    "--muted": "#8a93a3",
    "--accent": "#10b981",
    "--accent-2": "#06b6d4",
    "--slate": "#94a3b8",
    "--error": "#f87171",
    "--warn": "#e0b341",
    "--ok": "#34d399",
  },
  light: {
    "--bg": "#f5f7fa",
    "--panel": "#ffffff",
    "--panel-2": "#eef1f5",
    "--panel-3": "#e2e7ee",
    "--border": "#d3d9e2",
    "--text": "#1b2230",
    "--muted": "#5c6573",
    "--accent": "#10b981",
    "--accent-2": "#06b6d4",
    "--slate": "#94a3b8",
    "--error": "#f87171",
    "--warn": "#b45309",
    "--ok": "#34d399",
  },
};

/// The only colours issue #589 moves: two merges into a neutral step, and an ok and an error dark
/// enough to read on a white card.
const MOVED = {
  light: {
    "--panel-3": "#e4e8ef",
    "--text": "#1a1f29",
    "--ok": "#059669",
    "--error": "#dc2626",
  },
};

/// The Tailwind colours `theme.css` wrote as literals before the scales, with their value then.
const THEME_BEFORE = {
  "--color-primary-foreground": "#04140e",
  "--color-destructive-foreground": "#ffffff",
};

/// The literals off the palette, moved to a step: the ink on a primary button takes the step
/// nearest it that still reads at AA (4.5:1) on `--primary` in both themes.
const THEME_MOVED = { "--color-primary-foreground": "#0a0d12" };

/// The tints `theme.css` made by transparency, each replaced by a token on a step.
const REPLACED = { "--accent-soft": "--accent-surface", "--selection": "--selection" };

/// The tokens the issue's table adds, on the steps it names.
const ADDED = {
  dark: {
    "--row-hover": "neutral-750",
    "--accent-surface": "emerald-950",
    "--danger-surface": "red-950",
    "--danger-border": "red-900",
    "--warn-surface": "gold-950",
    "--warn-border": "gold-800",
  },
  light: {
    "--row-hover": "neutral-200",
    "--accent-surface": "emerald-100",
    "--danger-surface": "red-100",
    "--danger-border": "red-300",
    "--warn-surface": "amber-100",
    "--warn-border": "amber-300",
  },
};

const step = (name) => {
  const [hue, n] = name.split(/-(?=\d+$)/);
  return SCALES[hue][n];
};

test("every scale step is written in oklch() and converts to its hex", () => {
  const { dark: declared } = readVariables(theme);
  for (const [hue, steps] of Object.entries(SCALES))
    for (const [n, hex] of Object.entries(steps)) {
      const value = declared.get(`--${hue}-${n}`);
      assert.match(value ?? "", /^oklch\(/, `--${hue}-${n} is written in oklch()`);
      assert.equal(dark.get(`--${hue}-${n}`), hex, `--${hue}-${n}`);
    }
});

test("the scales are exactly the listed ones", () => {
  const scaleNames = [...readVariables(theme).dark.keys()].filter((name) => /^--[a-z]+-\d{2,3}$/.test(name));
  const listed = Object.entries(SCALES).flatMap(([hue, steps]) => Object.keys(steps).map((n) => `--${hue}-${n}`));
  assert.deepEqual(scaleNames.sort(), listed.sort());
});

test("the oklch conversion round-trips every step", () => {
  for (const steps of Object.values(SCALES))
    for (const hex of Object.values(steps)) {
      const { l, c, h } = hexToOklch(hex);
      assert.equal(oklchToHex(l, c, h), hex);
    }
});

test("the merges are small and the moves are the issue's", () => {
  assert.ok(deltaE(BEFORE.light["--panel-3"], MOVED.light["--panel-3"]) < 0.005);
  assert.ok(deltaE(BEFORE.light["--text"], MOVED.light["--text"]) < 0.02);
  assert.equal(MOVED.light["--ok"], SCALES.emerald[600]);
  assert.equal(MOVED.light["--error"], SCALES.red[600]);
});

for (const theme of ["dark", "light"]) {
  const vars = theme === "dark" ? dark : light;

  test(`every ${theme} colour keeps its value, but for the ones the issue moves`, () => {
    for (const [name, before] of Object.entries(BEFORE[theme])) {
      const expected = MOVED[theme]?.[name] ?? before;
      assert.equal(vars.get(name), expected, name);
    }
  });

  test(`the ${theme} tints are tokens on a step`, () => {
    for (const [gone, token] of Object.entries(REPLACED)) {
      if (gone !== token) assert.equal(vars.get(gone), undefined, `${gone} is replaced by ${token}`);
      assert.match(vars.get(token) ?? "", /^#[0-9a-f]{6}$/, token);
    }
    const selection = vars.get("--selection");
    assert.ok(Object.values(SCALES.emerald).includes(selection), `--selection is an emerald step, not ${selection}`);
  });

  test(`the ${theme} tokens the issue adds sit on its steps`, () => {
    for (const [name, at] of Object.entries(ADDED[theme])) assert.equal(vars.get(name), step(at), name);
  });

  test(`every ${theme} colour token is a solid colour`, () => {
    for (const [name, value] of vars) {
      if (name === "--radius" || name === "--overlay" || name.startsWith("--shadow-")) continue;
      assert.match(value, /^#[0-9a-f]{6}$/, `${name} is ${value}`);
    }
  });
}

test("the selection is the emerald step nearest the wash it replaces", () => {
  const wash = (alpha, over) => {
    const [fg, bg] = [SCALES.emerald[500], over].map((hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)));
    return (
      "#" +
      fg
        .map((c, i) =>
          Math.round(alpha * c + (1 - alpha) * bg[i])
            .toString(16)
            .padStart(2, "0"),
        )
        .join("")
    );
  };
  const nearest = (hex) =>
    Object.values(SCALES.emerald).reduce((best, s) => (deltaE(hex, s) < deltaE(hex, best) ? s : best));
  assert.equal(dark.get("--selection"), nearest(wash(0.35, BEFORE.dark["--panel"])));
  assert.equal(light.get("--selection"), nearest(wash(0.28, BEFORE.light["--panel"])));
});

test("every Tailwind colour keeps the literal it had, but for the ink moved onto a step", () => {
  const colours = readThemeColours(theme);
  for (const [name, before] of Object.entries(THEME_BEFORE))
    for (const vars of [dark, light]) {
      const value = colours.get(name).replace(/^var\((--[\w-]+)\)$/, (_, ref) => vars.get(ref));
      assert.equal(value, THEME_MOVED[name] ?? before, name);
    }
});

test("the primary button's ink is the step nearest its old literal that reads at AA", () => {
  const readable = Object.values(SCALES)
    .flatMap((steps) => Object.values(steps))
    .filter((hex) => [dark, light].every((vars) => contrast(hex, vars.get("--accent")) >= 4.5));
  const nearest = readable.reduce((best, hex) =>
    deltaE(hex, THEME_BEFORE["--color-primary-foreground"]) < deltaE(best, THEME_BEFORE["--color-primary-foreground"])
      ? hex
      : best,
  );
  assert.equal(THEME_MOVED["--color-primary-foreground"], nearest);
});

test("the hover ink on a strong accent surface reads at AA in both themes", () => {
  for (const vars of [dark, light])
    assert.ok(contrast(vars.get("--accent-on-surface"), vars.get("--accent-surface-strong")) >= 4.5);
});

test("the dark focus ring and strong danger border read at 3:1, as a UI component must", () => {
  assert.ok(contrast(dark.get("--focus"), dark.get("--panel-2")) >= 3);
  assert.ok(contrast(dark.get("--danger-border-strong"), dark.get("--panel")) >= 3);
});

test("every Tailwind colour names a token, never a literal", () => {
  for (const [name, value] of readThemeColours(theme)) assert.match(value, /^var\(--[\w-]+\)$/, name);
});

test("every Tailwind colour names a token both themes set", () => {
  for (const [name, value] of readThemeColours(theme))
    for (const vars of [dark, light]) {
      const resolved = value.replace(/var\((--[\w-]+)\)/g, (_, ref) => vars.get(ref) ?? `unset ${ref}`);
      assert.doesNotMatch(resolved, /unset/, `${name}: ${value}`);
    }
});

test("every solid button's ink reads at AA on its hover surface in both themes", () => {
  const buttons = [
    ["--on-accent", "--accent-hover"],
    ["--on-danger", "--error-hover"],
    ["--bg", "--warn-hover"],
  ];
  for (const vars of [dark, light])
    for (const [ink, hover] of buttons)
      assert.ok(contrast(vars.get(ink), vars.get(hover)) >= 4.5, `${ink} on ${hover}`);
});

test("every solid button's ink reads at AA on its resting surface in both themes", () => {
  const buttons = [
    ["--on-accent", "--accent"],
    ["--on-danger", "--danger-solid"],
    ["--bg", "--warn"],
  ];
  for (const vars of [dark, light])
    for (const [ink, surface] of buttons)
      assert.ok(contrast(vars.get(ink), vars.get(surface)) >= 4.5, `${ink} on ${surface}`);
});

test("the dark destructive hover is the red step nearest the old one that white reads on at AA", () => {
  const reds = Object.values(SCALES.red).filter((hex) => contrast(dark.get("--on-danger"), hex) >= 4.5);
  const nearest = reds.reduce((best, hex) =>
    deltaE(hex, SCALES.red[500]) < deltaE(best, SCALES.red[500]) ? hex : best,
  );
  assert.equal(dark.get("--error-hover"), nearest);
  assert.notEqual(dark.get("--error-hover"), dark.get("--error"));
});
