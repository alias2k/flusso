// The no-transparency check catches every form of a see-through colour, lets through what only
// looks like one, allows the palette's own shadows and overlay, and finds nothing in the tree.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { checkedFiles, externalDefinitions, findings, undefinedVariables } from "./check-colours.mjs";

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
    "inset-ring-primary/50",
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

test("a colour with an alpha in any other syntax is caught", () => {
  for (const value of [
    "rgb(0, 0, 0, 0.5)",
    "hsl(0, 0%, 0%, 0.5)",
    "rgb(from var(--accent) r g b / 50%)",
    "oklch(from var(--accent) l c h / .5)",
  ])
    assert.equal(findings("a.css", `.a { color: ${value}; }`).length, 1, value);
  assert.deepEqual(forms("a.tsx", `const glow = "#0008";`), ["#0008"]);
  for (const value of [
    "rgb(0, 0, 0)",
    "hsl(0, 0%, 0%)",
    "rgb(from var(--accent) r g b)",
    "oklch(from var(--accent) l c h)",
  ])
    assert.deepEqual(forms("a.css", `.a { color: ${value}; }`), [], value);
});

test("a utility built at run time with an alpha is caught", () => {
  assert.deepEqual(forms("a.tsx", "const c = `bg-${hue}/50`;"), ["bg-${hue}/50"]);
  assert.deepEqual(forms("a.tsx", "const c = `text-muted-foreground/${alpha}`;"), ["text-muted-foreground/${alpha}"]);
  assert.deepEqual(forms("a.tsx", "const c = `bg-${hue} w-1/${n}`;"), []);
});

test("a fill or stroke opacity is caught in every spelling", () => {
  for (const text of [
    `<path fill-opacity="0.5" />`,
    `<path stroke-opacity="0.5" />`,
    `<path fillOpacity={0.5} />`,
    `<path strokeOpacity={0.5} />`,
  ])
    assert.equal(findings("a.tsx", text).length, 1, text);
  assert.equal(findings("a.css", ".a { fill-opacity: 0.5; }").length, 1);
  assert.deepEqual(forms("a.tsx", `<path fill="var(--accent)" stroke="var(--border)" />`), []);
});

test("opacity passes only where its line names a whole-element state fade", () => {
  for (const [file, text] of [
    ["a.tsx", `<p className="disabled:opacity-50" />`],
    ["a.tsx", `<path opacity="0.5" />`],
    ["a.tsx", `const style = { opacity: 0.5 };`],
    ["a.css", ".a { opacity: 0.5; }"],
  ]) {
    assert.equal(findings(file, text).length, 1, text);
    const marked = file.endsWith(".css") ? `${text} /* colours: state fade */` : `${text} // colours: state fade`;
    assert.deepEqual(findings(file, marked), [], marked);
  }
  assert.deepEqual(forms("a.tsx", `<p className="transition-opacity" />`), []);
});

test("a hex fallback inside var() is caught", () => {
  assert.deepEqual(forms("a.css", ".a { color: var(--danger, #ef4444); }"), ["var(--danger, #"]);
  assert.deepEqual(forms("a.css", ".a { color: var(--danger, var(--error)); }"), []);
});

test("a colour no stylesheet defines is caught", () => {
  const theme = ["theme.css", ":root {\n  --text: #fff;\n  --overlay: rgb(0 0 0 / 0.5);\n}\n"];
  const found = (file, text, external = []) =>
    undefinedVariables([theme, [file, text]], external).map((f) => `${f.line} ${f.text}`);
  assert.deepEqual(found("a.css", ".a {\n  color: var(--fg);\n}"), ["2 var(--fg)"]);
  assert.deepEqual(found("a.css", ".a { --x: var(--ring); }"), ["1 var(--ring)"]);
  assert.deepEqual(found("a.ts", `const c = "var(--background)";`), ["1 var(--background)"]);
  assert.deepEqual(found("a.css", ".a { color: var(--text); background: var(--overlay); }"), []);
  assert.deepEqual(found("a.css", ".a { width: var(--size); }"), []);
  assert.deepEqual(found("a.tsx", "const c = `var(--k-${kind})`; const w = `var(--tw-shadow)`;"), []);
  assert.deepEqual(found("a.css", ".a { color: var(--xy-edge); }", [["rf.css", ".rf { --xy-edge: #b1b1b7; }"]]), []);
});

