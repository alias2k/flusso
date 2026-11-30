//! Combined search: one query over several indexes, hits ranked together.
//!
//! Where [`Client::msearch`](crate::Client::msearch) runs *independent*
//! searches in one round-trip (separate result lists), a [`MultiSearch`] runs
//! **one** query across every index a [`FlussoMultiDocument`] union spans and
//! returns a single, blended, relevance-ranked result list. Each hit decodes
//! into the union variant matching its physical `_index`.
//!
//! A subtlety: the sink addresses each index by the stable alias
//! `{INDEX}_{SCHEMA_HASH}`, but the alias points at a generation-suffixed
//! concrete index (`{INDEX}_{SCHEMA_HASH}_{n}`), and OpenSearch always reports
//! that *concrete* name in a hit's `_index` — never the alias the query went
//! through. So before dispatching, the suffix is normalized back to the
//! `{INDEX}_{SCHEMA_HASH}` a variant claims (see [`decode_response`]).
//!
//! The union enum is yours: one single-field variant per document type, named
//! after the search surface it serves. `#[derive(FlussoMultiDocument)]` (the
//! `derive` feature) writes the impl; without it, a hand-written impl is two
//! short members — see the trait docs.
//!
//! Root-scope queries already compose across document types ([`Query<Root>`]
//! carries no document type), so any handle mix works in the builder. A field
//! unmapped in one of the indexes simply doesn't match there — but **sorting**
//! on it errors on the OpenSearch side unless the sort carries an
//! `unmapped_type`; prefer sorting on fields all indexes share (or relevance).
//!
//! [`Query<Root>`]: crate::Query

use std::borrow::Cow;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::Client;
use crate::cursor::{PageCursor, PageRequest, fetch_page};
use crate::error::{Error, Result};
use crate::handles::Sort;
use crate::query::{AsQuery, BoolBuilder, Root};
use crate::search::{Hit, RawCount, SearchResponse};
use crate::walk::{Fetched, Walk};

/// A root that can be a variant of a combined search: one without a context.
///
/// A combined search decodes each hit straight into its variant and has
/// nowhere to take a root's [`Context`](crate::FlussoRoot::Context) from, so a
/// root with read-time fields would come back without them. Such a root is
/// refused here instead: search its index on its own, or declare a second root
/// over the same index without `context`.
pub trait CombinedSearchVariant: crate::FlussoRoot<Context = ()> {}

impl<T: crate::FlussoRoot<Context = ()>> CombinedSearchVariant for T {}

/// A union of [`FlussoScope`](crate::FlussoScope) types searched
/// together — one query, one blended result list, each hit decoded into the
/// variant matching its index.
///
/// `#[derive(FlussoMultiDocument)]` (the `derive` feature) implements it for
/// an enum with one single-field variant per document type. Without the
/// derive, the impl is written by hand — exactly what the derive generates:
///
/// ```no_run
/// use flusso_query::{FlussoScope, FlussoRoot, FlussoMultiDocument, Error, Result, Segment};
/// use serde_json::Value;
/// # #[derive(serde::Deserialize)] struct User { email: String }
/// # impl FlussoScope for User { const PATH: &'static [Segment] = &[]; }
/// # impl FlussoRoot for User {
/// #     type Context = ();
/// #     const INDEX: &'static str = "users";
/// #     const SCHEMA_HASH: &'static str = "xxxxxx";
/// # }
/// # #[derive(serde::Deserialize)] struct Order { status: String }
/// # impl FlussoScope for Order { const PATH: &'static [Segment] = &[]; }
/// # impl FlussoRoot for Order {
/// #     type Context = ();
/// #     const INDEX: &'static str = "orders";
/// #     const SCHEMA_HASH: &'static str = "yyyyyy";
/// # }
///
/// /// One item in the storefront's blended search — name it after the
/// /// surface it serves, like your document structs.
/// enum StoreItem {
///     User(User),
///     Order(Order),
/// }
///
/// impl FlussoMultiDocument for StoreItem {
///     const TARGETS: &'static [(&'static str, &'static str)] = &[
///         (User::INDEX, User::SCHEMA_HASH),
///         (Order::INDEX, Order::SCHEMA_HASH),
///     ];
///
///     fn decode(physical_index: &str, source: Value) -> Result<Self> {
///         if physical_index == User::physical_index() {
///             return Ok(Self::User(serde_json::from_value(source)?));
///         }
///         if physical_index == Order::physical_index() {
///             return Ok(Self::Order(serde_json::from_value(source)?));
///         }
///         Err(Error::UnexpectedIndex { index: physical_index.to_owned() })
///     }
/// }
/// ```
pub trait FlussoMultiDocument: Sized {
    /// The `(logical index, schema hash)` pair of every document type in the
    /// union, in variant order — each is that type's
    /// [`INDEX`](crate::FlussoRoot::INDEX) /
    /// [`SCHEMA_HASH`](crate::FlussoRoot::SCHEMA_HASH).
    const TARGETS: &'static [(&'static str, &'static str)];

