//! The [`Search`] builder and the typed [`SearchResponse`] / [`Hit`] results.

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::Client;
use crate::cursor::{FetchedPage, PageCursor, PageRequest, fetch_page};
use crate::error::Error;
use crate::error::Result;
use crate::handles::{MinimumShouldMatch, NestedProjection, Sort};
use crate::path::Segment;
use crate::query::{AsQuery, BoolBuilder, Root};
use crate::walk::{Fetched, Walk};

/// A view onto a flusso-maintained index — the root document **or** any of its
/// `nested` element projections. Every struct `#[derive(FlussoDocument)]`
/// generates carries a [`PATH`](Self::PATH): the chain of container levels from
/// the index root down to this view, which a nesting-aware sort reads to render
/// the right `nested` clause. The root's `PATH` is empty.
///
/// The index-pointing operations (`query`/`get`, the index name + hash) live on
/// the [`FlussoRoot`] supertrait, emitted **only** for the root — so a child
/// projection cannot start a search.
pub trait FlussoScope {
    /// This view's position from the index root, outermost first. Empty for the
    /// root and for any flattened-object scope (no `nested` boundary above it).
    const PATH: &'static [Segment];
}

/// The **root** document bound to a flusso-maintained index — the entry point for
/// queries. `#[derive(FlussoDocument)]` implements this only for the struct with
/// no `path` (the index root).
///
/// The derive supplies [`INDEX`](Self::INDEX) and [`SCHEMA_HASH`](Self::SCHEMA_HASH)
/// (the physical index is `{INDEX}_{SCHEMA_HASH}`, exactly what the OpenSearch
/// sink writes); [`query`](Self::query) and [`get`](Self::get) are provided.
/// `DeserializeOwned` is required so search hits and fetched documents decode.
pub trait FlussoRoot: FlussoScope + DeserializeOwned {
    /// The request-time values this root's read-time fields are decided
    /// from: the clock, the caller. `()` for a root that has none. See
    /// [`rules`](crate::rules).
    type Context;

    /// The logical index name this binding queries.
    const INDEX: &'static str;

    /// The schema hash this binding was generated from (the physical-index suffix).
    const SCHEMA_HASH: &'static str;

    /// The physical index this binding addresses — `{INDEX}_{SCHEMA_HASH}`,
    /// exactly what the sink writes. Useful for logging, admin, and
    /// hand-written [`FlussoMultiDocument`](crate::FlussoMultiDocument) impls
    /// dispatching hits by their `_index`.
    fn physical_index() -> String {
        format!("{}_{}", Self::INDEX, Self::SCHEMA_HASH)
    }

    /// Start a typed query against this index. No client is involved: the
    /// returned [`Search`] is a plain value — build it anywhere, store it,
    /// clone it, and hand a [`Client`] to a terminal
    /// ([`send`](Search::send) / [`ids`](Search::ids) / [`count`](Search::count))
    /// when it's time to run.
    fn query() -> Search<Self>
    where
        Self: FlussoRoot<Context = ()>,
    {
        Self::query_in(&())
    }

    /// Fetch one document by id; `None` when absent.
    fn get(
        client: &Client,
        id: impl std::fmt::Display,
    ) -> impl std::future::Future<Output = Result<Option<Self>>>
    where
        Self: FlussoRoot<Context = ()>,
    {
        Self::get_in(&(), client, id)
    }

    /// What this root computes on a fetched document, bound to `cx`. Empty
    /// unless the root declares read-time fields; the derive writes it.
    #[doc(hidden)]
    fn computation(_cx: &Self::Context) -> crate::rules::Computation {
        crate::rules::Computation::none()
    }

    /// [`query`](Self::query) for a root of any context: `cx` decides the
    /// read-time fields of every document the search returns. A root with a
    /// context also gets this as its own `query(&cx)`.
    fn query_in(cx: &Self::Context) -> Search<Self> {
        Search::new(Self::INDEX, Self::SCHEMA_HASH).computing(Self::computation(cx))
    }

    /// [`get`](Self::get) for a root of any context. A root with a context
    /// also gets this as its own `get(&cx, client, id)`.
    fn get_in(
        cx: &Self::Context,
        client: &Client,
        id: impl std::fmt::Display,
    ) -> impl std::future::Future<Output = Result<Option<Self>>> {
        client.get_one_with::<Self>(Self::INDEX, Self::SCHEMA_HASH, id, Self::computation(cx))
    }
}

/// A typed query against one index — a plain, client-free value.
///
/// Built from [`FlussoRoot::query`] (or `Search::new(index, hash)` by
/// hand). Clauses accumulate into a bool query: `query`/`should` score,
/// `filter`/`must_not` don't. Because no client (and no lifetime) is
/// involved, a `Search` can be named, stored, cloned, and reused; a [`Client`]
/// appears only at the terminals — [`Search::send`] for a page of hits,
/// [`Search::ids`] for a page of bare document ids, [`Search::count`] for
/// just the number of matches (all `&self`, so running consumes nothing) —
/// or several searches go in one round-trip via [`Client::msearch`].
pub struct Search<T> {
    index: String,
    hash: String,
    bool_query: BoolBuilder,
    raw: Option<Value>,
    sort: Vec<Sort>,
    from: Option<u64>,
    size: Option<u64>,
    nested: Vec<NestedProjection>,
    min_score: Option<f32>,
    track_total_hits: Option<Value>,
    track_scores: Option<bool>,
    search_after: Option<Vec<Value>>,
    collapse: Option<Value>,
    post_filter: Option<Value>,
    highlight: Option<Highlight>,
    /// The read-time fields to write into each hit before it decodes.
    computation: Option<crate::rules::Computation>,
    _marker: PhantomData<fn() -> T>,
}

