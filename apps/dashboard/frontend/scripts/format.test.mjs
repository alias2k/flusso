// Numbers with their units from the catalog (issue #581), in each language. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { formatBytes, formatDuration } from "../src/format.ts";
import { en } from "../src/locales/en.ts";
import { it as italian } from "../src/locales/it.ts";

/// A translator over `catalog` for messages with plain `{name}` arguments, as the unit messages are.
const translator =
  (catalog) =>
  (key, vars = {}) => {
    assert.ok(key in catalog, key);
    return catalog[key].replace(/\{(\w+)\}/g, (_, name) => String(vars[name]));
  };

test("durations take their units from the catalog: Italian writes days as g", () => {
  assert.equal(formatDuration(90061, "en", translator(en)), "1d 1h");
  assert.equal(formatDuration(90061, "it", translator(italian)), "1g 1h");
  assert.equal(formatDuration(412, "en", translator(en)), "6m 52s");
  assert.equal(formatDuration(4.2, "it", translator(italian)), "4,2s");
});

test("bytes take their units from the catalog", () => {
  assert.equal(formatBytes(3211264, "en", translator(en)), "3.1 MiB");
  assert.equal(formatBytes(3211264, "it", translator(italian)), "3,1 MiB");
  assert.equal(formatBytes(512, "en", translator(en)), "512 B");
  assert.equal(formatBytes(-2048, "en", translator(en)), "-2 KiB");
});
