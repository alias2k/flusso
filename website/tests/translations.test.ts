/** What the type check cannot see in a translation: its placeholders, its marks, and text left in English. */
import assert from "node:assert/strict";
import { test } from "node:test";
import en from "../src/i18n/locales/en/index.ts";
import { DEFAULT_LOCALE, LOCALES } from "../src/i18n/locales.ts";

type Entry = [path: string, text: string];

function entries(node: unknown, path = ""): Entry[] {
  if (typeof node === "string") return [[path, node]];
  return Object.entries(node as object).flatMap(([key, value]) => entries(value, path ? `${path}.${key}` : key));
}

function found(text: string, pattern: RegExp): string[] {
  return [...text.matchAll(pattern)].map(([match]) => match).sort();
}

const english = new Map(entries(en));

for (const locale of LOCALES.filter((other) => other !== DEFAULT_LOCALE)) {
  test(`${locale} keeps every placeholder, code span and mark of the English text`, async () => {
    const { default: catalog } = await import(`../src/i18n/locales/${locale}/index.ts`);

    for (const [path, text] of entries(catalog)) {
      const source = english.get(path);
      assert.ok(source !== undefined, `${locale}: ${path} is not in the English catalog`);
      assert.ok(text.trim(), `${locale}: ${path} is empty`);
      assert.deepEqual(found(text, /\{\w+\}/g), found(source, /\{\w+\}/g), `${locale}: ${path}`);
      assert.deepEqual(found(text, /`[^`]+`/g), found(source, /`[^`]+`/g), `${locale}: ${path}`);
      assert.equal(text.split("*").length % 2, 1, `${locale}: ${path} leaves a * open`);
    }
  });

  test(`${locale} is translated`, async () => {
    const { default: catalog } = await import(`../src/i18n/locales/${locale}/index.ts`);

    const same = entries(catalog).filter(([path, text]) => text.length > 24 && text === english.get(path));

    assert.deepEqual(same, []);
  });
}