// By hand, not derived: a derive would ask `T: Clone`/`T: Debug` of the
// document type, which the search only names (issue #530).
impl<T> Clone for Search<T> {
    fn clone(&self) -> Self {
        let Self {
            index,
            hash,
            bool_query,
            raw,
            sort,
            from,
            size,
            nested,
            min_score,
            track_total_hits,
            track_scores,
            search_after,
            collapse,
            post_filter,
            highlight,
            computation,
            _marker: _,
        } = self;
        Self {
            index: index.clone(),
            hash: hash.clone(),
            bool_query: bool_query.clone(),
            raw: raw.clone(),
            sort: sort.clone(),
            from: *from,
            size: *size,
            nested: nested.clone(),
            min_score: *min_score,
            track_total_hits: track_total_hits.clone(),
            track_scores: *track_scores,
            search_after: search_after.clone(),
            collapse: collapse.clone(),
            post_filter: post_filter.clone(),
            highlight: highlight.clone(),
            computation: computation.clone(),
            _marker: PhantomData,
        }
    }
}

impl<T> std::fmt::Debug for Search<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            index,
            hash,
            bool_query,
            raw,
            sort,
            from,
            size,
            nested,
            min_score,
            track_total_hits,
            track_scores,
            search_after,
            collapse,
            post_filter,
            highlight,
            computation,
            _marker: _,
        } = self;
        f.debug_struct("Search")
            .field("index", index)
            .field("hash", hash)
            .field("bool_query", bool_query)
            .field("raw", raw)
            .field("sort", sort)
            .field("from", from)
            .field("size", size)
            .field("nested", nested)
            .field("min_score", min_score)
            .field("track_total_hits", track_total_hits)
            .field("track_scores", track_scores)
            .field("search_after", search_after)
            .field("collapse", collapse)
            .field("post_filter", post_filter)
            .field("highlight", highlight)
            .field("computation", computation)
            .finish()
    }
}

impl<T> Search<T> {
    /// Start a query against `index` (the logical name) and its schema `hash`.
    pub fn new(index: impl Into<String>, hash: impl Into<String>) -> Self {
        Self {
            index: index.into(),
            hash: hash.into(),
            bool_query: BoolBuilder::default(),
            raw: None,
            sort: Vec::new(),
            from: None,
            size: None,
            nested: Vec::new(),
            min_score: None,
            track_total_hits: None,
            track_scores: None,
            search_after: None,
            collapse: None,
            post_filter: None,
            highlight: None,
            computation: None,
            _marker: PhantomData,
        }
    }

    fn computing(mut self, computation: crate::rules::Computation) -> Self {
        self.computation = (!computation.is_empty()).then_some(computation);
        self
    }

    /// Refuse to run when one of the root's rule fields cannot be evaluated,
    /// before anything is sent: such a search has no honest result, whether or
    /// not this request would have decoded a document.
    pub(crate) fn runnable(&self) -> Result<()> {
        match &self.computation {
            Some(computation) => computation.check(),
            None => Ok(()),
        }
    }

    /// Write the read-time fields into every hit of a raw `_search` response.
    pub(crate) fn compute(&self, response: &mut Value) -> Result<()> {
        match &self.computation {
            Some(computation) => computation.apply_response(response),
            None => Ok(()),
        }
    }

    /// The rule-field sorts that share the one `_score` key: the first, and
    /// every one directly after it.
    fn rank_run(&self) -> Option<std::ops::Range<usize>> {
        let first = self.sort.iter().position(|sort| sort.rank().is_some())?;
        let length = self
            .sort
            .iter()
            .skip(first)
            .take_while(|sort| sort.rank().is_some())
            .count();
        Some(first..first + length)
    }

