/** Turns the sample code into HTML at build time: coloured tokens, one element per line, one block per field. */
import type { Code } from "./samples";

export type Language = "yaml" | "json" | "toml";

interface Rule {
  readonly kind: string;
  readonly pattern: string;
}

/** The first rule that matches wins, so a field's type is found before the plain keys and values. */
const RULES: Record<Language, readonly Rule[]> = {
  yaml: [
    { kind: "type", pattern: "(?<=- )(?:keyword|text|has_many|enum|decimal|count)(?=:)" },
    { kind: "name", pattern: "(?<=- (?:keyword|text|has_many|enum|decimal|count): )\\w+" },
    { kind: "key", pattern: "\\w+(?=:)" },
    { kind: "literal", pattern: "\\b(?:true|false|\\d+)\\b" },
    { kind: "value", pattern: "\\w+" },
  ],
  json: [
    { kind: "type", pattern: '(?<="type": )"\\w+"' },
    { kind: "key", pattern: '"(?:type|fields|analyzer|properties|dynamic|text|keyword|keyword_lowercase)"(?=:)' },
    { kind: "name", pattern: '"\\w+"(?=:)' },
    { kind: "value", pattern: '"[^"]*"' },
  ],
  toml: [
    { kind: "type", pattern: "^\\[.+\\]$" },
    { kind: "key", pattern: "\\w+(?= =)" },
    { kind: "value", pattern: '"[^"]*"' },
    { kind: "literal", pattern: "\\b(?:true|false)\\b" },
  ],
};

function escape(text: string): string {
  return text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
}

function colour(line: string, language: Language): string {
  const rules = RULES[language];
  const any = new RegExp(rules.map((rule) => `(${rule.pattern})`).join("|"), "g");
  let html = "";
  let end = 0;
  for (const match of line.matchAll(any)) {
    const kind = rules[match.slice(1).findIndex((group) => group !== undefined)]?.kind;
    html += `${escape(line.slice(end, match.index))}<span class="tok-${kind}">${escape(match[0])}</span>`;
    end = match.index + match[0].length;
  }
  return html + escape(line.slice(end));
}

function renderLine(line: string, language: Language): string {
  const indent = line.length - line.trimStart().length;
  return `<span class="line" style="--indent:${indent}">${colour(line, language)}</span>`;
}

/** The field's first line, as the button that selects it. */
function renderHandle(line: string, language: Language, pressed: string): string {
  return `<button type="button" class="handle" aria-pressed="${pressed}">${renderLine(line, language)}</button>`;
}

export function renderCode(code: readonly Code[], language: Language, selected = ""): string {
  return code
    .map((part) => {
      if (typeof part === "string") return renderLine(part, language);
      const on = part.field === selected ? " data-on" : "";
      return `<span class="block" data-field="${part.field}"${on}>${renderCode(part.lines, language, selected)}</span>`;
    })
    .join("");
}

/** Like `renderCode`, with every field block opened by a button. */
export function renderSelectable(code: readonly Code[], language: Language, selected: string): string {
  return code
    .map((part) => {
      if (typeof part === "string") return renderLine(part, language);
      const [first, ...rest] = part.lines;
      const isOn = part.field === selected;
      const handle = typeof first === "string" ? renderHandle(first, language, String(isOn)) : "";
      const body = renderSelectable(rest, language, selected);
      return `<span class="block" data-field="${part.field}"${isOn ? " data-on" : ""}>${handle}${body}</span>`;
    })
    .join("");
}
