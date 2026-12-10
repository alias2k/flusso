#!/usr/bin/env node
// Guards translations: every `t("…")` key the UI uses must exist in the English
// base catalog, and every other locale must define exactly the same key set.
// Each app's `npm run check:i18n` calls `checkI18n` over its own sources and
// catalogs; run directly, this checks the shared package itself, which ships no
// catalog, so it may use no key at all.
//
// This is what keeps "a new feature must ship its translations" honest: add a
// string without a key, or a key without translating it in every locale, and
// this fails.

import { readFileSync, readdirSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const BASE = "en";

// Keys are namespaced (`topbar.save`); values almost never match that shape at
// token start, so this reliably extracts the catalog's keys without parsing TS.
const keyRe = /["']([a-z][a-zA-Z]*\.[a-zA-Z_]+)["']\s*:/g;

function catalogKeys(file) {
  const keys = new Set();
  for (const m of readFileSync(file, "utf8").matchAll(keyRe)) keys.add(m[1]);
  return keys;
}

// `i18n.tsx` documents the `t("ns.key")` call shape, so it is no use site.
function usedKeys(sources, indirect) {
  const used = new Set();
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, entry.name);
      if (entry.isDirectory()) {
        if (entry.name !== "locales") walk(p);
      } else if (/\.tsx?$/.test(entry.name) && entry.name !== "i18n.tsx") {
        const s = readFileSync(p, "utf8");
        // `t("ns.key"` translator calls (word boundary excludes set("…") etc.)…
        for (const m of s.matchAll(/(?<![A-Za-z0-9_])t\(\s*["']([a-z][a-zA-Z]*\.[a-zA-Z_]+)["']/g)) used.add(m[1]);
        // …plus keys an app references indirectly, through a lookup table.
        for (const re of indirect) for (const m of s.matchAll(re)) used.add(m[1]);
      }
    }
  };
  for (const dir of sources) walk(dir);
  return used;
}

/// Check the keys used under `sources` against the catalogs in `locales` (one
/// `<lang>.ts` each, `en.ts` the base), or, with no `locales`, that no key is
/// used. `indirect` lists extra global regexes whose first group is a key.
/// Prints what it found; returns the process exit code.
export function checkI18n({ sources, locales, indirect = [] }) {
  const used = usedKeys(sources, indirect);
  const errors = [];
  const warnings = [];

  if (!locales) {
    for (const key of used) errors.push(`used, but this package ships no catalog: "${key}"`);
    if (errors.length) return report(errors, warnings, "Keep shared components free of `t()` keys.");
    console.log(`✓ i18n: no keys used.`);
    return 0;
  }

  const names = readdirSync(locales)
    .filter((f) => /\.ts$/.test(f))
    .map((f) => f.replace(/\.ts$/, ""));
  const base = catalogKeys(join(locales, `${BASE}.ts`));

  for (const key of used) if (!base.has(key)) errors.push(`used in UI but missing from ${BASE}.ts: "${key}"`);
  for (const key of base) if (!used.has(key)) warnings.push(`in ${BASE}.ts but unused in the UI: "${key}"`);

  for (const loc of names) {
    if (loc === BASE) continue;
    const keys = catalogKeys(join(locales, `${loc}.ts`));
    for (const key of base) if (!keys.has(key)) errors.push(`missing translation in ${loc}.ts: "${key}"`);
    for (const key of keys) if (!base.has(key)) errors.push(`extra key in ${loc}.ts (not in ${BASE}.ts): "${key}"`);
  }

  const where = relative(process.cwd(), locales) || ".";
  if (errors.length) return report(errors, warnings, `Add the key to every locale in ${where}/.`);
  report(errors, warnings);
  console.log(`✓ i18n: ${used.size} keys used, ${base.size} in ${BASE}, ${names.length} locales in lockstep.`);
  return 0;
}

function report(errors, warnings, hint) {
  if (warnings.length) {
    console.warn(`⚠ ${warnings.length} unused key(s):`);
    for (const w of warnings) console.warn(`  ${w}`);
  }
  if (!errors.length) return 0;
  console.error(`\n✘ i18n check failed (${errors.length}):`);
  for (const e of errors) console.error(`  ${e}`);
  console.error(`\n${hint}`);
  return 1;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const here = dirname(fileURLToPath(import.meta.url));
  process.exit(checkI18n({ sources: [join(here, "..", "src")] }));
}
