// No colour is made by transparency in flusso's web apps (issue #589).
//
// Scans `packages/ui/src` and each app's `frontend/src` + `index.html` and fails on:
// - an opacity modifier on a colour utility (`bg-muted/50`, `hover:text-x/[0.3]`, `bg-[…]/40`);
// - a `*-opacity-<n>` utility;
// - `rgba()`, `hsla()`, `color-mix()`, an alpha in `rgb()`/`hsl()`/`oklch()`/`oklab()`;
// - a hex colour with alpha (`#rrggbbaa`, and `#rgba` in CSS).
// The see-through colours a UI needs are tokens defined once, in `packages/ui/src/theme.css`:
// `--overlay` and the `--shadow-*` shadows. Their definitions there are the only exception.
// Comments are not read.
//
// ```sh
// node packages/ui/scripts/check-colours.mjs   # exit 1 and one line per finding
// ```

import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, extname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const COLOUR_UTILITY =
  /(?<![\w-])(?:bg|text|border(?:-[xytrblse])?|ring|ring-offset|fill|stroke|from|via|to|outline|shadow|inset-shadow|drop-shadow|divide|decoration|caret|accent|placeholder)-(?:[a-z0-9]+(?:-[a-z0-9]+)*|\[[^\]\s]+\]|\([^)\s]+\))\/(?:\d+(?:\.\d+)?|\[[^\]\s]+\]|\([^)\s]+\))/g;
const TEXT_SIZE_WITH_LEADING = /^text-(?:xs|sm|base|lg|\d?xl|2xs|3xs|\[[^\]]+\])\//;
const FORMS = [
  [COLOUR_UTILITY, "an opacity modifier on a colour utility"],
  [/(?<![\w-])(?:[a-z]+-)?(?:bg|text|border|ring|divide|placeholder)-opacity-\d+/g, "an opacity utility"],
  [/\b(?:rgba|hsla|color-mix)\(/gi, "a colour made by transparency"],
  [/\b(?:rgb|hsl|hwb|lab|lch|oklab|oklch|color)\([^)]*\/[^)]*\)/gi, "a colour with an alpha"],
  [/#[0-9a-f]{8}\b/gi, "a hex colour with an alpha"],
];
const CSS_ONLY = [[/#[0-9a-f]{4}\b/gi, "a hex colour with an alpha"]];

/// The `--overlay` and `--shadow-*` definitions the palette is allowed to make see-through.
const ALLOWED = /^(\s*)(--overlay|--shadow-[\w-]+)\s*:[^;]*;/gm;

const blank = (text) => text.replace(/[^\n]/g, " ");

function strip(file, text) {
  let out = text.replace(/\/\*[\s\S]*?\*\//g, blank);
  if (!file.endsWith(".css")) out = out.replace(/(^|\s)\/\/.*$/gm, (m, lead) => lead + blank(m.slice(lead.length)));
  if (file.endsWith(".html")) out = out.replace(/<!--[\s\S]*?-->/g, blank);
  if (file.replaceAll("\\", "/").endsWith("packages/ui/src/theme.css")) out = out.replace(ALLOWED, blank);
  return out;
}

/// Every place in one file where a colour is made by transparency: `{ line, form, text }`.
export function findings(file, text) {
  const body = strip(file, text);
  const found = [];
  for (const [pattern, form] of file.endsWith(".css") ? [...FORMS, ...CSS_ONLY] : FORMS)
    for (const match of body.matchAll(pattern)) {
      if (pattern === COLOUR_UTILITY && TEXT_SIZE_WITH_LEADING.test(match[0])) continue;
      found.push({ line: body.slice(0, match.index).split("\n").length, form, text: match[0] });
    }
  return found.sort((a, b) => a.line - b.line);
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

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const root = join(dirname(fileURLToPath(import.meta.url)), "../../..");
  let count = 0;
  for (const path of checkedFiles(root))
    for (const { line, form, text } of findings(path, readFileSync(path, "utf8"))) {
      count++;
      process.stderr.write(`${relative(root, path)}:${line}: ${form}: ${text}\n`);
    }
  if (count) {
    process.stderr.write(
      `\n${count} colour(s) made by transparency. Name a semantic token over a scale step instead (packages/ui/src/theme.css).\n`,
    );
    process.exit(1);
  }
}