    /// Why this search's rule-field sorts cannot run as asked, if they cannot.
    fn rank_refusal(&self, run: &std::ops::Range<usize>) -> Option<&'static str> {
        let outside_run = |(at, sort): (usize, &Sort)| !run.contains(&at) && sort.rank().is_some();
        if self.sort.iter().enumerate().any(outside_run) {
            return Some(
                "two rule-field sorts are separated by another sort key: they share the score, \
                 so the second must directly follow the first",
            );
        }
        if self.sort.iter().any(Sort::sorts_on_score) {
            return Some(
                "a rule-field sort and a relevance sort are both in this search: the rule \
                 field's order replaces the score, so there is no relevance left to sort by",
            );
        }
        if self.min_score.is_some() {
            return Some(
                "`min_score` is set on a search sorted by a rule field: the rule field's order \
                 replaces the score, so `min_score` would cut by rank",
            );
        }
        // The score is a 32-bit float, exact for whole numbers up to 2^24.
        let packed = self
            .sort
            .iter()
            .filter_map(Sort::rank)
            .try_fold(1_u64, |total, rank| total.checked_mul(rank.top + 1));
        if packed.is_none_or(|total| total > 1 << 24) {
            return Some(
                "the rule-field sorts of this search have more value combinations than one \
                 score can keep apart; sort by fewer of them",
            );
        }
        None
    }

    /// A rule-field sort ranks through the score, so its functions wrap the
    /// query. Several in a row pack into one score, most significant first; a
    /// later one sorting the other way gets its ranks reversed.
    fn ranked(&self, query: Value) -> Value {
        let Some(run) = self.rank_run() else {
            return query;
        };
        if self.rank_refusal(&run).is_some() {
            return query;
        }
        let ranks: Vec<_> = self.sort.iter().filter_map(Sort::rank).collect();
        let descending = ranks.first().is_some_and(|rank| rank.descending);
        let mut query = query;
        for (place, rank) in ranks.iter().enumerate() {
            let scale: u64 = ranks
                .iter()
                .skip(place + 1)
                .map(|later| later.top + 1)
                .product();
            let functions: Vec<Value> = rank
                .functions
                .iter()
                .map(|function| {
                    let weight = if rank.descending == descending {
                        function.weight
                    } else {
                        rank.top + 1 - function.weight
                    };
                    serde_json::json!({ "filter": function.filter, "weight": weight * scale })
                })
                .collect();
            query = serde_json::json!({ "function_score": {
                "query": query,
                "functions": functions,
                "score_mode": "first",
                "boost_mode": if place == 0 { "replace" } else { "sum" },
            } });
        }
        query
    }

    /// The `sort` array. A run of rule-field sorts is the one `_score` key, in
    /// the direction of the first; a combination that cannot run is the
    /// stand-in clause that stops the request before it is sent.
    fn sort_keys(&self) -> Vec<Value> {
        let Some(run) = self.rank_run() else {
            return self.sort.iter().map(Sort::to_value).collect();
        };
        if let Some(reason) = self.rank_refusal(&run) {
            return vec![crate::rules::invalid(reason)];
        }
        self.sort
            .iter()
            .enumerate()
            .filter(|(at, _)| !run.contains(at) || *at == run.start)
            .map(|(_, sort)| match sort.rank() {
                Some(rank) => {
                    let order = if rank.descending { "desc" } else { "asc" };
                    serde_json::json!({ "_score": { "order": order } })
                }
                None => sort.to_value(),
            })
            .collect()
    }

    /// A scoring clause (`bool.must`). Accepts any root-scope [`AsQuery`]; an
    /// absent one (e.g. a `None` optional) adds nothing.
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

    /// Require at least this many `should` clauses to match. Beside `query` /
    /// `filter` clauses, `should` defaults to non-constraining (scoring only);
    /// setting this makes a top-level `should`-group a real filter. Accepts a
    /// count (`1`) or [`MinimumShouldMatch::percent`] / `raw`.
    #[must_use]
    pub fn min_should_match(mut self, value: impl Into<MinimumShouldMatch>) -> Self {
        self.bool_query
            .set_min_should_match(value.into().to_value());
        self
    }

    #[must_use]
    pub fn sort(mut self, sort: Sort) -> Self {
        self.sort.push(sort);
        self
    }

    /// Append several sort keys at once — e.g. straight from a
    /// [`SortBuilder`](crate::SortBuilder). Equivalent to repeated [`sort`](Self::sort).
    #[must_use]
    pub fn sorts(mut self, sorts: impl IntoIterator<Item = Sort>) -> Self {
        self.sort.extend(sorts);
        self
    }

    /// Drop hits scoring below `min_score`.
    #[must_use]
    pub fn min_score(mut self, min_score: f32) -> Self {
        self.min_score = Some(min_score);
        self
    }

    /// Control how the hit total is counted. `true` counts exactly, `false`
    /// disables counting, an integer caps accuracy at that many (e.g. `10_000`).
    #[must_use]
    pub fn track_total_hits(mut self, track: impl Into<Value>) -> Self {
        self.track_total_hits = Some(track.into());
        self
    }

    /// Compute relevance scores even when sorting by a field.
    #[must_use]
    pub fn track_scores(mut self, track: bool) -> Self {
        self.track_scores = Some(track);
        self
    }

    /// Deep-paginate after the given sort values (the last hit's `sort` array
    /// from the previous page). Pair with a deterministic [`sort`](Self::sort).
    #[must_use]
    pub fn search_after(mut self, values: impl IntoIterator<Item = impl Into<Value>>) -> Self {
        self.search_after = Some(values.into_iter().map(Into::into).collect());
        self
    }

    /// Collapse hits so only the top hit per `field` value is returned.
    #[must_use]
    pub fn collapse(mut self, field: impl Into<String>) -> Self {
        let mut body = Map::new();
        body.insert("field".to_string(), Value::String(field.into()));
        self.collapse = Some(Value::Object(body));
        self
    }

    /// A filter applied **after** scoring/aggregation — narrows the returned
    /// hits without affecting scores or aggregations.
    #[must_use]
    pub fn post_filter(mut self, query: impl AsQuery<Root>) -> Self {
        if let Some(query) = query.into_query() {
            self.post_filter = Some(query.to_value());
        }
        self
    }

    /// Attach match highlighting (see [`Highlight`]).
    #[must_use]
    pub fn highlight(mut self, highlight: Highlight) -> Self {
        self.highlight = Some(highlight);
        self
    }

    /// Offset of the first hit to return.
    #[must_use]
    pub fn from(mut self, from: u64) -> Self {
        self.from = Some(from);
        self
    }

    /// Maximum number of hits to return.
    #[must_use]
    pub fn size(mut self, size: u64) -> Self {
        self.size = Some(size);
        self
    }

    /// Replace the query body with a raw OpenSearch query DSL value. The
    /// pressure-release valve for anything the typed builder can't express;
    /// results still deserialize into `T`.
    #[must_use]
    pub fn raw(mut self, query: Value) -> Self {
        self.raw = Some(query);
        self
    }

    /// Shape a nested array in the results (built via `Nested::matching` /
    /// `Nested::project`). Each hit's `source.<path>` is replaced with the
    /// matching subset; this does **not** change which parents match.
    #[must_use]
    pub fn filter_nested(mut self, projection: NestedProjection) -> Self {
        self.nested.push(projection);
        self
    }

    /// Page this search by **cursor** instead of offset: each page comes back
    /// with a [`SearchResponse::next`] cursor that resumes right after its last
    /// hit, so inserts and deletes never shift the walk and depth is
    /// unlimited. `None` starts a new walk; pass the previous page's `next` to
    /// continue (see [`PageCursor`]). Live by default;
    /// [`point_in_time`](CursorSearch::point_in_time) pins one fixed view.
    ///
    /// The sort is made total by appending `_id` ascending unless it already
    /// sorts on `_id`. A [`from`](Self::from) or raw
    /// [`search_after`](Self::search_after) makes the cursor search fail with
    /// [`Error::Cursor`]: the cursor owns the position.
    #[must_use]
    pub fn cursor(self, cursor: impl Into<Option<PageCursor>>) -> CursorSearch<T> {
        CursorSearch {
            search: self,
            cursor: cursor.into(),
            pin: None,
        }
    }

    /// The accumulated query alone: the raw override, the bool clauses, or
    /// `match_all` when nothing was added. Shared by [`body`](Self::body) and
    /// [`count_body`](Self::count_body).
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
        let query = self.query_value();

        // `filter_nested` projections collect `inner_hits` without filtering
        // parents: they sit in `should` of a bool whose `must` holds the real
        // query, so (with `must` present) they're optional and only attach hits.
        let query = if self.nested.is_empty() {
            query
        } else {
            let mut bool_body = Map::new();
            bool_body.insert("must".to_string(), Value::Array(vec![query]));
            let shoulds = self.nested.iter().map(NestedProjection::to_value).collect();
            bool_body.insert("should".to_string(), Value::Array(shoulds));
            let mut outer = Map::new();
            outer.insert("bool".to_string(), Value::Object(bool_body));
            Value::Object(outer)
        };

        let mut root = Map::new();
        // Outermost, so a projection's `should` cannot add to the rank.
        root.insert("query".to_string(), self.ranked(query));
        self.insert_page_params(&mut root);
        self.insert_search_level(&mut root, true);
        Value::Object(root)
    }

    /// Add the page-shaping keys (`sort` / `from` / `size`) to a request body.
    /// Shared by [`body`](Self::body) and [`ids_body`](Self::ids_body).
    fn insert_page_params(&self, root: &mut Map<String, Value>) {
        if !self.sort.is_empty() {
            root.insert("sort".to_string(), Value::Array(self.sort_keys()));
        }
        if let Some(from) = self.from {
            root.insert("from".to_string(), Value::from(from));
        }
        if let Some(size) = self.size {
            root.insert("size".to_string(), Value::from(size));
        }
    }

    /// Add the search-level keys that shape *which* hits return and how the
    /// total/scores are reported (`min_score`, `track_total_hits`,
    /// `track_scores`, `search_after`, `collapse`, `post_filter`, and —
    /// `with_highlight` only — `highlight`). Shared by [`body`](Self::body) and
    /// [`ids_body`](Self::ids_body); `highlight` is skipped for ids (no source
    /// to highlight). `_count` gets none of these.
    fn insert_search_level(&self, root: &mut Map<String, Value>, with_highlight: bool) {
        if let Some(min_score) = self.min_score {
            root.insert("min_score".to_string(), Value::from(min_score));
        }
        if let Some(track) = &self.track_total_hits {
            root.insert("track_total_hits".to_string(), track.clone());
        }
        if let Some(track) = self.track_scores {
            root.insert("track_scores".to_string(), Value::Bool(track));
        }
        if let Some(values) = &self.search_after {
            root.insert("search_after".to_string(), Value::Array(values.clone()));
        }
        if let Some(collapse) = &self.collapse {
            root.insert("collapse".to_string(), collapse.clone());
        }
        if let Some(post_filter) = &self.post_filter {
            root.insert("post_filter".to_string(), post_filter.clone());
        }
        if with_highlight && let Some(highlight) = &self.highlight {
            root.insert("highlight".to_string(), highlight.to_value());
        }
    }

    /// The request body [`count`](Self::count) will POST to `_count`: just the
    /// query. Sort, `from`/`size`, and `filter_nested` projections are dropped —
    /// `_count` accepts none of them, and none of them changes which documents
    /// match. Pure — useful for tests and debugging.
    #[must_use]
    pub fn count_body(&self) -> Value {
        let mut root = Map::new();
        root.insert("query".to_string(), self.query_value());
        Value::Object(root)
    }

    /// The request body [`ids`](Self::ids) will POST to `_search`: the query
    /// plus sort and pagination, with `_source: false` so hits carry only
    /// their `_id` and nothing is fetched from stored source. `filter_nested`
    /// projections are dropped — they shape returned sources, and there are
    /// none. Pure — useful for tests and debugging.
    #[must_use]
    pub fn ids_body(&self) -> Value {
        let mut root = Map::new();
        root.insert("query".to_string(), self.ranked(self.query_value()));
        self.insert_page_params(&mut root);
        self.insert_search_level(&mut root, false);
        root.insert("_source".to_string(), Value::Bool(false));
        Value::Object(root)
    }

    /// Execute the search and return only the matching document ids (the root
    /// primary keys, stringified by OpenSearch) — no sources are fetched, so
    /// this is the cheap way to feed another lookup (e.g. load the rows from
    /// Postgres). Sort, [`from`](Self::from), and [`size`](Self::size) apply
    /// as in [`send`](Self::send); the page's ids are returned in order.
    #[tracing::instrument(
        name = "search.ids",
        skip_all,
        fields(index = %self.index, returned = tracing::field::Empty),
        err,
    )]
    pub async fn ids(&self, client: &Client) -> Result<Vec<String>> {
        self.runnable()?;
        let body = self.ids_body();
        let response = client
            .search_at(&self.physical_index(), &[&self.index], &body)
            .await?;
        let raw: RawIdsResponse = serde_json::from_value(response)?;
        let ids: Vec<String> = raw.hits.hits.into_iter().map(|hit| hit.id).collect();
        tracing::Span::current().record("returned", ids.len());
        tracing::debug!(returned = ids.len(), "ids search completed");
        Ok(ids)
    }

    /// The logical index this query reads: what a fence waits on.
    pub(crate) fn index(&self) -> &str {
        &self.index
    }

    /// The physical index this query addresses (`{index}_{hash}` — exactly
    /// what the sink writes). Crate-internal: [`Client::msearch`] renders it
    /// into each NDJSON header line.
    pub(crate) fn physical_index(&self) -> String {
        format!("{}_{}", self.index, self.hash)
    }

    /// The paths of the accumulated [`filter_nested`](Self::filter_nested)
    /// projections, for post-processing a response with [`merge_inner_hits`].
    pub(crate) fn nested_paths(&self) -> Vec<&str> {
        self.nested.iter().map(NestedProjection::path).collect()
    }

    /// Execute the query as a count: how many documents match, without fetching
    /// (or scoring) any hits — cheaper than [`send`](Self::send) when only the
    /// total is needed. Sort, pagination, and nested projections are ignored
    /// (see [`count_body`](Self::count_body)).
    #[tracing::instrument(
        name = "search.count",
        skip_all,
        fields(index = %self.index, count = tracing::field::Empty),
        err,
    )]
    pub async fn count(&self, client: &Client) -> Result<u64> {
        self.runnable()?;
        let body = self.count_body();
        let response = client
            .count_at(&self.physical_index(), &[&self.index], &body)
            .await?;
        let raw: RawCount = serde_json::from_value(response)?;
        tracing::Span::current().record("count", raw.count);
        tracing::debug!(count = raw.count, "count completed");
        Ok(raw.count)
    }
}