    /// Decode one hit's `_source` into the right variant, dispatching on the
    /// hit's physical index name. A hit from an index no variant claims is
    /// [`Error::UnexpectedIndex`].
    fn decode(physical_index: &str, source: Value) -> Result<Self>;

    /// Start a typed query across all of this union's indexes. Like
    /// [`FlussoRoot::query`](crate::FlussoRoot::query), the returned
    /// builder is a plain client-free value.
    fn query() -> MultiSearch<Self> {
        MultiSearch::new()
    }
}

/// A typed query across every index of a [`FlussoMultiDocument`] union — the
/// blended counterpart of [`Search`](crate::Search), with the same clause
/// builder and the same client-free shape.
///
/// Hits come back in **one** relevance-ranked list; `from`/`size` page that
/// blended list, not each index. Terminals: [`send`](Self::send) for a typed
/// page of union values, [`count`](Self::count) for the total matches across
/// all the indexes.
pub struct MultiSearch<U> {
    /// The comma-joined physical index list the request addresses.
    path: String,
    bool_query: BoolBuilder,
    raw: Option<Value>,
    sort: Vec<Sort>,
    from: Option<u64>,
    size: Option<u64>,
    _marker: PhantomData<fn() -> U>,
}

// By hand, not derived: a derive would ask `U: Clone`/`U: Debug` of the
// document type, which the search only names (issue #530).
impl<U> Clone for MultiSearch<U> {
    fn clone(&self) -> Self {
        let Self {
            path,
            bool_query,
            raw,
            sort,
            from,
            size,
            _marker: _,
        } = self;
        Self {
            path: path.clone(),
            bool_query: bool_query.clone(),
            raw: raw.clone(),
            sort: sort.clone(),
            from: *from,
            size: *size,
            _marker: PhantomData,
        }
    }
}

impl<U> std::fmt::Debug for MultiSearch<U> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            path,
            bool_query,
            raw,
            sort,
            from,
            size,
            _marker: _,
        } = self;
        f.debug_struct("MultiSearch")
            .field("path", path)
            .field("bool_query", bool_query)
            .field("raw", raw)
            .field("sort", sort)
            .field("from", from)
            .field("size", size)
            .finish()
    }
}

impl<U: FlussoMultiDocument> MultiSearch<U> {
    /// Start a query across the union's indexes (usually via
    /// [`FlussoMultiDocument::query`]).
    #[must_use]
    pub fn new() -> Self {
        let path = U::TARGETS
            .iter()
            .map(|(index, hash)| format!("{index}_{hash}"))
            .collect::<Vec<_>>()
            .join(",");
        Self {
            path,
            bool_query: BoolBuilder::default(),
            raw: None,
            sort: Vec::new(),
            from: None,
            size: None,
            _marker: PhantomData,
        }
    }

    /// A scoring clause (`bool.must`). Root-scope queries from *any* of the
    /// union's document types compose here; a field unmapped in one index
    /// simply doesn't match there. An absent clause adds nothing.
    #[must_use]
    pub fn query(mut self, query: impl AsQuery<Root>) -> Self {
        if let Some(query) = query.into_query() {
            self.bool_query.push_must(query.into_inner());
        }
        self
    }