test("what only looks like a see-through colour passes", () => {
  const clean = [
    `<p className="w-1/2 -translate-x-1/2 top-1/2 text-sm/6 bg-primary text-muted-foreground" />`,
    `const url = "https://example.com/a/b"; // rgba(0, 0, 0, 0.4) in a comment`,
    `/* bg-muted/50 and color-mix() in a block comment */`,
    `const c = "oklch(70% 0.1 200)"; const g = "rgb(16 185 129)"; const issue = "#123"; const pr = "#12345";`,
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
  const sources = files.map((f) => [f, readFileSync(f, "utf8")]);
  assert.deepEqual(undefinedVariables(sources, externalDefinitions(root)), []);
});

test("a colour utility with a line-height-like modifier is caught unless its size is a length", () => {
  for (const utility of [
    "text-[#10b981]/50",
    "text-[var(--accent)]/50",
    "text-[color:var(--accent)]/50",
    "text-(--accent)/50",
    "text-(color:--accent)/50",
  ])
    assert.deepEqual(forms("a.tsx", `<p className="${utility}" />`), [utility], utility);
  for (const utility of [
    "text-sm/6",
    "text-[0.8rem]/5",
    "text-[14px]/6",
    "text-[length:var(--size)]/6",
    "text-(length:--x)/6",
    "text-[calc(1rem+2px)]/6",
  ])
    assert.deepEqual(forms("a.tsx", `<p className="${utility}" />`), [], utility);
});

test("every other spelling of opacity is caught unless marked a state fade", () => {
  for (const [file, text] of [
    ["a.tsx", "<p style={{ opacity }} />"],
    ["a.tsx", "const style = { color, opacity };"],
    ["a.ts", `el.setAttribute("opacity", "0.5");`],
    ["a.ts", `el.style.setProperty("opacity", "0.5");`],
    ["a.css", ".a { filter: opacity(50%); }"],
    ["a.tsx", `<p className="[filter:opacity(0.5)]" />`],
    ["a.tsx", `<p className="backdrop-opacity-50" />`],
  ]) {
    assert.equal(findings(file, text).length, 1, text);
    const marked = file.endsWith(".css") ? `${text} /* colours: state fade */` : `${text} // colours: state fade`;
    assert.deepEqual(findings(file, marked), [], marked);
  }
  for (const text of [
    "const opacityLevel = 1;",
    "const { opacityLevel } = props;",
    `<p className="transition-opacity" />`,
  ])
    assert.deepEqual(forms("a.tsx", text), [], text);
});

test("a gradient fading to transparent is caught outside the palette", () => {
  for (const text of [
    `<p className="bg-gradient-to-b from-panel to-transparent" />`,
    `<p className="via-transparent" />`,
    `const g = "linear-gradient(to bottom, var(--panel), transparent)";`,
    `const g = "radial-gradient(circle, var(--accent) 0%, transparent 70%)";`,
  ])
    assert.equal(findings("a.tsx", text).length, 1, text);
  assert.equal(findings("a.css", ".a { background: linear-gradient(var(--panel), transparent); }").length, 1);
  const fade = ":root {\n  --fade: linear-gradient(to bottom, var(--panel), transparent);\n}\n";
  assert.deepEqual(forms("packages/ui/src/theme.css", fade), []);
  assert.deepEqual(forms("a.tsx", `<p className="bg-transparent border-transparent" />`), []);
});

test("a hex colour given an alpha at run time is caught", () => {
  assert.equal(findings("a.ts", "const c = `#10b981${alpha}`;").length, 1);
  assert.equal(findings("a.ts", "const c = `#fff${a}`;").length, 1);
  assert.equal(findings("a.ts", "const c = `${baseColour}80`;").length, 1);
  assert.equal(findings("a.ts", "const c = `${color}cc`;").length, 1);
  assert.deepEqual(forms("a.ts", "const id = `${count}80`; const n = `#${issue}`;"), []);
});

test("a colour no stylesheet defines is caught in every colour property", () => {
  for (const property of ["stop-color", "column-rule", "column-rule-color", "flood-color", "lighting-color"])
    assert.deepEqual(
      undefinedVariables([["a.css", `.a { ${property}: var(--nope); }`]], []).map((f) => f.text),
      ["var(--nope)"],
      property,
    );
});

test("the second review's slips are caught and its false alarms pass", () => {
  for (const [file, text] of [
    ["a.tsx", `<p className="bg-gradient-to-r from-panel to-[transparent]" />`],
    ["a.tsx", `<p className="from-[transparent] to-panel" />`],
    ["a.ts", `const g = "linear-gradient(var(--a, var(--b)), transparent)";`],
    ["a.ts", "const c = `${accent}80`;"],
    ["a.tsx", `<p style={{ "opacity": 0.5 }} />`],
    ["a.ts", `el.style["opacity"] = "0.5";`],
  ])
    assert.equal(findings(file, text).length, 1, text);
  for (const text of [
    `<p className="transition-[opacity,transform]" />`,
    `<p className="transition-[margin,opacity]" />`,
    `const props = ["opacity", "transform"];`,
    "const { opacity } = props;",
    "const { color, opacity } = props;",
  ])
    assert.deepEqual(forms("a.tsx", text), [], text);
});