impl<T> Search<T>
where
    T: DeserializeOwned,
{
    /// Execute the search and decode the hits into `SearchResponse<T>`.
    #[tracing::instrument(
        name = "search.send",
        skip_all,
        fields(
            index = %self.index,
            from = ?self.from,
            size = ?self.size,
            total = tracing::field::Empty,
            took_ms = tracing::field::Empty,
        ),
        err,
    )]
    pub async fn send(&self, client: &Client) -> Result<SearchResponse<T>> {
        self.runnable()?;
        let body = self.body();
        let mut response = client
            .search_at(&self.physical_index(), &[&self.index], &body)
            .await?;
        let paths = self.nested_paths();
        if !paths.is_empty() {
            merge_inner_hits(&mut response, &paths);
        }
        self.compute(&mut response)?;
        let page = SearchResponse::from_value(response)?;
        let span = tracing::Span::current();
        span.record("total", page.total);
        span.record("took_ms", page.took.as_millis() as u64);
        if page.is_partial() {
            tracing::warn!(
                index = %self.index,
                timed_out = page.timed_out,
                shards_failed = page.shards.failed,
                shards_total = page.shards.total,
                "search returned partial results"
            );
        }
        tracing::debug!(
            total = page.total,
            hits = page.hits.len(),
            "search completed"
        );
        Ok(page)
    }
}