    /// A non-scoring, cacheable clause (`bool.filter`). An absent clause adds
    /// nothing — so `filter(opt.map(|v| handle.eq(v)))` is a conditional filter.
    #[must_use]
    pub fn filter(mut self, query: impl AsQuery<Root>) -> Self {
        if let Some(query) = query.into_query() {
            self.bool_query.push_filter(query.into_inner());
        }
        self
    }

    /// An exclusion clause (`bool.must_not`). An absent clause excludes nothing.
    #[must_use]
    pub fn must_not(mut self, query: impl AsQuery<Root>) -> Self {
        if let Some(query) = query.into_query() {
            self.bool_query.push_must_not(query.into_inner());
        }
        self
    }

    /// An optional, scoring clause (`bool.should`). An absent clause adds nothing.
    #[must_use]
    pub fn should(mut self, query: impl AsQuery<Root>) -> Self {
        if let Some(query) = query.into_query() {
            self.bool_query.push_should(query.into_inner());
        }
        self
    }

    /// Append a sort key. It applies to the **blended** list, so the field
    /// must exist in every index of the union (or carry an `unmapped_type` in
    /// its options) — OpenSearch rejects a sort on a field one index lacks.
    /// Relevance (no sort) is always safe.
    #[must_use]
    pub fn sort(mut self, sort: Sort) -> Self {
        self.sort.push(sort);
        self
    }

    /// Append several sort keys at once — e.g. from a
    /// [`SortBuilder`](crate::SortBuilder). Equivalent to repeated [`sort`](Self::sort).
    #[must_use]
    pub fn sorts(mut self, sorts: impl IntoIterator<Item = Sort>) -> Self {
        self.sort.extend(sorts);
        self
    }

    /// Offset of the first hit to return, in the blended list.
    #[must_use]
    pub fn from(mut self, from: u64) -> Self {
        self.from = Some(from);
        self
    }

    /// Maximum number of hits to return, across all the indexes combined.
    #[must_use]
    pub fn size(mut self, size: u64) -> Self {
        self.size = Some(size);
        self
    }

    /// Replace the query body with a raw OpenSearch query DSL value. The
    /// pressure-release valve, as on [`Search`](crate::Search); hits still
    /// decode into the union.
    #[must_use]
    pub fn raw(mut self, query: Value) -> Self {
        self.raw = Some(query);
        self
    }

    /// Page the blended list by **cursor** instead of offset: each page resumes
    /// right after the previous page's last hit, so inserts and deletes never
    /// shift the walk, and a reindex mid-walk repeats nothing. `None`
    /// starts a new walk; pass the previous page's [`SearchResponse::next`] to
    /// continue (see [`PageCursor`]). Live by default;
    /// [`point_in_time`](MultiCursorSearch::point_in_time) pins one fixed view.
    ///
    /// The sort is made total by appending `_index` then `_id` ascending
    /// (ids collide across indexes) unless it already sorts on them. A
    /// [`from`](Self::from) makes the cursor search fail with
    /// [`Error::Cursor`].
    #[must_use]
    pub fn cursor(self, cursor: impl Into<Option<PageCursor>>) -> MultiCursorSearch<U> {
        MultiCursorSearch {
            search: self,
            cursor: cursor.into(),
            pin: None,
        }
    }

    /// The comma-joined physical index list this query addresses — one
    /// `{index}_{hash}` per union variant. For logging and debugging.
    #[must_use]
    pub fn physical_path(&self) -> &str {
        &self.path
    }

    /// The accumulated query alone: the raw override, the bool clauses, or
    /// `match_all` when nothing was added.
    fn query_value(&self) -> Value {
        match &self.raw {
            Some(raw) => raw.clone(),
            None if self.bool_query.is_empty() => crate::handles::match_all_value(),
            None => self.bool_query.to_value(),
        }
    }

