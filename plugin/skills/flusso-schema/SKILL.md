---
name: flusso-schema
description: Author or edit a flusso `*.schema.yml` or `flusso.toml`. Use when creating, editing or reviewing one — type-first fields, joins, aggregates, geo, filters, soft-delete, validation.
---

# Authoring flusso schemas

flusso syncs OpenSearch from Postgres off declarative files. You write two kinds:

- **`flusso.toml`** — one per deployment: the source DB, the sink(s), which indexes to build.
- **`*.schema.yml`** — one per index: a single search document — its root table, fields, and how related tables fold in.

`schema::load("flusso.toml")` reads the config and every schema it references, validates both, and produces the index mapping with no database needed.

**Don't want to hand-write the grammar?** `flusso-design --config flusso.toml` (a program of its own: `cargo install flusso-design`, or the Docker image `alias2k/flusso-design`) opens a local, database-aware web UI that authors both file kinds — pick tables and columns from the live database, preview the resulting document and mapping, and save the files in place (a save writes only the edit, keeping comments and untouched formatting). It's the no-grammar path to a correct schema; this skill is still the reference for what the files mean and for reviewing/refining them by hand.

## First: wire live validation

Put this at the top of **every** `*.schema.yml`:

```yaml
# yaml-language-server: $schema=https://alias2k.github.io/flusso/schemas/vMAJOR.MINOR/index.schema.yml
```

**`vMAJOR.MINOR` is a placeholder: replace it with the version the project runs, never copy a
number from an example and never use `main`.** Resolve it, in order:

1. the `flusso-config` version in the project's `Cargo.lock` (the schemas are published under that
   crate's version);
2. else `flusso --version`, or the `flusso-cli` pin in `Cargo.toml`, a Dockerfile, a Helm value or
   a compose file.

Use its `vMAJOR.MINOR`: the alias follows the newest patch of that line, so the editor gets fixes
and never a format the running flusso does not read. `vMAJOR.MINOR.PATCH` is the byte-exact pin.
If the version cannot be found, ask; do not guess.

**Keep it aligned.** A modeline or `.taplo.toml` rule that names another version than the one the
project runs is out of date: say so and offer to update every one of them together (after a flusso
upgrade, all of them move). A schema older than the running flusso reports valid keys as errors.

TOML has no modeline, so wire `flusso.toml` once via `.taplo.toml` at the project root:

```toml
[[rule]]
include = ["**/flusso.toml"]
[rule.schema]
path = "https://alias2k.github.io/flusso/schemas/vMAJOR.MINOR/config.schema.json"
```

**Offer to add that `.taplo.toml`, and add it only once the user agrees** — it is project-wide editor
config they own. Never write it unprompted.

Offline alternative: `flusso schema index > index.schema.yml` and point `$schema=./index.schema.yml`
at the local copy. Never reference a schema in another checkout through a `../../` path that escapes
this project.

Validate before declaring done:

```sh
flusso check --config flusso.toml            # validates; errors last, one summary line
flusso check --config flusso.toml --offline  # skip the DB; format and rules only
flusso show mapping --config flusso.toml     # typed mapping + indexed-field counts (no DB)
```

Against a live DB this also confirms each declared type and nullability against the real columns.
The structured forms below beat raw SQL because `check` can reason about them.

## The one rule that explains the whole format: type-first

Every field is written **type-first** — a single **type key** whose value is the document key, plus the siblings that type allows:

```yaml
fields:
  - keyword: email          # type `keyword`, document key `email`
    required: true
  - text: bio               # analyzed full text
    required: false
  - integer: age
    required: false
```

There is **exactly one type key per field**. There is **no** `- field: x` + `type:` form. Adding a sibling the type doesn't allow is a load-time error.

## Schema file skeleton

```yaml
# yaml-language-server: $schema=https://alias2k.github.io/flusso/schemas/vMAJOR.MINOR/index.schema.yml
version: 1            # required; only 1 is supported
table: users          # required; the root table
schema: public        # optional; defaults to public
primary_key: id       # needed for the doc id AND for relations/reverse-resolution
fields:               # required
  - integer: id
    required: true
  - keyword: email
    required: true
```

If you use any join or aggregate, you **must** set `primary_key` — reverse resolution depends on it.

## Choosing a scalar type

| Want | Use |
| --- | --- |
| Exact match / sort / aggregation | `keyword` |
| Natural-language search (bios, descriptions) | `text` |
| Codes / SKUs / statuses, searchable by parts (`C-01234` ↔ `01234`) | `identifier` |
| Closed string set (optionally order-sorted) | `enum` |
| Numbers | `short` `integer` `long` `float` `double` `decimal` |
| Time | `date` `timestamp` |
| Other | `boolean` `uuid` `binary` `json` |
| None of the above | `custom` (declare `postgres:` + `opensearch:`) |

`decimal` keeps every digit in `_source` but is **indexed** as an OpenSearch `double`; when exact search, sort or aggregation matters use a `custom` `scaled_float` (see `examples/aggregate.schema.yml`). A bare column with no type defaults to `keyword`.