/// A [`Search`] paged by [`PageCursor`] — built by [`Search::cursor`]. Only
/// the keep-alive and the terminals are reachable: the query is fixed and the
/// cursor owns the page position.
pub struct CursorSearch<T> {
    search: Search<T>,
    cursor: Option<PageCursor>,
    pin: Option<Duration>,
}

impl<T> Clone for CursorSearch<T> {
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

impl<T> std::fmt::Debug for CursorSearch<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            search,
            cursor,
            pin,
        } = self;
        f.debug_struct("CursorSearch")
            .field("search", search)
            .field("cursor", cursor)
            .field("pin", pin)
            .finish()
    }
}

/// A page of bare document ids from [`CursorSearch::ids`], with the cursor
/// that resumes after it.
#[derive(Debug, Clone)]
pub struct IdsPage {
    /// The page's document ids, in order.
    pub ids: Vec<String>,
    /// The cursor that resumes right after this page; `None` on the last page.
    pub next: Option<PageCursor>,
}

/// The tiebreak that makes a single-index sort total: `_id` is the root
/// primary key, unique within the index.
const SINGLE_INDEX_TIEBREAK: &[&str] = &["_id"];

impl<T> CursorSearch<T> {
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

    /// The page request for `body` (a full search body or the ids body)
    /// against `path`, resuming after `cursor`, refusing a search that also
    /// positions itself.
    pub(crate) fn request<'a>(
        &'a self,
        body: Value,
        path: &'a str,
        cursor: Option<&'a PageCursor>,
    ) -> Result<PageRequest<'a>> {
        if self.search.from.is_some() {
            return Err(Error::Cursor(
                "`from` can't be combined with a page cursor".to_string(),
            ));
        }
        if self.search.search_after.is_some() {
            return Err(Error::Cursor(
                "`search_after` can't be combined with a page cursor".to_string(),
            ));
        }
        let Value::Object(body) = body else {
            return Err(Error::Cursor("search body is not an object".to_string()));
        };
        Ok(PageRequest {
            path,
            body,
            tiebreak: SINGLE_INDEX_TIEBREAK,
            targets: vec![self.search.physical_index()],
            indexes: vec![self.search.index.as_str()],
            cursor,
            pin: self.pin,
        })
    }

    /// Run one page from `body` (a full search body or the ids body).
    async fn fetch(
        &self,
        client: &Client,
        body: Value,
        cursor: Option<&PageCursor>,
    ) -> Result<FetchedPage> {
        self.search.runnable()?;
        let path = self.search.physical_index();
        fetch_page(client, self.request(body, &path, cursor)?).await
    }

    /// Execute one page and return only its document ids (no sources), with
    /// the cursor that resumes after it — the cheap way to walk every match
    /// (e.g. to load the rows from Postgres).
    pub async fn ids(&self, client: &Client) -> Result<IdsPage> {
        self.ids_from(client, self.cursor.as_ref()).await
    }

    /// [`ids`](Self::ids), resuming after `cursor` instead of the one the
    /// search was built with — what a [`Walk`] drives page by page.
    #[tracing::instrument(
        name = "search.cursor_ids",
        skip_all,
        fields(index = %self.search.index, returned = tracing::field::Empty),
        err,
    )]
    pub(crate) async fn ids_from(
        &self,
        client: &Client,
        cursor: Option<&PageCursor>,
    ) -> Result<IdsPage> {
        let page = self.fetch(client, self.search.ids_body(), cursor).await?;
        let raw: RawIdsResponse = serde_json::from_value(page.response)?;
        let ids: Vec<String> = raw.hits.hits.into_iter().map(|hit| hit.id).collect();
        tracing::Span::current().record("returned", ids.len());
        Ok(IdsPage {
            ids,
            next: page.next,
        })
    }
}