    /// The request body this search will POST to `_search`. Pure — useful for
    /// tests and debugging.
    #[must_use]
    pub fn body(&self) -> Value {
        let mut root = Map::new();
        root.insert("query".to_string(), self.query_value());
        if !self.sort.is_empty() {
            let keys = self.sort.iter().map(Sort::to_value).collect();
            root.insert("sort".to_string(), Value::Array(keys));
        }
        if let Some(from) = self.from {
            root.insert("from".to_string(), Value::from(from));
        }
        if let Some(size) = self.size {
            root.insert("size".to_string(), Value::from(size));
        }
        Value::Object(root)
    }

    /// The request body [`count`](Self::count) will POST to `_count`: just
    /// the query (as on [`Search::count_body`](crate::Search::count_body)).
    #[must_use]
    pub fn count_body(&self) -> Value {
        let mut root = Map::new();
        root.insert("query".to_string(), self.query_value());
        Value::Object(root)
    }

    /// Execute the search and decode the blended hits into the union.
    #[tracing::instrument(
        name = "search.multi",
        skip_all,
        fields(
            path = %self.path,
            from = ?self.from,
            size = ?self.size,
            total = tracing::field::Empty,
            took_ms = tracing::field::Empty,
        ),
        err,
    )]
    pub async fn send(&self, client: &Client) -> Result<SearchResponse<U>> {
        let body = self.body();
        let response = client.search_at(&self.path, &indexes::<U>(), &body).await?;
        let page = decode_response::<U>(response, &client.index_prefix)?;
        let span = tracing::Span::current();
        span.record("total", page.total);
        span.record("took_ms", page.took.as_millis() as u64);
        if page.is_partial() {
            tracing::warn!(
                path = %self.path,
                timed_out = page.timed_out,
                shards_failed = page.shards.failed,
                shards_total = page.shards.total,
                "combined search returned partial results"
            );
        }
        tracing::debug!(
            total = page.total,
            hits = page.hits.len(),
            "combined search completed"
        );
        Ok(page)
    }

    /// Count the matches across all the union's indexes, without fetching
    /// any hits.
    #[tracing::instrument(
        name = "search.multi_count",
        skip_all,
        fields(path = %self.path, count = tracing::field::Empty),
        err,
    )]
    pub async fn count(&self, client: &Client) -> Result<u64> {
        let body = self.count_body();
        let response = client.count_at(&self.path, &indexes::<U>(), &body).await?;
        let raw: RawCount = serde_json::from_value(response)?;
        tracing::Span::current().record("count", raw.count);
        tracing::debug!(count = raw.count, "combined count completed");
        Ok(raw.count)
    }
}

/// A [`MultiSearch`] paged by [`PageCursor`] — built by
/// [`MultiSearch::cursor`]. Only the keep-alive and [`send`](Self::send) are
/// reachable: the query is fixed and the cursor owns the page position.
pub struct MultiCursorSearch<U> {
    search: MultiSearch<U>,
    cursor: Option<PageCursor>,
    pin: Option<Duration>,
}

impl<U> Clone for MultiCursorSearch<U> {
    fn clone(&self) -> Self {
        let Self {
            search,
            cursor,
            pin,
        } = self;
        Self {
            search: search.clone(),
            cursor: cursor.clone(),
            pin: *pin,
        }
    }
}

impl<U> std::fmt::Debug for MultiCursorSearch<U> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            search,
            cursor,
            pin,
        } = self;
        f.debug_struct("MultiCursorSearch")
            .field("search", search)
            .field("cursor", cursor)
            .field("pin", pin)
            .finish()
    }
}

/// The tiebreak that makes a blended sort total: ids are unique only within
/// one index, so `_index` comes first.
const UNION_TIEBREAK: &[&str] = &["_index", "_id"];

impl<U: FlussoMultiDocument> MultiCursorSearch<U> {
    /// Pin the walk to one OpenSearch **point-in-time**: every page reads the
    /// index as it was on the first page — no later write, no reindex — at the
    /// cost of a server-side context per walk (OpenSearch ≥ 2.4). Without it,
    /// the walk is live: fresh results, nothing held open. A resumed walk keeps
    /// whichever mode its cursor started in.
    #[must_use]
    pub fn point_in_time(mut self) -> Self {
        self.pin.get_or_insert(crate::cursor::DEFAULT_KEEP_ALIVE);
        self
    }

