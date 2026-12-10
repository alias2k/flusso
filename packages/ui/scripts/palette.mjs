// Reads the palette out of flusso's stylesheets, the way a browser would, for the tests that pin it.
//
// - `oklchToHex` / `hexToOklch` convert between the `oklch()` a scale step is written in and the
//   sRGB hex it stands for (Björn Ottosson's OKLab, as CSS Color 4 defines it).
// - `contrast` is the WCAG 2 contrast ratio of two hex colours.
// - `readThemeColours` collects the Tailwind colours an `@theme` block declares.
// - `readVariables` collects the custom properties a stylesheet sets on `:root` (dark, the
//   default) and on `:root[data-theme="light"]`, inside any `@layer`.
// - `themeVariables` lays several stylesheets over each other, as their imports do, and resolves
//   every variable of one theme to a hex colour (or to its text when it is no colour).
//
// ```js
// import { readFileSync } from "node:fs";
// import { themeVariables } from "@flusso/ui/palette";
// const css = readFileSync("packages/ui/src/theme.css", "utf8");
// themeVariables([css], "light").get("--panel"); // "#ffffff"
// ```

const linear = (c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
const gamma = (c) => (c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055);

/// The OKLCH (`l` 0–1, `c`, `h` in degrees) of an sRGB hex colour.
export function hexToOklch(hex) {
  const [r, g, b] = [1, 3, 5].map((i) => linear(parseInt(hex.slice(i, i + 2), 16) / 255));
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  const L = 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s;
  const a = 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s;
  const bb = 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s;
  return { l: L, c: Math.hypot(a, bb), h: ((Math.atan2(bb, a) * 180) / Math.PI + 360) % 360 };
}

/// The unrounded sRGB channels (0–1) of an OKLCH colour.
export function oklchToRgb(L, C, H) {
  const a = C * Math.cos((H * Math.PI) / 180);
  const b = C * Math.sin((H * Math.PI) / 180);
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ].map((v) => gamma(Math.min(1, Math.max(0, v))));
}

/// The sRGB hex an OKLCH colour rounds to.
export function oklchToHex(L, C, H) {
  return (
    "#" +
    oklchToRgb(L, C, H)
      .map((v) =>
        Math.round(v * 255)
          .toString(16)
          .padStart(2, "0"),
      )
      .join("")
  );
}

/// The WCAG 2 contrast ratio between two hex colours (1 to 21).
export function contrast(x, y) {
  const luminance = (hex) => {
    const [r, g, b] = [1, 3, 5].map((i) => linear(parseInt(hex.slice(i, i + 2), 16) / 255));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const [p, q] = [luminance(x), luminance(y)].sort((a, b) => b - a);
  return (p + 0.05) / (q + 0.05);
}

/// The distance between two hex colours in OKLab (0.02 is about where a change becomes visible).
export function deltaE(x, y) {
  const lab = (hex) => {
    const { l, c, h } = hexToOklch(hex);
    return [l, c * Math.cos((h * Math.PI) / 180), c * Math.sin((h * Math.PI) / 180)];
  };
  const [p, q] = [lab(x), lab(y)];
  return Math.hypot(p[0] - q[0], p[1] - q[1], p[2] - q[2]);
}

const OKLCH = /oklch\(\s*([\d.]+)(%?)\s+([\d.]+)\s+([\d.]+)\s*\)/g;

function parseBlocks(css) {
  const text = css.replace(/\/\*[\s\S]*?\*\//g, "");
  const root = { selector: "", declarations: [], children: [] };
  const stack = [root];
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "{") {
      const block = { selector: text.slice(start, i).trim(), declarations: [], children: [] };
      stack.at(-1).children.push(block);
      stack.push(block);
      start = i + 1;
    } else if (ch === ";" || ch === "}") {
      const declaration = text.slice(start, i).trim();
      const colon = declaration.indexOf(":");
      if (declaration.startsWith("--") && colon > 0)
        stack.at(-1).declarations.push([declaration.slice(0, colon).trim(), declaration.slice(colon + 1).trim()]);
      if (ch === "}") stack.pop();
      start = i + 1;
    }
  }
  return root;
}

/// The custom properties a stylesheet sets on `:root` (`dark`) and `:root[data-theme="light"]`
/// (`light`), in source order, at any `@layer` depth.
export function readVariables(css) {
  const variables = { dark: new Map(), light: new Map() };
  const walk = (block) => {
    const selector = block.selector.replace(/\s+/g, "").replace(/'/g, '"');
    const theme = selector === ":root" ? "dark" : selector === ':root[data-theme="light"]' ? "light" : null;
    if (theme) for (const [name, value] of block.declarations) variables[theme].set(name, value);
    block.children.forEach(walk);
  };
  walk(parseBlocks(css));
  return variables;
}

/// The Tailwind colours (`--color-*`) a stylesheet's `@theme` blocks declare, with their values.
export function readThemeColours(css) {
  const colours = new Map();
  const walk = (block) => {
    if (block.selector.startsWith("@theme"))
      for (const [name, value] of block.declarations)
        if (name.startsWith("--color-") && !name.includes("*")) colours.set(name, value);
    block.children.forEach(walk);
  };
  walk(parseBlocks(css));
  return colours;
}

/// Every variable of one theme over the given stylesheets (in import order), resolved: `var()`
/// references followed, an `oklch()` written as the hex it rounds to.
export function themeVariables(stylesheets, theme) {
  const raw = new Map();
  for (const css of stylesheets) for (const [name, value] of readVariables(css).dark) raw.set(name, value);
  if (theme === "light")
    for (const css of stylesheets) for (const [name, value] of readVariables(css).light) raw.set(name, value);
  const resolved = new Map();
  const resolve = (name, seen) => {
    if (resolved.has(name)) return resolved.get(name);
    if (seen.has(name)) throw new Error(`${name} refers to itself`);
    const value = raw.get(name);
    if (value === undefined) return undefined;
    const text = value
      .replace(/var\(\s*(--[\w-]+)\s*(?:,\s*([^)]*))?\)/g, (_, ref, fallback) => {
        const hit = resolve(ref, new Set([...seen, name]));
        if (hit === undefined && fallback === undefined) throw new Error(`${name} refers to ${ref}, which is not set`);
        return hit ?? fallback.trim();
      })
      .replace(OKLCH, (_, l, percent, c, h) => oklchToHex(Number(l) / (percent ? 100 : 1), Number(c), Number(h)))
      .toLowerCase();
    resolved.set(name, text);
    return text;
  };
  for (const name of raw.keys()) resolve(name, new Set());
  return resolved;
}
