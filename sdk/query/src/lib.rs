//! `flusso-query` — a typed query client for a flusso-maintained search index.
//!
//! Targets OpenSearch and Elasticsearch 7.x, which share the `_search` query DSL
//! this crate emits; any future backend divergence is handled on the [`Client`],
//! not by separate crates. One exception: a
//! [pinned](CursorSearch::point_in_time) cursor walk needs OpenSearch ≥ 2.4.
//!
//! This is the **runtime** layer described in the
//! [Query part of the manual](https://alias2k.github.io/flusso/query/overview.html):
//! the transport, the field-handle / [`Query`] / [`Search`] builder, and the
//! typed [`SearchResponse`]. It is generic over the caller's document type `T`.
//!
//! # What this first cut covers
//!
//! - [`Client`] transport over OpenSearch (`connect`, `basic_auth`, search,
//!   msearch, get).
//! - Field handles ([`Keyword`], [`Text`], [`Bool`], [`Number`], [`Date`],
//!   [`Nested`], [`Binary`], [`Json`]) with operators that build a [`Query`].
//! - [`Query`] composition (`and` / `or` / `not`) and the [`Search`] bool-clause
//!   builder (`query` / `filter` / `must_not` / `should`, plus `sort` / `from` /
//!   `size` / `raw`). A [`Search`] is a plain client-free value — build it
//!   anywhere, store and reuse it; a [`Client`] appears only at the terminals:
//!   [`Search::send`] (a typed page), [`Search::ids`] (a page of bare document
//!   ids, `_source: false`), or [`Search::count`] (just the number of matches,
//!   via `_count`).
//! - Several searches in one round-trip: [`Client::msearch`] (a tuple of
//!   `&Search<T>`, mixed document types, one typed response per slot) and
//!   [`Client::msearch_all`] (a slice of one type).
//! - Combined (blended) search: [`FlussoMultiDocument`] — a caller-owned enum
//!   with one variant per document type — and its [`MultiSearch`] builder. One
//!   query across all the union's indexes, one relevance-ranked result list,
//!   each hit decoded into the variant matching its physical `_index`.
//! - Typed [`SearchResponse`] / [`Hit`].
//! - Read-time fields ([`rules`]): a root names the request-time values it
//!   reads as its [`FlussoRoot::Context`], and declares fields decided when a
//!   document is read. A rule field ([`rules::Rules`]) gives the value and a
//!   filter, sort and counts on it with no script; a computed field is any
//!   Rust function, value only.
//! - Two ways to page: by offset (`from`/`size`), or by [`PageCursor`] —
//!   [`Search::cursor`] / [`MultiSearch::cursor`] resume after the last hit's
//!   sort values (`search_after`), so inserts and deletes
//!   never shift the walk and depth is unlimited; `.point_in_time()` pins the
//!   walk to one fixed view. [`SearchResponse::next`] carries the opaque token
//!   that resumes after each page. See [`PageCursor`] for a walk, and
//!   [`Walk`] to stream a whole one (`.pages`/`.hits`/`.id_stream`).
//!
//! Also covered: optional filters (`Option<Q>` is a [`Query`]); shaping returned
//! nested arrays ([`Search::filter_nested`] with [`Nested::matching`], via
//! `inner_hits`); and scope-tagged queries — [`Query`]`<S>` carries the scope `S`
//! it was built in ([`Root`] for the document root and flattened objects, the
//! generated element namespace for a `nested` array), so a nested query must be
//! lifted through [`Nested::any`]/[`Nested::all`] before it can join a root
//! query; the compiler enforces it.
//!
//! # Writing the document types
//!
//! Two derives, behind the `derive` feature:
//!
//! - [`macro@FlussoRoot`] binds a struct to an index. It is the only type that
//!   reads the schema, and it generates the *whole* typed surface for that index —
//!   a handle for every field at every level, through one generated namespace per
//!   container (`User::account().tier()`, `UserOrders::total()`).
//! - [`macro@FlussoFragment`] declares a shape with **no** index and no path, so
//!   one declaration serves every place it appears. Each root that embeds it
//!   validates it against the mapping at that path, recursively.
//!
//! Without them, document structs, handles, and union impls are written by hand —
//! exactly the calls this crate exposes (see the integration tests).
//!
//! # Not yet built
//!
//! - `filter_nested`'s `keep_source()` opt-out (it always replaces the array in
//!   `source` today) and a typed `hit.nested(handle)` accessor.
//!
//! # Example
//!
//! ```no_run
//! use flusso_query::{Client, Keyword, Number, kind};
//!
//! // What `#[derive(FlussoRoot)]` generates for you, written out by hand.
//! #[derive(serde::Deserialize)]
//! struct User {
//!     email: String,
//!     #[serde(rename = "orderCount")]
//!     order_count: i64,
//! }
//!
//! impl User {
//!     fn email() -> Keyword { Keyword::at("email") }
//!     fn order_count() -> Number<kind::Long> { Number::at("orderCount") }
//!     fn query() -> flusso_query::Search<User> {
//!         flusso_query::Search::new("users", "xxxxxx")
//!     }
//! }
//!
//! # async fn run() -> flusso_query::Result<()> {
//! // A query is a plain value — no client involved while building it.
//! let busy = User::query()
//!     .filter(User::email().eq("ada@example.com"))
//!     .filter(User::order_count().gte(5))
//!     .size(20);
//!
//! // The client appears once, when it's time to run.
//! let client = Client::connect("https://localhost:9200")?;
//! let page = busy.send(&client).await?;
//! println!("{} matches", page.total);
//! # Ok(())
//! # }
//! ```

