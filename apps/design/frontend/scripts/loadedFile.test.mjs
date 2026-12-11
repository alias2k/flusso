// Which loaded file an index of the edited config came from.
import assert from "node:assert/strict";
import { test } from "node:test";

import { loadedFile, withRowIds } from "../src/model/loadedFile.ts";

const rows = [
  { id: "1", name: "users", schema: "users.schema.yml" },
  { id: "2", name: "orders", schema: "gone.schema.yml" },
];
const files = withRowIds([{ name: "users" }, { name: "orders", error: "not found" }], rows);

test("a renamed index keeps the error its file loaded with", () => {
  const renamed = [rows[0], { ...rows[1], name: "purchases" }];

  assert.equal(loadedFile(files, renamed, "purchases")?.error, "not found");
  assert.equal(loadedFile(files, renamed, "orders"), undefined);
});

test("a new index named as a removed one loaded nothing", () => {
  const replaced = [rows[0], { id: "3", name: "orders", schema: "orders.schema.yml" }];

  assert.equal(loadedFile(files, replaced, "orders"), undefined);
});
