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

/// A document whose copy command works as WebKit's does: with nothing selected,
/// it runs only where the page prevented `beforecopy`.
function webkitDocument(clipboard) {
  const page = new EventTarget();
  page.execCommand = (command) => {
    const before = new Event(`before${command}`, { cancelable: true });
    page.dispatchEvent(before);
    if (!before.defaultPrevented) return false;
    const event = new Event(command, { cancelable: true });
    event.clipboardData = { setData: (type, text) => clipboard.push([type, text]) };
    page.dispatchEvent(event);
    return event.defaultPrevented;
  };
  return page;
}

test("text is copied through the copy command where there is no clipboard", async () => {
  const clipboard = [];
  const page = webkitDocument(clipboard);
  stand("navigator", {});
  stand("document", page);

  assert.equal(await copyText("a: 1\n"), true);
  assert.deepEqual(clipboard, [["text/plain", "a: 1\n"]]);
  assert.equal(page.execCommand("copy"), false, "the page's own copies are left alone");
});

test("a copy the browser refuses answers false", async () => {
  stand("navigator", { clipboard: { writeText: () => Promise.reject(new Error("no")) } });
  assert.equal(await copyText("a"), false);

  stand("navigator", {});
  stand("document", { addEventListener() {}, removeEventListener() {}, execCommand: () => false });
  assert.equal(await copyText("a"), false);
});
