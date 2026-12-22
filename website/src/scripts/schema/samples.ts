/**
 * The code the schema section shows. The schema and the config are real: `flusso check --offline` passes on them, and the
 * mapping is what the OpenSearch sink creates for that schema, with an ellipsis where a value is cut.
 */
export const FIELDS = ["email", "fullName", "orders", "total", "orderCount"] as const;

export type Field = (typeof FIELDS)[number];

/** A line of code, or the lines that belong to one field. */
export type Code = string | { readonly field: Field; readonly lines: readonly Code[] };

export const SCHEMA: readonly Code[] = [
  "version: 1",
  "table: users",
  "primary_key: id",
  "fields:",
  { field: "email", lines: ["  - keyword: email", "    required: true", "    transforms: [lowercase, trim]"] },
  { field: "fullName", lines: ["  - text: fullName", "    column: full_name", "    required: false"] },
  {
    field: "orders",
    lines: [
      "  - has_many: orders",
      "    table: orders",
      "    foreign_key: user_id",
      "    primary_key: id",
      "    filters:",
      "      - { column: status, op: neq, value: cancelled }",
      "    fields:",
      "      - enum: status",
      "        required: true",
      { field: "total", lines: ["      - decimal: total", "        required: true"] },
    ],
  },
  {
    field: "orderCount",
    lines: [
      "  - count: orderCount",
      "    table: orders",
      "    foreign_key: user_id",
      "    filters:",
      "      - { column: status, op: neq, value: cancelled }",
    ],
  },
];

export const MAPPING: readonly Code[] = [
  "{",
  '  "dynamic": "strict",',
  '  "properties": {',
  {
    field: "email",
    lines: [
      '    "email": {',
      '      "type": "keyword",',
      '      "fields": { "text": …, "keyword_lowercase": … }',
      "    },",
    ],
  },
  {
    field: "fullName",
    lines: [
      '    "fullName": {',
      '      "type": "text",',
      '      "analyzer": "flusso_text",',
      '      "fields": { "keyword": …, "keyword_lowercase": … }',
      "    },",
    ],
  },
  {
    field: "orders",
    lines: [
      '    "orders": {',
      '      "type": "nested",',
      '      "properties": {',
      '        "status": { "type": "keyword", "fields": … },',
      { field: "total", lines: ['        "total": { "type": "double" }'] },
      "      }",
      "    },",
    ],
  },
  { field: "orderCount", lines: ['    "orderCount": { "type": "long" }'] },
  "  }",
  "}",
];

export const CONFIG: readonly Code[] = [
  "[source]",
  'type = "postgres"',
  'connection_url = { env = "DATABASE_URL" }',
  "",
  "[sinks.search]",
  'type = "opensearch"',
  'url = { env = "OPENSEARCH_URL" }',
  "",
  "[sinks.events]",
  'type = "stdout"',
  "backfill = false",
  "",
  "[[index]]",
  'name = "users"',
  'schema = "users.schema.yml"',
  "enabled = true",
];

/** The lines one field owns, for showing its mapping alone. */
export function linesOf(code: readonly Code[], field: Field): readonly Code[] {
  for (const part of code) {
    if (typeof part === "string") continue;
    if (part.field === field) return [part];
    const inner = linesOf(part.lines, field);
    if (inner.length > 0) return inner;
  }
  return [];
}