mod check;
mod client;
mod cursor;
mod error;
pub mod fence;
mod handles;
mod json;
mod msearch;
mod multi;
mod path;
pub mod position;
mod query;
pub mod rules;
mod search;
mod walk;

#[cfg(test)]
mod tests;

pub use check::{
    FieldSpec, FlussoValueMeta, KindTag, OpaqueProbe, OpaqueWithoutMeta, accepts_kind, array,
    array_shape_ok, children, declares_array, exists, has_fields, has_variants, is_container,
    is_json, is_nested, is_string, is_unmodeled, kind_is, map_kind_ok, map_value_is, map_values_of,
    nullable, variants_covered, variants_exhausted,
};
pub use client::Client;
pub use cursor::PageCursor;
pub use error::{Error, Result, UnavailableCause};
pub use handles::{
    Binary, Bool, BoostMode, BoostingQuery, CombinedFieldsQuery, ConstantScoreQuery, Date, DateMap,
    DisMaxQuery, Distance, DistanceFeatureQuery, DistanceType, DistanceUnit, Enum, EqQuery,
    FlussoMap, FlussoValue, FunctionScoreQuery, Fuzziness, FuzzyQuery, Geo, GeoDistanceQuery,
    GeoPoint, IdsQuery, Json, Keyword, KeywordMap, MapContains, MapFuzzy, MapKeySort, MapMatch,
    MapPrefix, MapRange, MapRegexp, MapTerm, MapWildcard, MatchQuery, MaybeOrderBy,
    MinimumShouldMatch, Missing, MoreLikeThisQuery, MultiMatchQuery, MultiMatchType, Nested,
    NestedProjection, NestedQuery, NestedScoreMode, NoSubfields, Number, NumberMap, NumericType,
    Object, Operator, OrderBy, PrefixQuery, QueryStringQuery, RangeQuery, RangeRelation,
    RankFeatureQuery, RegexpQuery, ScoreMode, ScriptQuery, ScriptScoreQuery, ScriptSortType,
    SimpleQueryStringQuery, Sort, SortBuilder, SortMode, SortOrder, Sortable, TermQuery,
    TermsQuery, Text, TextMap, ValidationMethod, WildcardQuery, WithSubfields, ZeroTermsQuery,
    boosting, combined_fields, constant_score, dis_max, distance_feature, function_score, ids,
    kind, more_like_this, multi_match, query_string, rank_feature, script, script_score,
    simple_query_string,
};
pub use msearch::MsearchBundle;
pub use multi::{CombinedSearchVariant, FlussoMultiDocument, MultiCursorSearch, MultiSearch};
pub use path::{Segment, SegmentKind, nested_boundaries};
pub use query::{AsQuery, Query, Root};
pub use search::{
    CursorSearch, FlussoRoot, FlussoScope, Highlight, Hit, IdsPage, Search, SearchResponse,
    ShardStats,
};
pub use walk::Walk;