impl<T> CursorSearch<T>
where
    T: DeserializeOwned,
{
    /// Execute one page and decode its hits; [`SearchResponse::next`] resumes
    /// after it.
    pub async fn send(&self, client: &Client) -> Result<SearchResponse<T>> {
        self.send_from(client, self.cursor.as_ref()).await
    }

    /// [`send`](Self::send), resuming after `cursor` instead of the one the
    /// search was built with — what a [`Walk`] drives page by page.
    #[tracing::instrument(
        name = "search.cursor_send",
        skip_all,
        fields(
            index = %self.search.index,
            resumed = cursor.is_some(),
            total = tracing::field::Empty,
        ),
        err,
    )]
    pub(crate) async fn send_from(
        &self,
        client: &Client,
        cursor: Option<&PageCursor>,
    ) -> Result<SearchResponse<T>> {
        let page = self.fetch(client, self.search.body(), cursor).await?;
        let mut response = page.response;
        let paths = self.search.nested_paths();
        if !paths.is_empty() {
            merge_inner_hits(&mut response, &paths);
        }
        self.search.compute(&mut response)?;
        let mut decoded = SearchResponse::from_value(response)?;
        decoded.next = page.next;
        tracing::Span::current().record("total", decoded.total);
        if decoded.is_partial() {
            tracing::warn!(
                index = %self.search.index,
                timed_out = decoded.timed_out,
                shards_failed = decoded.shards.failed,
                "cursor page returned partial results"
            );
        }
        Ok(decoded)
    }
}