    /// How long a pinned walk's point-in-time stays open between two pages
    /// (default one minute; every page renews it, and a resumed walk keeps it).
    /// Implies
    /// [`point_in_time`](Self::point_in_time). Once it lapses, the next page
    /// fails with [`Error::CursorExpired`].
    #[must_use]
    pub fn keep_alive(mut self, keep_alive: Duration) -> Self {
        self.pin = Some(keep_alive);
        self
    }

    /// The page request resuming after `cursor`, refusing a search that also
    /// positions itself.
    pub(crate) fn request<'a>(&'a self, cursor: Option<&'a PageCursor>) -> Result<PageRequest<'a>> {
        if self.search.from.is_some() {
            return Err(Error::Cursor(
                "`from` can't be combined with a page cursor".to_string(),
            ));
        }
        let Value::Object(body) = self.search.body() else {
            return Err(Error::Cursor("search body is not an object".to_string()));
        };
        Ok(PageRequest {
            path: &self.search.path,
            body,
            tiebreak: UNION_TIEBREAK,
            targets: U::TARGETS
                .iter()
                .map(|(index, hash)| format!("{index}_{hash}"))
                .collect(),
            indexes: indexes::<U>(),
            cursor,
            pin: self.pin,
        })
    }

    /// Execute one page of the blended list and decode it into the union;
    /// [`SearchResponse::next`] resumes after it.
    pub async fn send(&self, client: &Client) -> Result<SearchResponse<U>> {
        self.send_from(client, self.cursor.as_ref()).await
    }

    /// [`send`](Self::send), resuming after `cursor` instead of the one the
    /// search was built with — what a [`Walk`] drives page by page.
    #[tracing::instrument(
        name = "search.multi_cursor",
        skip_all,
        fields(
            path = %self.search.path,
            resumed = cursor.is_some(),
            total = tracing::field::Empty,
        ),
        err,
    )]
    pub(crate) async fn send_from(
        &self,
        client: &Client,
        cursor: Option<&PageCursor>,
    ) -> Result<SearchResponse<U>> {
        let page = fetch_page(client, self.request(cursor)?).await?;
        let mut decoded = decode_response::<U>(page.response, &client.index_prefix)?;
        decoded.next = page.next;
        tracing::Span::current().record("total", decoded.total);
        if decoded.is_partial() {
            tracing::warn!(
                path = %self.search.path,
                timed_out = decoded.timed_out,
                shards_failed = decoded.shards.failed,
                "combined cursor page returned partial results"
            );
        }
        Ok(decoded)
    }
}

impl<U> MultiCursorSearch<U>
where
    U: FlussoMultiDocument + Send + 'static,
{
    /// Stream the whole blended walk, one [`SearchResponse`] per page. Starts
    /// from this search's cursor and mode; see [`Walk`] for how it ends.
    #[must_use]
    pub fn pages(self, client: &Client) -> Walk<SearchResponse<U>> {
        self.walk(client, Fetched::page)
    }

    /// Stream every hit of the blended walk, page after page. See [`Walk`].
    #[must_use]
    pub fn hits(self, client: &Client) -> Walk<Hit<U>> {
        self.walk(client, Fetched::hits)
    }

    fn walk<I: 'static>(
        self,
        client: &Client,
        items: fn(SearchResponse<U>) -> Fetched<I>,
    ) -> Walk<I> {
        let start = self.cursor.clone();
        let search = Arc::new(self);
        Walk::new(
            client,
            start,
            Box::new(move |client, cursor| {
                let search = Arc::clone(&search);
                Box::pin(
                    async move { Ok(items(search.send_from(&client, cursor.as_ref()).await?)) },
                )
            }),
        )
    }
}

impl<U: FlussoMultiDocument> Default for MultiSearch<U> {
    fn default() -> Self {
        Self::new()
    }
}

