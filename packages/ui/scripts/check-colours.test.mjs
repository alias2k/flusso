// The no-transparency check catches every form of a see-through colour, lets through what only
// looks like one, allows the palette's own shadows and overlay, and finds nothing in the tree.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { checkedFiles, findings } from "./check-colours.mjs";

const forms = (file, text) => findings(file, text).map((f) => f.text);

test("an opacity modifier on any colour utility is caught", () => {
  const caught = [
    "bg-muted/50",
    "text-muted-foreground/70",
    "bg-black/80",
    "hover:bg-destructive/90",
    "dark:aria-invalid:ring-destructive/40",
    "focus-visible:ring-ring/50",
    "border-border/60",
    "border-l-primary/40",
    "fill-current/30",
    "from-primary/10",
    "placeholder-muted/40",
    "bg-[var(--x)]/50",
    "bg-primary/[0.15]",
    "text-warn/(--alpha)",
  ];
  for (const utility of caught)
    assert.deepEqual(forms("a.tsx", `<p className="flex ${utility} px-2" />`), [utility.split(":").at(-1)], utility);
});

test("an opacity utility is caught", () => {
  assert.deepEqual(forms("a.tsx", `"bg-opacity-50 text-sm"`), ["bg-opacity-50"]);
});

test("a colour made by transparency is caught in CSS and in code", () => {
  for (const file of ["a.css", "a.ts"]) {
    for (const value of [
      "rgba(0, 0, 0, 0.4)",
      "hsla(0 0% 0% / 0.4)",
      "color-mix(in srgb, var(--accent) 40%, transparent)",
      "rgb(0 0 0 / 0.5)",
      "hsl(10 20% 30% / 50%)",
      "oklch(70% 0.1 200 / 0.3)",
      "#10b98124",
    ])
      assert.equal(findings(file, `const x = "${value}";\n.a { color: ${value}; }`).length, 2, `${value} in ${file}`);
  }
  assert.deepEqual(forms("a.css", ".a { color: #0008; }"), ["#0008"]);
});

test("what only looks like a see-through colour passes", () => {
  const clean = [
    `<p className="w-1/2 -translate-x-1/2 top-1/2 text-sm/6 bg-primary text-muted-foreground" />`,
    `const url = "https://example.com/a/b"; // rgba(0, 0, 0, 0.4) in a comment`,
    `/* bg-muted/50 and color-mix() in a block comment */`,
    `const c = "oklch(70% 0.1 200)"; const g = "rgb(16 185 129)"; const issue = "#1234";`,
    `<span className="bg-transparent border-transparent text-current" />`,
  ];
  for (const text of clean) assert.deepEqual(forms("a.tsx", text), [], text);
  assert.deepEqual(forms("a.css", ".a { color: oklch(70% 0.1 200); background: #10b981; }"), []);
});

test("only the palette may define the overlay and the shadows, and only those", () => {
  const palette = ":root {\n  --overlay: rgb(0 0 0 / 0.5);\n  --shadow-node: 0 1rem 2rem rgb(0 0 0 / 0.4);\n}\n";
  assert.deepEqual(forms("packages/ui/src/theme.css", palette), []);
  assert.equal(findings("apps/design/frontend/src/index.css", palette).length, 2);
  const other = ":root {\n  --selection: rgba(16, 185, 129, 0.35);\n}\n";
  assert.deepEqual(findings("packages/ui/src/theme.css", other), [
    { line: 2, form: "a colour made by transparency", text: "rgba(" },
  ]);
});

test("the web apps make no colour by transparency", () => {
  const root = fileURLToPath(new URL("../../..", import.meta.url));
  const files = checkedFiles(root);
  assert.ok(files.some((f) => f.endsWith("packages/ui/src/theme.css")));
  assert.ok(files.some((f) => f.includes("apps/dashboard/frontend/src")));
  assert.ok(files.some((f) => f.includes("apps/design/frontend/src")));
  const found = files.flatMap((f) => findings(f, readFileSync(f, "utf8")).map((x) => `${f}:${x.line} ${x.text}`));
  assert.deepEqual(found, []);
});