impl<T> CursorSearch<T>
where
    T: DeserializeOwned + Send + 'static,
{
    /// Stream the whole walk, one [`SearchResponse`] per page — `total`,
    /// timing, and partial-result flags included. Starts from this search's
    /// cursor and mode; see [`Walk`] for how it ends.
    #[must_use]
    pub fn pages(self, client: &Client) -> Walk<SearchResponse<T>> {
        self.walk(client, Fetched::page)
    }

    /// Stream every hit of the walk, page after page. See [`Walk`].
    #[must_use]
    pub fn hits(self, client: &Client) -> Walk<Hit<T>> {
        self.walk(client, Fetched::hits)
    }

    fn walk<I: 'static>(
        self,
        client: &Client,
        items: fn(SearchResponse<T>) -> Fetched<I>,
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

impl<T: 'static> CursorSearch<T> {
    /// Stream every document id of the walk (no sources fetched), page after
    /// page — the cheap way to feed every match into another lookup. See
    /// [`Walk`].
    #[must_use]
    pub fn id_stream(self, client: &Client) -> Walk<String> {
        let start = self.cursor.clone();
        let search = Arc::new(self);
        Walk::new(
            client,
            start,
            Box::new(move |client, cursor| {
                let search = Arc::clone(&search);
                Box::pin(async move {
                    let page = search.ids_from(&client, cursor.as_ref()).await?;
                    Ok(Fetched {
                        items: page.ids,
                        next: page.next,
                    })
                })
            }),
        )
    }
}

/// Replace each `paths` array in every hit's `_source` with that path's
/// `inner_hits` subset, so the typed source carries the filtered nested array.
pub(crate) fn merge_inner_hits(response: &mut Value, paths: &[&str]) {
    let Some(hits) = response
        .get_mut("hits")
        .and_then(|hits| hits.get_mut("hits"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for hit in hits {
        let inner = match hit.get("inner_hits") {
            Some(inner) => inner.clone(),
            None => continue,
        };
        let Some(source) = hit.get_mut("_source").and_then(Value::as_object_mut) else {
            continue;
        };
        for path in paths {
            let subset: Vec<Value> = inner
                .get(*path)
                .and_then(|hit| hit.get("hits"))
                .and_then(|hits| hits.get("hits"))
                .and_then(Value::as_array)
                .map(|hits| {
                    hits.iter()
                        .filter_map(|h| h.get("_source").cloned())
                        .collect()
                })
                .unwrap_or_default();
            source.insert((*path).to_string(), Value::Array(subset));
        }
    }
}

/// Match highlighting for a [`Search`] (the `highlight` block). Name the fields
/// to highlight and tune the tags / fragments; pass it to
/// [`Search::highlight`].
#[derive(Debug, Clone, Default)]
pub struct Highlight {
    fields: Map<String, Value>,
    opts: Map<String, Value>,
}

impl Highlight {
    /// An empty highlight config — add fields with [`field`](Self::field).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Highlight `field` with the default settings.
    #[must_use]
    pub fn field(mut self, field: impl Into<String>) -> Self {
        self.fields.insert(field.into(), Value::Object(Map::new()));
        self
    }

    /// Highlight `field` with explicit per-field settings (e.g. a custom
    /// `fragment_size` / `matched_fields`).
    #[must_use]
    pub fn field_with(mut self, field: impl Into<String>, settings: Value) -> Self {
        self.fields.insert(field.into(), settings);
        self
    }

    /// Tags wrapping each highlighted snippet's start.
    #[must_use]
    pub fn pre_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.opts.insert(
            "pre_tags".to_string(),
            Value::Array(tags.into_iter().map(|t| Value::String(t.into())).collect()),
        );
        self
    }

    /// Tags wrapping each highlighted snippet's end.
    #[must_use]
    pub fn post_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.opts.insert(
            "post_tags".to_string(),
            Value::Array(tags.into_iter().map(|t| Value::String(t.into())).collect()),
        );
        self
    }

    /// Character length of each highlighted fragment.
    #[must_use]
    pub fn fragment_size(mut self, fragment_size: u32) -> Self {
        self.opts
            .insert("fragment_size".to_string(), Value::from(fragment_size));
        self
    }

    /// Maximum number of fragments returned per field.
    #[must_use]
    pub fn number_of_fragments(mut self, number_of_fragments: u32) -> Self {
        self.opts.insert(
            "number_of_fragments".to_string(),
            Value::from(number_of_fragments),
        );
        self
    }

    /// Only highlight fields that the query matched (default `true`).
    #[must_use]
    pub fn require_field_match(mut self, require: bool) -> Self {
        self.opts
            .insert("require_field_match".to_string(), Value::Bool(require));
        self
    }

    fn to_value(&self) -> Value {
        let mut body = self.opts.clone();
        body.insert("fields".to_string(), Value::Object(self.fields.clone()));
        Value::Object(body)
    }
}