/// `#[derive(FlussoRoot)]` — the index-bound **root**. Generates the typed query
/// surface for the *whole* index (a handle for every field at every level,
/// through a generated namespace per container) and implements
/// [`FlussoRoot`](trait@FlussoRoot) (`INDEX`/`SCHEMA_HASH` + `query`/`get`).
/// It also validates every shape it embeds. See the
/// [Binding to the schema](https://alias2k.github.io/flusso/query/binding.html).
/// Enabled by the `derive` feature.
#[cfg(feature = "derive")]
pub use flusso_query_derive::FlussoRoot;

/// `#[derive(FlussoFragment)]` — a **location-free** document shape.
///
/// A fragment names no index and no path, so one declaration can be embedded at
/// several paths (`billingAddress` *and* `shippingAddress`), across indexes, or
/// from a shared crate. It never resolves a schema: each root that embeds it
/// validates it against the mapping at *that* path, recursing into any fragment
/// it contains. Enabled by the `derive` feature.
#[cfg(feature = "derive")]
pub use flusso_query_derive::FlussoFragment;

/// `#[derive(FlussoValue)]` — implements [`trait@FlussoValue`] for an enum or newtype
/// wrapper, so it may stand in for a field of the chosen kind in a [`FlussoRoot`]
/// struct. An enum requires an explicit `#[flusso(keyword)]` or `#[flusso(text)]`
/// (no default); an untagged newtype inherits its inner type's kinds. Enabled by
/// the `derive` feature.
#[cfg(feature = "derive")]
pub use flusso_query_derive::FlussoValue;

/// `#[derive(FlussoMap)]` — implements [`trait@FlussoMap`] for a newtype wrapper
/// over a `map` field, so it may stand in for a `map` of the declared value kind
/// in a [`FlussoRoot`] struct. The kind tag is required — `#[flusso(keyword)]` or
/// `#[flusso(text)]`, matching the schema map's `values:` (no default). A bare
/// `HashMap<String, V>` needs no derive. Enabled by the `derive` feature.
#[cfg(feature = "derive")]
pub use flusso_query_derive::FlussoMap;

/// `#[derive(FlussoMultiDocument)]` — implements [`trait@FlussoMultiDocument`]
/// for an enum with one single-field variant per document type (the
/// combined-search union): the generated impl lists every variant's index and
/// decodes each hit into the variant matching its physical `_index`. Enabled
/// by the `derive` feature.
#[cfg(feature = "derive")]
pub use flusso_query_derive::FlussoMultiDocument;

// The multi-document derive's generated code deserializes variant payloads;
// routing it through this re-export keeps it on this crate's `serde_json`.
// Hidden: not API.
#[doc(hidden)]
pub use serde_json as __serde_json;

// `#[derive(FlussoValue)]` names `Serialize` through this path, so a crate
// using it needs no `serde` of its own in scope. Hidden: not API.
#[doc(hidden)]
pub use serde as __serde;

/// `rust_decimal::Decimal`, re-exported for `decimal` fields. Enabled by the
/// `decimal` feature.
#[cfg(feature = "decimal")]
pub use rust_decimal::Decimal;

/// `chrono`, re-exported for `date`/`timestamp` fields. Enabled by the `chrono`
/// feature.
#[cfg(feature = "chrono")]
pub use chrono;

/// `uuid`, re-exported for `keyword` id / foreign-key fields. With this feature
/// a `uuid::Uuid` field needs no `#[flusso(skip)]` and `id().eq(some_uuid)`
/// works without `.to_string()`. Enabled by the `uuid` feature.
#[cfg(feature = "uuid")]
pub use uuid;