Scalar/`geo` siblings: `required`, `column` (source column, defaults to the document key), `transforms` (`lowercase`, `trim`), `default`, `options` (extra OpenSearch mapping props). `subfields: false` (only `text`/`keyword`/`uuid`) maps that field without the sink's auto subfields — owned meaning: the [Field types reference](https://alias2k.github.io/flusso/main/reference/field-types.html#subfields).

**A column holding an array** (`text[]`, `integer[]`, a `jsonb` array) takes `array: true` on its scalar, `enum`, `custom` or `json` field. The mapping stays the element type; the document drops null elements and wraps a lone value; `transforms` apply to each element; `default` is a list (`default: [general]`). Without it the schema says one value while the index holds a list, so a consumer reading by the schema fails on it: `flusso check` reports it as an error (`flusso run` still starts, `--strict` refuses). Not on `geo`/`map`/`object`/`constant`/joins/aggregates. Owned meaning: the [array reference](https://alias2k.github.io/flusso/main/reference/field-types.html#array).

An `enum` takes an optional `variants:` list — its values in rank order (`variants: [low, medium, high]`). Given it, the field sorts by that order instead of alphabetically (the rank is prebaked into the index; the query side's `Enum` handle `.asc()`/`.desc()` uses it automatically). Omit it for a plain keyword-like enum. Variants must be unique and free of `=>`/newlines; a stored value not in the list sorts after the declared ones. Changing the list rotates the index like any schema change. (Read-side: a Rust enum may cover the list partially; `#[flusso(keyword, exhaustive)]` on it demands full coverage — see the flusso-query skill.)

**A computed leaf**: `script:` beside a leaf type key computes the value in Rhai from the built document (`this` = the object at the field's level, one element inside a `has_many`; `root` = the whole document), typed by the type key; `array: true` returns an array of it. It reads no column, so `column`/`transforms`/`default`/`indexed` are rejected with it. `emit: false` on any field makes it input-only: built so scripts can read it, never in the document or the mapping. A script can only read what the schema already folds in, never the database. Owned meaning: the [Script fields reference](https://alias2k.github.io/flusso/main/reference/scripts.html); test one with `flusso script run --index <name> --id <pk>`. A `date`/`timestamp` arrives as a typed value (`(this.end - this.start).days`, no `now()`): the [Dates in a script](https://alias2k.github.io/flusso/main/author/scripts/dates.html) page owns its functions.

## Joins — fold a related table in. The verb names where the key lives.

| Verb | Key lives on | Key sibling | Renders as |
| --- | --- | --- | --- |
| `belongs_to` | **this** table | `column` (defaults to field name) | object, nullable |
| `has_one` | the **related** table | `foreign_key` | object, nullable |
| `has_many` | the **related** table | `foreign_key` | array, never null |
| `many_to_many` | a junction | `through: {table,left_key,right_key[,filters]}` | array, never null |

**Key arity is strict:** a join takes *exactly* the key sibling its verb implies — nothing else. Every join also needs `table`, `primary_key`, and `fields` (the projection). `order_by`/`limit` apply to `has_many`/`many_to_many` (not `belongs_to`). See `examples/join.schema.yml`.

`indexed: false` on any join (or a `json` field) keeps the subtree in the stored document but maps it as one disabled object: nothing under it is searchable, and it costs one mapping field. Use it for display-only content that would blow `index.mapping.total_fields.limit`. Owned meaning: the [Joins reference](https://alias2k.github.io/flusso/main/reference/joins.html#indexed); the trade-off: [Keep content without indexing it](https://alias2k.github.io/flusso/main/author/keep-content-unindexed.html).

**A relation keyed on more than the key** (a tenant id on both tables, a column discriminator): add `on: [{ local, related }]` beside the key. `local` is a column of the table the field sits on (the parent row), `related` a column of the field's `table`; each pair is one more `=` ANDed with the key, and a null on either side matches nothing. Allowed on `belongs_to`/`has_one`/`has_many`, a `foreign_key` aggregate and each `via` hop; rejected on `many_to_many` and on an aggregate over `through`, as are a half-written or duplicate pair. The key itself still points at a primary key. Owned meaning: the [Joins reference](https://alias2k.github.io/flusso/main/reference/joins.html#on).

```yaml
- has_many: lines
  table: order_lines
  foreign_key: order_id
  primary_key: id
  on:
    - { local: tenant_id, related: tenant_id }
  fields:
    - integer: qty
      required: true
```

## Aggregates — reduce a related table to a scalar. The op is the type key.

`count` `exists` `sum` `avg` `min` `max` `ids`. Each needs `table` and **exactly one** of `foreign_key` xor `through`.

- `count` → non-null `long`, takes no `column`/`value_type`; `avg` → nullable `double`, takes a `column` but no `value_type`.
- `exists` → non-null `boolean` (`false` over zero rows); **rejects** `column`/`value_type`. Prefer it to `count` for a presence flag.
- `sum`/`min`/`max` → **must** declare both `column` and `value_type` (it mirrors the column).
- `column` on `sum`/`avg`/`min`/`max` may be **arithmetic over the aggregated table's columns**, evaluated per row: `column: quantity * unit_price`. Only column names, numbers, `+ - * /`, unary minus and parentheses; no functions, no parent or `via` columns. Postgres semantics: integer division truncates (write `/ 2.0` for a fraction), a null operand or a zero divisor drops that row. `value_type` rules are unchanged; give a product with a `numeric` column `double`/`decimal`. Owned meaning: the [Aggregates reference](https://alias2k.github.io/flusso/main/reference/aggregates.html#arithmetic-input).
- `ids` → a **flat array of the related table's primary keys** (never null; `[]` when empty), not a nested body. **Must** declare `element_type` (the scalar type of each key, e.g. `long` for integer PKs, `keyword` for uuid/string PKs); takes **no** `column`/`value_type` — the key column is the related table's PK. Works over `foreign_key` (one-to-many) or `through` (many-to-many).

- Over `through`, an aggregate counts **once per junction row** (a product on two order lines counts twice). `distinct: true` counts each target row once; it's rejected on `foreign_key` aggregates. A junction row whose target is missing never counts.
- Two filter lists, scoped by position: the aggregate's `filters` narrow the **target** table; `through.filters` narrow the **junction** rows (e.g. skip cancelled lines). Owned meaning: the [Aggregates reference](https://alias2k.github.io/flusso/main/reference/aggregates.html#over-a-junction).
- **Several hops away** (user → projects → tasks): `via:` lists the tables in between, **in order from the parent**, each `{ table, foreign_key, filters? }` where `foreign_key` is on that hop's table and points at the table before it. The aggregate's own `foreign_key` (or `through.left_key`) then points at the **last** hop. Hops are downward foreign keys only: `column` (belongs_to direction) or `through` on a hop is rejected; a junction may only be the last hop, as the aggregate's own `through`. `distinct` stays rejected without `through`. Each hop takes its own `on` (`local` = the table before the hop); the aggregate's own `on` then relates the last hop (`local`) to `table` (`related`). Owned meaning: the [Aggregates reference](https://alias2k.github.io/flusso/main/reference/aggregates.html#across-several-hops), [`on`](https://alias2k.github.io/flusso/main/reference/aggregates.html#on).

See `examples/aggregate.schema.yml`.

## Geo — a `geo` field → OpenSearch `geo_point`

Two columns (`lat:` + `lon:`) **or** one `column:` holding a geo-shaped value (`{lat,lon}`, `[lon,lat]`, GeoJSON or a geohash object in json; `"lat,lon"`, WKT `POINT (lon lat)` or a geohash in text — stored as the column holds it). PostGIS `geometry` / PG `point` are **not** accepted — expose a generated `jsonb`/`text` column. See `examples/geo.schema.yml`.

## Filters — narrow related rows, root rows, or soft-delete scope

```yaml
filters:
  - { column: status, op: eq,  value: paid }
  - { column: status, op: in,  value: [paid, shipped] }
  - { column: total,  op: between, value: [10, 100] }   # exactly two
  - { column: deleted_at, op: is_null }                  # no value
  - { raw: "amount > 0 AND currency = 'USD'" }           # escape hatch
```

Ops: `eq neq lt lte gt gte like ilike` (scalar) · `in not_in` (list) · `between` (two) · `is_null is_not_null` (none). Wrong arity is a load-time error.

- **Top-level `filters:`** — only matching root rows become documents. A row that leaves the set emits a tombstone.
- **`soft_delete:`** — `column:` or `field:` (exactly one), optional `when:` filters. A matching row deletes instead of upserts.

## Identifier rules (catches people out)

- **Postgres identifiers** (table/column/schema/index/sink names): `^[a-z_][a-z0-9_]*$`, lowercased on load. A name that isn't a valid identifier must be addressed via `column:`.
- **Field names** (the document key): `^[a-zA-Z_][a-zA-Z0-9_]*$`, **case preserved** — `count: orderCount` stays camelCase in the document.

So: value comes from a lowercase Postgres column, lands under a document key you choose.

## Secrets and connection values

Anywhere `flusso.toml` expects a secret or URL, use a literal **or** `{ env = "VAR" }`. Env refs
resolve at run time, so a compiled `flusso.lock` carries no baked secret. Every secret-valued
option also has an override variable named `<ENTRY>_<TYPE>_<KEY>` (`SOURCE_POSTGRES_CONNECTION_URL`,
`<SINK>_OPENSEARCH_URL`) that replaces or supplies it. Every key besides `type` in a `[source]`,
`[stream]`, or `[sinks.<name>]` table belongs to that adapter and is listed on its Reference page.

## Before you call it done

1. `# yaml-language-server` line present at the top of every `*.schema.yml`.
2. Exactly one type key per field; only allowed siblings used.
3. Every join: correct key sibling for its verb, plus `table` + `primary_key` + `fields`.
4. `primary_key` set on the root if any relation exists.
5. `flusso check --config flusso.toml` passes (use `--offline` if no DB reachable).

See `examples/` for a worked join, aggregate, and geo schema.