/// A page of search results.
#[derive(Debug)]
pub struct SearchResponse<T> {
    /// Total matches across the whole index, not the page size.
    pub total: u64,
    /// The top score in this page, if scored.
    pub max_score: Option<f32>,
    /// The hits in this page.
    pub hits: Vec<Hit<T>>,
    /// How long OpenSearch reported the query took.
    pub took: Duration,
    /// `true` when OpenSearch hit its time budget and **returned partial
    /// results** — the hits are whatever completed in time, not the full match
    /// set. The HTTP status is still 200.
    pub timed_out: bool,
    /// Per-shard execution tally. A non-zero [`ShardStats::failed`] means some
    /// shards errored and their matches are **missing from `hits`** — again
    /// with a 200 status.
    pub shards: ShardStats,
    /// The cursor that resumes right after this page, from a cursor search
    /// ([`Search::cursor`]). `None` on the last page, and always `None` for
    /// offset paging and [`Client::msearch`](crate::Client::msearch).
    pub next: Option<PageCursor>,
}

impl<T> SearchResponse<T> {
    /// `true` when this page is **incomplete** — it timed out or some shards
    /// failed — so `hits`/`total` under-report the real match set. A healthy
    /// full response is `false`.
    #[must_use]
    pub fn is_partial(&self) -> bool {
        self.timed_out || self.shards.failed > 0
    }
}

/// Per-shard execution tally from a `_search`/`_count` response's `_shards`.
///
/// When `failed` is non-zero the result is **partial**: matches on the failed
/// shards are silently absent. OpenSearch still answers 200.
#[derive(Debug, Clone, Copy, Default)]
pub struct ShardStats {
    /// Shards the query was sent to.
    pub total: u64,
    /// Shards that answered successfully.
    pub successful: u64,
    /// Shards skipped (e.g. by the can-match pre-filter).
    pub skipped: u64,
    /// Shards that errored — their matches are missing from the result.
    pub failed: u64,
}

impl<T> SearchResponse<T>
where
    T: DeserializeOwned,
{
    /// Decode an OpenSearch `_search` response body into a typed page.
    pub fn from_value(value: Value) -> Result<Self> {
        let raw: RawResponse<T> = serde_json::from_value(value)?;
        let hits = raw
            .hits
            .hits
            .into_iter()
            .map(|hit| Hit {
                id: hit.id,
                score: hit.score.unwrap_or(0.0),
                sort: hit.sort,
                source: hit.source,
            })
            .collect();
        Ok(Self {
            total: raw.hits.total.value,
            max_score: raw.hits.max_score,
            hits,
            took: Duration::from_millis(raw.took),
            timed_out: raw.timed_out,
            shards: raw.shards.into(),
            next: None,
        })
    }
}

/// One search hit: the typed document plus its envelope metadata.
#[derive(Debug)]
pub struct Hit<T> {
    /// The document id (root primary key, stringified by OpenSearch).
    pub id: String,
    /// The relevance score (`0.0` when the query didn't score).
    pub score: f32,
    /// The hit's sort values, in sort-key order — what `search_after` resumes
    /// from. Empty when the search had no sort.
    pub sort: Vec<Value>,
    /// The fully-typed document.
    pub source: T,
}

#[derive(Deserialize)]
struct RawResponse<T> {
    #[serde(default)]
    took: u64,
    #[serde(default)]
    timed_out: bool,
    #[serde(rename = "_shards", default)]
    shards: RawShards,
    hits: RawHits<T>,
}

/// The `_shards` block of a `_search`/`_count` response.
#[derive(Deserialize, Default)]
pub(crate) struct RawShards {
    #[serde(default)]
    total: u64,
    #[serde(default)]
    successful: u64,
    #[serde(default)]
    skipped: u64,
    #[serde(default)]
    failed: u64,
}

impl From<RawShards> for ShardStats {
    fn from(raw: RawShards) -> Self {
        Self {
            total: raw.total,
            successful: raw.successful,
            skipped: raw.skipped,
            failed: raw.failed,
        }
    }
}

#[derive(Deserialize)]
struct RawHits<T> {
    total: RawTotal,
    #[serde(default)]
    max_score: Option<f32>,
    hits: Vec<RawHit<T>>,
}

#[derive(Deserialize)]
struct RawTotal {
    value: u64,
}

/// The `_count` response envelope (`{ "count": N, "_shards": … }`) — shared
/// with the combined-search [`count`](crate::MultiSearch::count).
#[derive(Deserialize)]
pub(crate) struct RawCount {
    pub(crate) count: u64,
}

/// A `_search` response read for its hit ids only (`_source: false`, so hits
/// carry no source to decode).
#[derive(Deserialize)]
struct RawIdsResponse {
    hits: RawIdsHits,
}

#[derive(Deserialize)]
struct RawIdsHits {
    hits: Vec<RawIdHit>,
}

#[derive(Deserialize)]
struct RawIdHit {
    #[serde(rename = "_id")]
    id: String,
}

#[derive(Deserialize)]
struct RawHit<T> {
    #[serde(rename = "_id")]
    id: String,
    #[serde(rename = "_score", default)]
    score: Option<f32>,
    #[serde(default)]
    sort: Vec<Value>,
    #[serde(rename = "_source")]
    source: T,
}
