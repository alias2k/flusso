# Sorting

Sort on any sortable handle with `.asc()`/`.desc()`, tune the resulting `Sort`, and collapse a request's optional sort parameters into one list with `SortBuilder`.

## What sorts

`Sortable` is implemented for `Keyword`, `Text`, `Number`, `Date`, `Bool`, and `Enum`; not for `Geo` or objects. A map key is a plain handle of its kind, so it sorts exactly when a plain field of that kind would.

| Handle | `.asc()` / `.desc()` sorts on |
| --- | --- |
| `Keyword`, `Number`, `Date`, `Bool` | the field |
| `Text` | `.keyword_lowercase`, case-insensitive; use `.keyword().desc()` for exact-case |
| `Enum` with declared variants | the prebaked `.sort` subfield, so the **declared order**, no script |
| `Geo` | `distance_from(center)` nearest-first, or `distance_sort(center, order, DistanceUnit)` |
| a map, by key | `sort_key("it").or("en")`; see [Maps](maps.md#sorting-by-key) |
| a rule field | the order its rules give, carried in the score; see [Read-time fields](read-time-fields.md#order-for-sorts-and-counts) |

## Tuning a Sort

```rust
User::query()
    .sort(User::created_at().desc().missing_first())
    .sort(User::full_name().asc())
```

On a `Sort`: `.missing_first()`, `.missing_last()`, `.missing(v)`, `.mode(SortMode::..)`, `.unmapped_type(..)`, `.numeric_type(..)`, `.format(..)`, `.nested(path)`, `.nested_filtered(path, q)`. Also `Sort::score()` and `Sort::script(ScriptSortType, source, order)`. `Search`, `MultiSearch`, and `NestedProjection` take plural `.sorts(..)` too.

## Nesting-aware

Every generated scope carries its path from the root as const data, and a sort reads it. `Orders::placed_at().desc()` used at the top level renders the recursive `nested: { path: "orders", nested: {…} }` wrapper with the mode defaulted from the direction, so it's correct without hand-writing the path. Inside a `filter_nested` projection the wrapper is stripped, since the sort is already inside the nested context.

## SortBuilder

A request usually has an optional sort field, a direction, and a fallback. `SortBuilder` collapses that into one list, deduping by field:

```rust
{{#include ../../../sdk/query-derive/tests/ui_pass/docs_sort_examples.rs:builder}}
```

With no sort in the request, this builds `created_at desc, id asc`.

- **`by`** takes anything `Sortable` plus a direction: anything that converts into `OrderBy`, bare or in an `Option`. That's a `SortOrder`, an `OrderBy` with `missing` handling, or a direction enum of your own (below). `None` adds nothing.
- **`raw(..)`** appends a hand-built `Sort` as is. It counts as a sort and is never deduped.
- **`or_default(sort)`** applies only when `by`, `near`, `score` and `raw` added nothing. Tiebreaks don't count.
- **`tiebreak(handle)`** takes a handle, not a `Sort`, and always sorts ascending. Tiebreaks come **last**, in the order given, wherever they sit in the chain.
- **Dedup:** a field sorted twice keeps its first sort. A tiebreak on a field already sorted (by `by`, `near`, `score`, the applied default, or an earlier tiebreak) is dropped, so the request's direction wins.

A request type with its own direction enum converts it once, and then `by(handle, dir)` and `by(handle, Some(dir))` both work:

```rust
impl From<Direction> for OrderBy {
    fn from(direction: Direction) -> Self {
        match direction {
            Direction::Asc => OrderBy::asc().missing_last(),
            Direction::Desc => OrderBy::desc().missing_first(),
        }
    }
}
```

## Related

- [Enums and custom values](enums-and-values.md) for why an enum sorts by declared order.
