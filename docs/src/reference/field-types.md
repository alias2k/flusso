# Field types

Every scalar field's type key bridges a Postgres column type and an OpenSearch mapping type, so the mapping is derived with no database.

| Type key | Postgres | OpenSearch | Notes |
| --- | --- | --- | --- |
| `text` | `text`, `varchar` | `text` | Analyzed natural language with `flusso_text`. Descriptions, bios. |
| `identifier` | `text`, `varchar` | `text` | Analyzed identifier-like text with `flusso_code`: `C-01234` is found by `C01234`, `c-01234`, `01234`. Names, SKUs, codes. |
| `keyword` | `text`, `varchar` | `keyword` | Exact match, aggregatable, sortable. |
| `enum` | `text`, `varchar` | `keyword` | A closed string set. Add `variants` for order-correct sort. See [enum](#enum). |
| `uuid` | `uuid` | `keyword` | |
| `boolean` | `boolean` | `boolean` | |
| `short` | `smallint` | `short` | |
| `integer` | `integer` | `integer` | |
| `long` | `bigint` | `long` | |
| `float` | `real` | `float` | |
| `double` | `double precision` | `double` | |
| `decimal` | `numeric`, `money` | `double` | `_source` keeps every digit; search, sort and aggregations are `double`. Use a `custom` `scaled_float` when exact search matters. See [numbers](#numbers). |
| `date` | `date` | `date` | Written as `2024-01-02`. See [dates and times](#dates-and-times). |
| `timestamp` | `timestamp`, `timestamptz`, `time` | `date` | Written as ISO 8601, stored to the millisecond. A `time` column's values are refused by OpenSearch. See [dates and times](#dates-and-times). |
| `binary` | `bytea` | `binary` | The column's bytes, as standard base64 with no line breaks: at the root, as [`array: true`](#array) over `bytea[]`, inside joins, and in an `ids`, `min` or `max` aggregate, whatever the server's `bytea_output`, behind a connection pooler too ([the exceptions](source-postgres.md#behind-pgbouncer)). A domain over `bytea`, and an array of one, read the same way. Under a name another field at the same level shares, a `binary` field declared last is read as Postgres hex text instead: see [One name per level](identifiers.md#one-name-per-level). A `bytea` primary key still gives the document `_id` as Postgres hex text (`\x0102`), not base64. Before 0.18 the Postgres hex text (`\x0102…`) was indexed instead; see [Upgrade to 0.18](../operate/upgrade-to-0-18.md). |
| `json` | `json`, `jsonb` | `object` | Opaque; no children declared. The strict root refuses any key inside it, so store it with [`indexed: false`](joins.md#indexed) or declare a [`map`](objects-and-maps.md). |
| `custom` | as declared | as declared | See [custom](#custom). |
| `geo` | see below | `geo_point` | Not a scalar; see [geo](#geo). |

With `auto_subfields` on (the default), `text`/`identifier`/`keyword`/`enum`/`uuid` fields gain analyzer and subfield defaults from the sink. See [Sink: OpenSearch](sink-opensearch.md#analysis-and-subfields). A key set in `options` overrides the default for that field, and [`subfields: false`](#subfields) drops the subfields from one field.

| Sibling | Type | Default | Applies to | Meaning |
| --- | --- | --- | --- | --- |
| `subfields` | bool | `true` | `text`, `keyword`, `uuid` | `false` maps the field without the sink's automatic subfields. See [subfields](#subfields). |
| `indexed` | bool | `true` | `json` (and every join) | `false` stores the value without indexing it. See [Joins: indexed](joins.md#indexed). |
| `array` | bool | `false` | every scalar type, `enum`, `custom` | `true` reads a column holding an array of the field's type. See [array](#array). |

A leaf can also be computed from the built document instead of read from a column: see [Script fields](scripts.md). Any field, leaf or not, can be made input-only with [`emit: false`](scripts.md#emit).

## subfields

`subfields: false` maps one string field bare: no `.keyword`, `.keyword_lowercase` or `.text`, whatever the sink's `auto_subfields` says. A `text` field keeps its `flusso_text` analyzer, so it's still full-text searchable.

```yaml
- text: notes
  required: false
  subfields: false
```

- **What it saves.** Each subfield is a mapping field, so a `text`/`keyword` field drops from 3 to 1 toward `index.mapping.total_fields.limit`. [`flusso show mapping <index>`](cli.md#what-a-mapping-costs-to-index) counts what an index would drop.
- **What it costs.** No exact filter, aggregation, or sort on a `text` field; no case-insensitive sort or full-text search on a `keyword`. On the query side the handle is `NoSubfields`, so the accessors don't compile; see [Field handles](../query/field-handles.md#subfield-accessors).
- **Only `text`, `keyword`, and `uuid`.** Any other type rejects the key at load, `identifier` and `enum` included even though they get auto subfields too; give those a custom `options: { fields: {} }` to replace the subfields with none. Don't do that on an `enum` with `variants`: the override also drops its `.sort` subfield, so sorting by declared order stops working.
- **Changing it** moves the schema to a new content hash, so the index is rebuilt once.
- **Omitted or `true`** keeps the sink-wide behaviour.

## array

`array: true` declares a column that holds an array of the field's type: a Postgres array (`text[]`, `integer[]`) or a `json`/`jsonb` array.

```yaml
- enum: tags
  variants: [urgent, fragile]
  required: false
  array: true
  transforms: [lowercase]
```

- **Mapping.** Unchanged: OpenSearch has no array type, so the field maps as its element type and every element is indexed. A query matches the document when any element matches.
- **Value.** flusso cleans it up as it builds the document, so a reader always gets an array or null:

  | Column value | Document |
  | --- | --- |
  | `NULL` (or JSON `null`) | `null`, or the `default` |
  | `[]` | `[]` |
  | `["a", null, "b"]` | `["a", "b"]`: null elements are dropped |
  | `"a"` (a lone value in `jsonb`) | `["a"]` |
  | an object or array element | the document fails, and [`on_error`](index-and-on-error.md) decides |
  | a multi-dimensional array (`'{{a,b},{c,d}}'`) | its elements are arrays, so the document fails. Postgres reports a 2-D column as a plain `text[]`, so `check` can't warn |

  Only a `json` field keeps structured elements: every element is kept, objects and nested arrays included, and only top-level nulls are dropped. A `custom` field fails on them like any other, whatever its `opensearch` type.
- **[`transforms`](#transforms)** apply to each string element. They're checked against the element type: the `[]` column's base type, or `text` for `json`/`jsonb`. A `json` field takes none. A string Postgres can't hold as text [fails the document](index-and-on-error.md#documents-that-fail-to-build).
- **`default`** is a list, written whole when the column is null: `default: [general]`. Its elements are non-null scalars (any non-null JSON on a `json` field). A scalar `default` with `array: true` is rejected at load.
- **`required`** is about the array: `true` maps `Vec<T>`, `false` `Option<Vec<T>>`. See [Document structs](../query/document-structs.md#arrays).
- **Checked against the database.** `array: true` over a column that's neither a `[]` type nor `json`/`jsonb` is an error that stops `run`. A `[]` column read without it is an error too (`undeclared_array_column`): the index holds a list where the schema says one value, so a consumer reading by the schema fails on every such document; `run` still starts on it. A domain counts as the type it's declared over. See [Every finding](checks.md#every-finding).
- **Not on** `geo`, `map`, `object`, `constant`, joins, or aggregates: the key is rejected at load.
- **Changing it** moves the schema to a new content hash, so the index is rebuilt once. A schema without it keeps its hash.

A script field takes the same key, for a script that returns an array. See [Script fields](scripts.md).

## text vs identifier

Both are analyzed `text`; only the analyzer differs. `text` tokenizes on word boundaries and folds case and accents. `identifier` also splits on punctuation and letter/digit boundaries, which is what makes a SKU findable by its fragments. For exact match, sort, or aggregation, use `keyword` instead.

## enum

An `enum` is a keyword for a closed set. Without `variants` it is a plain keyword and sorts alphabetically.

```yaml
- enum: severity
  required: true
  variants: [low, medium, high, critical]
```

- **`variants` bakes the rank into the index.** The field gains a `.sort` subfield whose value is each variant's zero-padded rank, so sorting is a plain field sort, no script. Filtering targets the value itself.
- **Values outside the list** sort after every declared variant.
- **Changing the order** rewrites the mapping, so like any schema change it rotates the index generation and re-seeds.
- **The query side** sorts an `Enum` handle by declared order automatically. See [Enums and custom values](../query/enums-and-values.md).

## dates and times

A `date` or `timestamp` field is mapped as an OpenSearch `date` with its default format, `strict_date_optional_time||epoch_millis`. Each Postgres type is written in a form that format takes, on backfill and on a live change alike, whatever the database's `TimeZone`:

| Postgres | Written as | Notes |
| --- | --- | --- |
| `date` | `2024-01-02` | |
| `timestamp` (without time zone) | `2024-01-02T03:04:05.123456` | No offset, so OpenSearch reads it as UTC. No fraction when the value has none, else 3 or 6 digits: `.5` is written `.500`. Before 0.18 it was written with a space (`2024-01-02 03:04:05`); see [Upgrade to 0.18](../operate/upgrade-to-0-18.md#a-timestamp-column-is-written-in-iso-8601). |
| `timestamptz` | `2024-01-02T03:04:05.123456+00:00` | The UTC instant, fraction as for `timestamp`. |
| an array of any of these | each element as above | With [`array: true`](#array). |

The same form is written wherever the value goes: a `min`/`max` with `value_type: timestamp`, an `ids` of `timestamp`, a script declared `timestamp`, a field inside an [`indexed: false`](joins.md#indexed) join (stored, not mapped), and the `stdout` sink.

- **Precision.** A `date` field stores milliseconds, so `range` and sort see `.123456` as `.123`. `_source` keeps every digit.
- **A `format` of your own.** `options.format` replaces the default. When none of its patterns reads what flusso writes into the field, flusso appends `||strict_date_optional_time` to the mapping, so documents still index: see [A format of your own](#a-format-of-your-own).
- **A time of day has no date.** A `time` or `timetz` column is accepted under `timestamp`, but the `date` mapping refuses `03:04:05`, so every document with a non-null value is an [item-level rejection](index-and-on-error.md#on_error). With the database, `check` reports it as [`time_of_day_as_date`](checks.md#every-finding), and `run` stops at start, for a `timestamp` or `date` field with no `options` at the root or in a plain object (see [Validation at start](checks.md#validation-at-start)). A field inside a join, or a `min`/`max` over such a column, is refused only for a parent with a related row, so it isn't reported. Two ways out, checked against OpenSearch 2, each leaving `check` with nothing to report. Declare it as a `custom` keyword; `HH:MM:SS` sorts correctly as text:

  ```yaml
  - custom: opensAt
    column: opens_at
    postgres: [time without time zone]   # [time with time zone] for timetz
    opensearch: keyword
    required: false
  ```

  Or keep a `date` mapping with a `timestamp` field (a `date` field takes only a `date` column) whose format reads a time of day with any number of fraction digits, led by the default pattern:

  ```yaml
  - timestamp: opensAt
    column: opens_at
    required: false
    options:
      format: "strict_date_optional_time||HH:mm:ss[.SSSSSS][.SSSSS][.SSSS][.SSS][.SS][.S]"
      # timetz: "strict_date_optional_time||HH:mm:ss[.SSSSSS][.SSSSS][.SSSS][.SSS][.SS][.S]XXX||HH:mm:ss[.SSSSSS][.SSSSS][.SSSS][.SSS][.SS][.S]X"
  ```

- **Values outside the format.** A BC date, `infinity` and `-infinity`, and a year past 9999 reach the document as Postgres renders them (`0044-03-15 BC`, `infinity`), which the `date` mapping refuses, so that one document is rejected and `on_error` decides.

### A format of your own

A field mapped as a date takes `options.format` in place of the default. If no pattern of it reads what flusso writes into that field, the mapping flusso creates gets `||strict_date_optional_time` appended:

```yaml
- timestamp: placedAt
  required: true
  options:
    format: "yyyy-MM-dd HH:mm:ss"   # mapped as "yyyy-MM-dd HH:mm:ss||strict_date_optional_time"
```

- **Your patterns stay first.** OpenSearch prints dates in the first pattern (`key_as_string`, `docvalue_fields`, the `fields` API) and reads a query value in any of them. `_source` holds what flusso wrote; sort values are epoch milliseconds, whatever the format.
- **The declared type decides**, never the column: a `date` field holds `2024-01-02`, a `timestamp` field the `T` forms in the table above. A `date` field over a timestamp column holds the timestamp, which a date-only format refuses; `check` reports that column as a `type_mismatch` and says so.
- **Left as written:** a format that already reads the field's values; a format of time-of-day patterns only (below); a field the index doesn't map (`emit: false`, or under an [`indexed: false`](joins.md#indexed) join or an `enabled: false` object); a `custom` field unless every `postgres:` type is `date` or `timestamp…` by name, so a list naming any other type, or a domain over a date, keeps its format.
- **[`flusso show mapping`](cli.md#show)** notes each field it completes: `! users.updatedAt: flusso appends strict_date_optional_time to its format, …`.
- **The index moves once.** A schema with such a field gets a new [hash](sink-opensearch.md#index-naming), so its index is rebuilt under a new name once. Every other schema keeps its hash.

What reads, per pattern (named formats also with `strict_` and in camelCase):

| Pattern | On a `date` field | On a `timestamp` field |
| --- | --- | --- |
| `date_optional_time`, `date_optional_time_nanos`, `iso8601` | reads | reads |
| `date`, `year_month_day`, `yyyy-MM-dd`, `uuuu-MM-dd` | reads | appended |
| `hour`, `hour_minute`, `hour_minute_second` (`_fraction`, `_millis`), `time`, `time_no_millis`, `t_time`, `t_time_no_millis`, `basic_time`, `basic_time_no_millis`, `basic_t_time`, `basic_t_time_no_millis`, and a pattern of your own with an hour and no date letter (`HH:mm:ss`) | time of day: left as written | time of day: left as written |
| any other: `epoch_millis`, `epoch_second`, `basic_date`, `date_hour_minute_second`, `date_time`, `ordinal_date`, `week_date`, `year`, `year_month`, a pattern of your own (`yyyy-MM-dd HH:mm:ss`, `dd/MM/yyyy`) | appended | appended |

One pattern that reads is enough: `strict_date_optional_time||epoch_millis` is left alone. The rule leans towards appending, so a few formats that already read get the pattern too, and their index moves: an all-letter pattern such as `yyyyMMdd` reads as an unknown named format, and a `timestamp` field over a `date` column is taken to hold timestamps.

**A time-of-day format over a date is an error.** A format whose every pattern reads a time of day only is kept as written, since over a `time` column it is how a time of day is indexed (above). Over anything else OpenSearch refuses every document holding a value, so [`check`](checks.md#every-finding) reports it as `time_of_day_format`, an error `run` starts on. When it is reported depends on what the field reads:

| Field | Reported |
| --- | --- |
| a `timestamp` column, a `min`/`max` with `value_type: timestamp`, an `ids` with `element_type: timestamp` | with the database only, once it names the column's type: a `time` or `timetz` column there is the workaround above, not an error |
| a `date` column, a `min`/`max` or `ids` typed `date`, a `custom` over date or timestamp types, a date or timestamp constant, a script declared `date` or `timestamp` | `--offline` too: the schema alone says flusso writes a date or a timestamp there |

```text
[error] users.account.createdAt  the `format` `HH:mm:ss` reads a time of day only, but flusso writes a timestamp (`2024-01-02T03:04:05`) here, from the column's `timestamp with time zone`, so OpenSearch refuses every document whose value is not null. Drop the `format`, or use one that reads it: `strict_date_optional_time`, or yours followed by `||strict_date_optional_time`
```

`strict_date_optional_time` doesn't read a year past 9999 or before year 0 (`+10000-01-01`, `-0001-01-01`), so such a value is still refused, as under the default mapping.

## numbers

- **A `decimal` keeps every digit Postgres stores.** The JSON number is the text Postgres wrote: `12.50` stays `12.50`, `1234567890.123456789` keeps all 19 digits, and a value past `rust_decimal`'s range (±7.9 × 10^28, or more than 28 fractional digits) is a number too, `1000000000000000000000000000000`. The same goes for a `decimal` [array](#array) element, a `sum`/`min`/`max` with `value_type: decimal`, an `ids` of `decimal` keys, and each value of a [`map`](objects-and-maps.md) with `values: decimal`. A number written with an exponent keeps it (a `json` column holding `1e2` gives `1e2`, a `float8` column `1e-07`); a `jsonb` column never holds one, since Postgres stores `1e2` there as `100`. A string holding a decimal number (`"12.50"`) is written as that number. A script field declared `decimal` is written with every digit of its result. `_source` filtering (`_source_includes`) makes OpenSearch render the number again, so only the unfiltered `_source` holds the exact text. OpenSearch indexes the field as `double`, so a query, a sort and an aggregation see the nearest `double`; only `_source` is exact. What a Rust consumer reads it into: [What the derive trusts](../query/document-structs.md#what-the-derive-trusts).
- **A `double` is the `f64` Postgres holds, bit for bit.** It is read correctly rounded from the text Postgres wrote and written as its shortest round-trip digits (`1e30` is written `1e+30`), which OpenSearch's `double` parses back to the same value. A `float` is what Postgres's own `::float4` cast gives: over a `real` column the `f32` it holds (read from its text as an `f32`, never through `f64`, which rounds a few values twice: `7.038531e-26`), over a `double precision` column its double rounded to an `f32` (ties to even: `1.000000059604644775390625` is `1`), over a `numeric` its text rounded to an `f32`. flusso tells them apart by the significant digits Postgres wrote, trailing zeros aside (up to 9: an `f32`'s; 10 to 17: a double's; more: a `numeric`'s), so a `numeric` written with 10 to 17 significant digits within one double rounding of an `f32` midpoint can land one `f32` step from `::float4`. It is written as the `f64` of that same value (`0.1` is written `0.10000000149011612`), which a `float` mapping reads back exactly. Past the `f32` range (and within a double's) a `float` is written as `null`, as before 0.18; past a double's range the [document fails to build](index-and-on-error.md#documents-that-fail-to-build). The same goes for a `float` or `double` [array](#array) element and a `sum`/`min`/`max` with that `value_type`. An `avg` is the `double` nearest the `numeric` Postgres computed. Before 0.18 about one `double` in three was indexed one unit in the last place off: see [Upgrade to 0.18](../operate/upgrade-to-0-18.md#a-float-or-double-is-indexed-as-postgres-holds-it).
- **A number under a field with no number type** (a `keyword` or `text` over a `numeric` column, a `json` field, a `map` of a kind other than `decimal`, a `custom` field, or a declared type the value doesn't fit: a fraction under `long`, a nested array under a typed column) is the `double` nearest the text Postgres wrote, written as its shortest digits: `1234567890.123456789` is written `1234567890.1234567`, `0.000000000000000000000000000001234` is `1.234e-30`, and a fraction is kept (`5.0` stays `5.0`). A whole number past `i64` is written as its nearest double. A magnitude past ±7.9 × 10^28 is written as a string of its digits, as before 0.18: a dynamically mapped key (a `json` field with `dynamic: true`) maps a number as `float`, which refuses one past `3.4 × 10^38`. What a script sees of it is in [Values in and out](scripts.md#values-in-and-out).
- **`NaN`, `Infinity` and `-Infinity`** have no JSON number, so Postgres writes them as strings and they reach the sink so. A number field OpenSearch indexes refuses the string: an item-level rejection the index's [`on_error`](index-and-on-error.md#on_error) decides. With `ignore_malformed`, in an [unindexed](joins.md#indexed) join or an input-only field the document is kept.

## custom

For a type the named set doesn't cover, name the OpenSearch type and the Postgres types it accepts:

```yaml
- custom: price
  postgres: [numeric]
  opensearch: scaled_float
  required: false
  options: { scaling_factor: 100 }
```

A `custom` field indexes the value as Postgres renders it into JSON, unconverted: `opensearch: binary` over a `bytea` column indexes its hex text (`\x0102…`), which isn't base64. Declare a `bytea` column [`binary`](#field-types) to index its bytes.

## geo

A `geo` field is an OpenSearch `geo_point`, in one of two shapes.

**Two columns.** The document holds `{"lat": …, "lon": …}`. A missing coordinate makes the whole point null, never `{lat: null, lon: null}`, which OpenSearch rejects.

```yaml
- geo: location
  lat: latitude
  lon: longitude
  required: false
```

**One column** (`json`, `jsonb`, `text` or `varchar`) already holding a point. The document holds the value as the column holds it, unconverted, so `_source` carries whichever form the column uses. OpenSearch indexes these as a point (an optional altitude `z` is ignored):

| Form | Example | Order |
| --- | --- | --- |
| object | `{"lat": 41.12, "lon": -71.34}` | by name |
| array | `[-71.34, 41.12]` | lon, lat |
| coordinate string | `"41.12,-71.34"` | lat, lon |
| WKT | `"POINT (-71.34 41.12)"` | lon, lat |
| GeoJSON | `{"type": "Point", "coordinates": [-71.34, 41.12]}` | lon, lat |
| geohash | `"drm3btev3e86"` or `{"geohash": "drm3btev3e86"}` | the cell's south-west corner |

A `text` column holds only the string forms; a `json`/`jsonb` column any of them. A value OpenSearch can't read as a point, or with a latitude outside ±90 or a longitude outside ±180, is an item-level rejection, handled by [`on_error`](index-and-on-error.md#on_error). On the query side, `GeoPoint` reads every form of one point (not `POINT EMPTY`, an empty array, or an array of several points); see [Document structs](../query/document-structs.md#flusso-types-to-rust-types).

```yaml
- geo: location
  column: location_json
  required: false
```

PostGIS `geometry` and the native `point` type aren't accepted directly (WKB and `(x,y)` aren't geo_point shapes). Expose a generated `jsonb` or `text` column instead.

## constant

A fixed value in every document, exactly as written. It has no source column.

```yaml
- constant: source
  value: "crm"
```

| `value` | Document | Mapping |
| --- | --- | --- |
| a string | the string | `keyword` |
| a whole number | the number | `long` |
| any other number | the number | `double` |
| `true` / `false` | the boolean | `boolean` |
| absent or `null` | `null` | `keyword`, nullable |
| a list of one kind of scalar | the list | the first element's type; an empty list is `keyword` |
| a list mixing kinds of scalar | the list | `object`, stored but not indexed, like [`indexed: false`](joins.md#indexed): one field takes one kind |
| an object, or a list holding one | the value, every level included | `object`, stored but not indexed: the strict root refuses keys in an `object` with no declared children |

The kinds are string, number and boolean; a `null` element counts as none, and a list inside a list counts with its elements, as OpenSearch flattens it. A list of numbers is one kind when its first number is fractional (`[2.5, 1]` is a `double`) or every number is whole; a fractional number, or one outside the `long` range, after a whole one mixes kinds, because a `long` field would refuse `1e20` and cut `2.5` to `2`. So `[1, 2, null]`, `[2.5, 1]` and `[["a"], "b"]` are one kind; `[1, "n/a"]`, `[true, 1]` and `[1, 2.5]` mix kinds. A list that starts with `null` or an empty list is mapped `keyword`, which takes any scalar. Before 0.18 a number or boolean was indexed as its text (`"5"`) and an object or list as `null`; see [Upgrade to 0.18](../operate/upgrade-to-0-18.md).

## transforms

Applied in order to a column value before it lands in the document. Each runs in Postgres (`lower`, `trim`), so the column's type must take it: a text type (`text`, `varchar`, `char`, `name`, `citext`) or a domain over one. Anything else, an `integer`, `jsonb` or an enum, fails every document build; `flusso check` reports it, and [Validation at start](checks.md#validation-at-start) says what `run` does. On an [`array`](#array) field they apply to each element instead, so a `text[]` or `jsonb` column takes them. A `[]` column read without `array: true` gets them on the whole array, which `lower` and `trim` don't take, so every build fails.

| Transform | Effect |
| --- | --- |
| `lowercase` | Lowercase the string. |
| `trim` | Strip leading and trailing whitespace. |

```yaml
- keyword: email
  required: true
  transforms: [trim, lowercase]
```

## Nullability

`required: true` maps a scalar, `geo`, or `map` leaf non-null; the default is nullable. The root `primary_key` field and a join's `primary_key` field are forced non-null. [`flusso check`](checks.md#every-finding) against a database confirms each `required: true` against the column's `NOT NULL`, unless the field is a key or has a `default`, which never leaves it null:

- **`required: true` over a nullable column of a table** is an error, `nullability`: a document can hold `null` where the schema says it never does. Declare `required: false`, make the column `NOT NULL`, or give the field a `default`. `run` still starts on it.
- **Over a column of a view, a materialized view or a foreign table** it's a warning, `nullability_untracked`: Postgres records no nullability there, so every such column reads as nullable and flusso can't tell. The column must really never hold `null`.

On the query side a nullable field must be an `Option<T>`; see [Document structs](../query/document-structs.md#nullability).
