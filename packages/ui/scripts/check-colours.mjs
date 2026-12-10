// No colour is made by transparency in flusso's web apps (issue #589).
//
// Scans `packages/ui/src` and each app's `frontend/src` + `index.html` and fails on:
// - an opacity modifier on a colour utility (`bg-muted/50`, `hover:text-x/[0.3]`, `bg-[…]/40`,
//   `inset-ring-primary/50`), one built at run time included (`` `bg-${hue}/50` ``, `/${alpha}`);
// - a `*-opacity-<n>` utility, and `fill-opacity`/`stroke-opacity` in any spelling;
// - `rgba()`, `hsla()`, `color-mix()`, an alpha in `rgb()`/`hsl()`/`oklch()`/… (after a slash, as a
//   fourth comma argument, or in relative colour syntax over a variable);
// - a hex colour with alpha (`#rrggbbaa`, `#rgba`);
// - a hex fallback inside `var()` (`var(--danger, #ef4444)`): the palette names every colour;
// - a hex alpha added at run time (`` `#10b981${a}` ``, `` `${base}80` ``);
// - a gradient fading to `transparent` (`to-transparent`, `linear-gradient(…, transparent)`) outside
//   `theme.css`, where a fade is defined once;
// - `opacity` itself (an `opacity-*` or `backdrop-opacity-*` class, CSS `opacity:`, `filter: opacity()`,
//   the `opacity` style prop, shorthand or attribute, `setAttribute`/`setProperty("opacity", …)`),
//   unless its line says it fades a whole element for a state: a comment holding `colours: state fade`.
//   The marker covers its whole line, so a line holds one marked fade.
// The see-through colours a UI needs are tokens defined once, in `packages/ui/src/theme.css`:
// `--overlay` and the `--shadow-*` shadows. Their definitions there are the only exception.
// Comments are not read.
//
// `undefinedVariables` adds one more failure: a `var(--x)` colouring something while no stylesheet
// defines `--x`.
//
// ```sh
// node packages/ui/scripts/check-colours.mjs   # exit 1 and one line per finding
// ```

import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, extname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const SEGMENT = String.raw`(?:[a-z0-9]+|\$\{[^}]*\}|\[[^\]\s]+\]|\([^)\s]+\))`;
const ALPHA = String.raw`(?:\d+(?:\.\d+)?|\[[^\]\s]+\]|\([^)\s]+\)|\$\{[^}]*\})`;
const COLOUR_UTILITY = new RegExp(
  String.raw`(?<![\w-])(?:bg|text|border(?:-[xytrblse])?|ring|inset-ring|ring-offset|fill|stroke|from|via|to|outline|shadow|inset-shadow|drop-shadow|divide|decoration|caret|accent|placeholder)-${SEGMENT}(?:-${SEGMENT})*\/${ALPHA}`,
  "g",
);
/// A font size with a line height (`text-sm/6`, `text-[0.8rem]/5`, `text-(length:--x)/6`): the
/// brackets or parentheses must hold a length, or `text-[#10b981]/50` would pass as one.
const TEXT_SIZE_WITH_LEADING =
  /^text-(?:xs|sm|base|lg|\d?xl|2xs|3xs|\[(?:length:[^\]]+|\d*\.?\d+(?:px|rem|em|%|vh|vw|vmin|vmax|ch|ex|pt|lh|cqw|cqh)|calc\([^\]]*\))\]|\(length:[^)]+\))\//;
/// One argument of a colour function, with one level of parentheses inside (`var(--x)`, `calc(…)`).
const ARG = String.raw`(?:[^(),]|\([^()]*\))`;
/// `opacity` in every spelling that fades: a utility (`backdrop-opacity-*` too), a CSS declaration,
/// `filter: opacity(…)`, a style prop or attribute, a quoted key (`{ "opacity": … }`,
/// `style["opacity"]`), `setAttribute`/`setProperty("opacity", …)`.
const OPACITY =
  /(?<![\w-])(?:backdrop-)?opacity(?:-(?:\d+|\[[^\]\s]*\]|\([^)\s]*\)|\$\{[^}]*\})|\s*[:=(])|["'`]opacity["'`]\s*[:\]]|(?:setAttribute|setProperty)\(\s*["'`]opacity["'`]/g;
