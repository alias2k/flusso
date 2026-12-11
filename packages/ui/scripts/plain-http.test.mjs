// What the shared helpers do in a page served over plain HTTP, where the
// browser leaves out `crypto.randomUUID` and `navigator.clipboard`.
import assert from "node:assert/strict";
import { afterEach, test } from "node:test";

import { copyText } from "../src/clipboard.ts";
import { randomId } from "../src/id.ts";

const real = new Map(
  ["crypto", "navigator", "document"].map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)]),
);

const stand = (name, value) => Object.defineProperty(globalThis, name, { value, configurable: true });

afterEach(() => {
  for (const [name, descriptor] of real) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete globalThis[name];
  }
});

test("an id needs no secure context and no two are alike", () => {
  const { getRandomValues } = crypto;
  stand("crypto", { getRandomValues: getRandomValues.bind(crypto) });

  const ids = Array.from({ length: 1000 }, randomId);

  assert.equal(new Set(ids).size, ids.length);
  for (const id of ids) assert.match(id, /^[0-9a-f]{32}$/);
});

test("text is copied through the copy command where there is no clipboard", async () => {
  let listener;
  const copied = [];
  stand("navigator", {});
  stand("document", {
    addEventListener: (_, f) => (listener = f),
    removeEventListener: () => (listener = undefined),
    execCommand: () =>
      listener({
        clipboardData: { setData: (type, text) => copied.push([type, text]) },
        preventDefault() {},
        stopImmediatePropagation() {},
      }),
  });

  assert.equal(await copyText("a: 1\n"), true);
  assert.deepEqual(copied, [["text/plain", "a: 1\n"]]);
  assert.equal(listener, undefined);
});

test("a copy the browser refuses answers false", async () => {
  stand("navigator", { clipboard: { writeText: () => Promise.reject(new Error("no")) } });
  assert.equal(await copyText("a"), false);

  stand("navigator", {});
  stand("document", { addEventListener() {}, removeEventListener() {}, execCommand: () => false });
  assert.equal(await copyText("a"), false);
});