/// Decode a combined `_search` response: the usual envelope, but each hit's
/// `_source` is dispatched by the hit's `_index` into the union.
///
/// Each `_index` is normalized to a variant's `physical_index()` in two steps
/// before dispatch:
///
/// 1. **Prefix.** `prefix` (the client's index prefix) is stripped — empty for
///    an unprefixed deployment.
/// 2. **Generation suffix.** A hit's `_index` is the *concrete* index behind the
///    hash alias (`{INDEX}_{SCHEMA_HASH}_{n}`), so the trailing `_{n}` is
///    normalized away. This is anchored on the union's known targets rather than
///    blindly trimming a trailing `_{digits}`: a name maps to a target when it
///    equals that target's `{INDEX}_{SCHEMA_HASH}` or is `{that}_{digits}`. The
///    anchor matters because the eight-hex `SCHEMA_HASH` can itself be all digits
///    — so a bare `{INDEX}_{numeric-hash}` (a legacy un-suffixed index) must not
///    be mistaken for a generation of `{INDEX}`.
///
/// A name matching no target is passed through unchanged, so the variant's
/// `decode` reports it as [`Error::UnexpectedIndex`].
pub(crate) fn decode_response<U: FlussoMultiDocument>(
    value: Value,
    prefix: &str,
) -> Result<SearchResponse<U>> {
    let raw: RawMultiResponse = serde_json::from_value(value)?;
    let hits = raw
        .hits
        .hits
        .into_iter()
        .map(|hit| {
            let stripped = hit.index.strip_prefix(prefix).unwrap_or(&hit.index);
            let index = dispatch_index::<U>(stripped);
            Ok(Hit {
                id: hit.id,
                score: hit.score.unwrap_or(0.0),
                sort: hit.sort,
                source: U::decode(index.as_ref(), hit.source)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(SearchResponse {
        total: raw.hits.total.value,
        max_score: raw.hits.max_score,
        hits,
        took: Duration::from_millis(raw.took),
        timed_out: raw.timed_out,
        shards: raw.shards.into(),
        next: None,
    })
}

/// Normalize a (prefix-stripped) hit `_index` to the `physical_index()` of the
/// union target it belongs to, collapsing the generation suffix the sink's hash
/// alias hides. Returns the canonical `{INDEX}_{SCHEMA_HASH}` when the name is
/// that target or a `{target}_{digits}` generation of it; otherwise the name
/// unchanged (so dispatch misses and surfaces `UnexpectedIndex`).
fn dispatch_index<U: FlussoMultiDocument>(stripped: &str) -> Cow<'_, str> {
    for (index, hash) in U::TARGETS {
        let physical = format!("{index}_{hash}");
        if stripped == physical || is_generation_of(stripped, &physical) {
            return Cow::Owned(physical);
        }
    }
    Cow::Borrowed(stripped)
}

/// Whether `name` is `{physical}_{digits}` — a concrete generation of the hash
/// alias `physical`. The remainder after `physical_` must be a non-empty run of
/// ASCII digits (the sink's generation counter).
pub(crate) fn is_generation_of(name: &str, physical: &str) -> bool {
    name.strip_prefix(physical)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|generation| {
            !generation.is_empty() && generation.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[derive(Deserialize)]
struct RawMultiResponse {
    #[serde(default)]
    took: u64,
    #[serde(default)]
    timed_out: bool,
    #[serde(rename = "_shards", default)]
    shards: crate::search::RawShards,
    hits: RawMultiHits,
}

#[derive(Deserialize)]
struct RawMultiHits {
    total: RawMultiTotal,
    #[serde(default)]
    max_score: Option<f32>,
    hits: Vec<RawMultiHit>,
}

#[derive(Deserialize)]
struct RawMultiTotal {
    value: u64,
}

#[derive(Deserialize)]
struct RawMultiHit {
    #[serde(rename = "_index")]
    index: String,
    #[serde(rename = "_id")]
    id: String,
    #[serde(rename = "_score", default)]
    score: Option<f32>,
    #[serde(default)]
    sort: Vec<Value>,
    #[serde(rename = "_source")]
    source: Value,
}

/// The logical indexes of a union: what a fence on it waits on.
fn indexes<U: FlussoMultiDocument>() -> Vec<&'static str> {
    U::TARGETS.iter().map(|(index, _)| *index).collect()
}