/// The shorthand style prop, `style={{ opacity }}`: code only, where CSS would read a property list.
/// Not a name in a list (`transition-[margin,opacity]`, `["opacity"]`) nor one destructured
/// (`const { opacity } = props`), which fade nothing.
const OPACITY_SHORTHAND = /(?<![\w.\-[])opacity(?=\s*[,}])(?![^{};]*\}\s*=(?!=))/g;
const OPACITY_FORMS = new Set([OPACITY, OPACITY_SHORTHAND]);
/// A gradient fading to `transparent`: defined once, in `theme.css`, beside the overlay.
const GRADIENT_TO_TRANSPARENT =
  /\b(?:repeating-)?(?:linear|radial|conic)-gradient\((?:[^()]|\((?:[^()]|\([^()]*\))*\))*?\btransparent\b|(?<![\w-])(?:from|via|to)-(?:transparent\b|\[transparent\])/gi;
const STATE_FADE = "colours: state fade";
const FORMS = [
  [COLOUR_UTILITY, "an opacity modifier on a colour utility"],
  [/(?<![\w-])(?:[a-z]+-)?(?:bg|text|border|ring|divide|placeholder)-opacity-\d+/g, "an opacity utility"],
  [/(?<![\w-])(?:fill|stroke|stop|flood)-?opacity\b/gi, "a fill or stroke opacity"],
  [/\b(?:rgba|hsla|color-mix)\(/gi, "a colour made by transparency"],
  [
    /\b(?:rgb|hsl|hwb|lab|lch|oklab|oklch|color)\((?:[^()]|\([^()]*\))*\/(?:[^()]|\([^()]*\))*\)/gi,
    "a colour with an alpha",
  ],
  [new RegExp(String.raw`\b(?:rgb|hsl)\(${ARG}*(?:,${ARG}*){3}\)`, "gi"), "a colour with an alpha"],
  [/(?<![&\w])#(?:[0-9a-f]{8}|[0-9a-f]{4})\b/gi, "a hex colour with an alpha"],
  [/#(?:[0-9a-f]{6}|[0-9a-f]{3})\$\{/gi, "a hex colour given an alpha at run time"],
  [
    /\$\{[^}]*(?:colou?r|hex|hue|base|tint|fill|stroke|bg|fg|accent|ink|shade|tone|surface|border|ring)[^}]*\}[0-9a-f]{2}(?![\w-])/gi,
    "a hex colour given an alpha at run time",
  ],
  [/var\(\s*--[\w-]+\s*,\s*#/g, "a hex fallback inside var()"],
  [GRADIENT_TO_TRANSPARENT, "a gradient fading to transparent"],
  [OPACITY, "an opacity not marked a state fade"],
  [OPACITY_SHORTHAND, "an opacity not marked a state fade"],
];

const THEME = "packages/ui/src/theme.css";
const isTheme = (file) => file.replaceAll("\\", "/").endsWith(THEME);

/// The `--overlay` and `--shadow-*` definitions the palette is allowed to make see-through.
const ALLOWED = /^(\s*)(--overlay|--shadow-[\w-]+)\s*:[^;]*;/gm;

const blank = (text) => text.replace(/[^\n]/g, " ");

function strip(file, text, allow = true) {
  let out = text.replace(/\/\*[\s\S]*?\*\//g, blank);
  if (!file.endsWith(".css")) out = out.replace(/(^|\s)\/\/.*$/gm, (m, lead) => lead + blank(m.slice(lead.length)));
  if (file.endsWith(".html")) out = out.replace(/<!--[\s\S]*?-->/g, blank);
  if (allow && isTheme(file)) out = out.replace(ALLOWED, blank);
  return out;
}

const lineOf = (text, index) => text.slice(0, index).split("\n").length;

/// Every place in one file where a colour is made by transparency: `{ line, form, text }`.
export function findings(file, text) {
  const body = strip(file, text);
  const lines = text.split("\n");
  const found = [];
  for (const [pattern, form] of FORMS)
    for (const match of body.matchAll(pattern)) {
      if (pattern === COLOUR_UTILITY && TEXT_SIZE_WITH_LEADING.test(match[0])) continue;
      if (pattern === OPACITY_SHORTHAND && file.endsWith(".css")) continue;
      if (pattern === GRADIENT_TO_TRANSPARENT && isTheme(file)) continue;
      const line = lineOf(body, match.index);
      if (OPACITY_FORMS.has(pattern) && lines[line - 1].includes(STATE_FADE)) continue;
      found.push({ line, form, text: match[0].trimEnd() });
    }
  return found.sort((a, b) => a.line - b.line);
}

/// Variables set at run time by what the apps use: Tailwind's and Radix's own.
const RUNTIME = /^--(?:tw|radix)-/;
const DEFINITION = /(?<![\w-])(--[\w-]+)["']?\s*:/g;
/// A CSS declaration that paints a colour, or sets a custom property (which may pass one on).
const CSS_COLOUR_DECLARATION =
  /(?<![\w-])(--[\w-]+|color|background(?:-color|-image)?|border(?:-[a-z-]+)?|outline(?:-color)?|fill|stroke|stop-color|flood-color|lighting-color|column-rule(?:-color)?|box-shadow|text-shadow|caret-color|text-decoration(?:-color)?|accent-color)\s*:([^;{}]*)/g;
/// A name built at run time (`var(--k-${kind})`) is left alone.
const VARIABLE = /var\(\s*(--[\w-]+)(?![\w-]|\$\{)/g;

/// Every `var(--x)` that colours something while no stylesheet defines `--x`: `{ file, line, text }`.
///
/// `sources` are `[path, text]` pairs, the checked files; `definitions` are further stylesheets that
/// only define variables (React Flow's own). In CSS a use is a colour declaration's value or a custom
/// property's; in code every `var()` written out counts (one whose name is built at run time doesn't).
export function undefinedVariables(sources, definitions = []) {
  const defined = new Set();
  for (const [file, text] of [...sources, ...definitions])
    for (const match of strip(file, text, false).matchAll(DEFINITION)) defined.add(match[1]);
  const found = [];
  for (const [file, text] of sources) {
    const body = strip(file, text);
    const values = file.endsWith(".css")
      ? [...body.matchAll(CSS_COLOUR_DECLARATION)].map((m) => [m.index + m[0].length - m[2].length, m[2]])
      : [[0, body]];
    for (const [offset, value] of values)
      for (const match of value.matchAll(VARIABLE)) {
        const name = match[1];
        if (defined.has(name) || RUNTIME.test(name)) continue;
        found.push({ file, line: lineOf(body, offset + match.index), text: `var(${name})` });
      }
  }
  return found;
}

const EXTENSIONS = new Set([".css", ".ts", ".tsx", ".js", ".mjs", ".html"]);

function* files(dir) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) yield* files(path);
    else if (EXTENSIONS.has(extname(entry.name))) yield path;
  }
}

/// The checked files under the repository root.
export function checkedFiles(root) {
  const paths = [...files(join(root, "packages/ui/src"))];
  for (const app of readdirSync(join(root, "apps"))) {
    const frontend = join(root, "apps", app, "frontend");
    if (!existsSync(join(frontend, "src"))) continue;
    paths.push(...files(join(frontend, "src")));
    if (existsSync(join(frontend, "index.html"))) paths.push(join(frontend, "index.html"));
  }
  return paths;
}

/// The stylesheets the apps import that define variables of their own: React Flow's.
export function externalDefinitions(root) {
  const path = join(root, "node_modules/@xyflow/react/dist/style.css");
  return existsSync(path) ? [[path, readFileSync(path, "utf8")]] : [];
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const root = join(dirname(fileURLToPath(import.meta.url)), "../../..");
  const sources = checkedFiles(root).map((path) => [path, readFileSync(path, "utf8")]);
  let count = 0;
  for (const [path, text] of sources)
    for (const { line, form, text: found } of findings(path, text)) {
      count++;
      process.stderr.write(`${relative(root, path)}:${line}: ${form}: ${found}\n`);
    }
  for (const { file, line, text } of undefinedVariables(sources, externalDefinitions(root))) {
    count++;
    process.stderr.write(`${relative(root, file)}:${line}: a colour no stylesheet defines: ${text}\n`);
  }
  if (count) {
    process.stderr.write(
      `\n${count} colour finding(s). Name a semantic token over a scale step instead (packages/ui/src/theme.css).\n`,
    );
    process.exit(1);
  }
}
