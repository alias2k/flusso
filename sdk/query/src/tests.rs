//! Crate tests: the JSON the builder emits, and response decoding. These run as
//! part of the lib (not as separate integration crates) so the lib's own
//! dependencies count as used.
//!
//! The `User`/`Order` handles here are written by hand — exactly the surface the
//! future `#[derive(FlussoDocument)]` will generate, so they double as a worked
//! example of the endgame API from the querying guide.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::query::Root;
use crate::{
    AsQuery, BoostMode, Client, Date, DateMap, Distance, FlussoMultiDocument, FlussoRoot,
    FlussoScope, Fuzziness, Geo, GeoPoint, Keyword, KeywordMap, MsearchBundle, MultiMatchType,
    Nested, NestedScoreMode, NoSubfields, Number, NumberMap, Operator, OrderBy, Query, Search,
    SearchResponse, Segment, SegmentKind, Sort, SortBuilder, SortOrder, Sortable, Text, TextMap,
    multi_match,
};

type Result = std::result::Result<(), Box<dyn std::error::Error>>;

struct User;

impl User {
    fn email() -> Keyword {
        Keyword::at("email")
    }
    fn full_name() -> Text {
        Text::at("fullName")
    }
    fn order_count() -> Number<crate::kind::Long> {
        Number::at("orderCount")
    }
    fn orders() -> Nested<Root, Order> {
        Nested::at("orders")
    }
    fn query() -> Search<User> {
        Search::new("users", "xxxxxx")
    }
}

/// A nested scope: `orders.*` handles are `Query<Order>` and must be lifted.
struct Order;

impl Order {
    fn status() -> Keyword<Order> {
        Keyword::at("orders.status")
    }
    fn placed_at() -> Date<Order> {
        Date::at("orders.placedAt")
    }
}

impl FlussoScope for Order {
    const PATH: &'static [Segment] = &[Segment {
        name: "orders",
        kind: SegmentKind::Nested,
    }];
}

/// A doubly-nested scope: `orders` (nested) → `shipping` (object) → `packages`
/// (nested). Its fields sort through the recursive `nested` chain.
struct Package;

impl Package {
    fn weight() -> Number<crate::kind::Double, Package> {
        Number::at("orders.shipping.packages.weight")
    }
}

impl FlussoScope for Package {
    const PATH: &'static [Segment] = &[
        Segment {
            name: "orders",
            kind: SegmentKind::Nested,
        },
        Segment {
            name: "shipping",
            kind: SegmentKind::Object,
        },
        Segment {
            name: "packages",
            kind: SegmentKind::Nested,
        },
    ];
}

#[test]
fn filter_nested_wraps_with_inner_hits() -> Result {
    let body = User::query()
        .filter(User::order_count().gte(1))
        .filter_nested(
            User::orders()
                .matching(Order::status().eq("delivered"))
                .sort(Order::placed_at().desc())
                .size(5),
        )
        .body();

    let expected = json!({
        "query": { "bool": {
            "must": [ { "bool": { "filter": [ { "range": { "orderCount": { "gte": 1 } } } ] } } ],
            "should": [ { "nested": {
                "path": "orders",
                "query": { "term": { "orders.status": "delivered" } },
                "inner_hits": {
                    "name": "orders",
                    "size": 5,
                    "sort": [ { "orders.placedAt": { "order": "desc" } } ]
                }
            } } ]
        } }
    });
    assert_eq!(body, expected);
    Ok(())
}

#[test]
fn merge_inner_hits_replaces_the_source_array() {
    let mut response = json!({
        "took": 2,
        "hits": { "total": { "value": 1 }, "hits": [ {
            "_id": "1", "_score": 1.0,
            "_source": { "id": 1, "orders": [ { "status": "x" }, { "status": "y" } ] },
            "inner_hits": { "orders": { "hits": { "hits": [
                { "_source": { "status": "delivered" } }
            ] } } }
        } ] }
    });

    crate::search::merge_inner_hits(&mut response, &["orders"]);

    let orders = response
        .pointer("/hits/hits/0/_source/orders")
        .cloned()
        .unwrap_or_default();
    assert_eq!(orders, json!([ { "status": "delivered" } ]));
}

#[test]
fn builds_the_full_search_body() -> Result {
    let body = User::query()
        .filter(User::email().eq("ada@example.com"))
        .filter(User::order_count().gte(5))
        .query(User::full_name().matches("ada lovelace"))
        .filter(User::orders().any(Order::status().eq("delivered")))
        .sort(User::order_count().desc())
        .from(0)
        .size(20)
        .body();

    let expected = json!({
        "query": {
            "bool": {
                "must": [
                    { "match": { "fullName": "ada lovelace" } }
                ],
                "filter": [
                    { "term": { "email": "ada@example.com" } },
                    { "range": { "orderCount": { "gte": 5 } } },
                    { "nested": {
                        "path": "orders",
                        "query": { "term": { "orders.status": "delivered" } }
                    } }
                ]
            }
        },
        "sort": [ { "orderCount": { "order": "desc" } } ],
        "from": 0,
        "size": 20
    });

    assert_eq!(body, expected);
    Ok(())
}

#[test]
fn count_body_keeps_the_query_and_drops_the_rest() -> Result {
    let body = User::query()
        .filter(User::email().eq("ada@example.com"))
        .filter_nested(User::orders().matching(Order::status().eq("delivered")))
        .sort(User::order_count().desc())
        .from(10)
        .size(20)
        .count_body();

    // Only the matching clauses survive: no sort/from/size (which `_count`
    // rejects), and no inner-hits projection (which never affects matching).
    let expected = json!({
        "query": { "bool": { "filter": [
            { "term": { "email": "ada@example.com" } }
        ] } }
    });
    assert_eq!(body, expected);
    Ok(())
}

#[test]
fn ids_body_keeps_paging_and_disables_source() -> Result {
    let body = User::query()
        .filter(User::email().eq("ada@example.com"))
        .filter_nested(User::orders().matching(Order::status().eq("delivered")))
        .sort(User::order_count().desc())
        .from(10)
        .size(20)
        .ids_body();

    // Sort and pagination shape the id page, `_source` is off, and the
    // inner-hits projection is dropped (no source to shape).
    let expected = json!({
        "query": { "bool": { "filter": [
            { "term": { "email": "ada@example.com" } }
        ] } },
        "sort": [ { "orderCount": { "order": "desc" } } ],
        "from": 10,
        "size": 20,
        "_source": false
    });
    assert_eq!(body, expected);
    Ok(())
}

#[test]
fn empty_count_body_matches_all() -> Result {
    let body = Search::<User>::new("users", "xxxxxx").count_body();
    assert_eq!(body, json!({ "query": { "match_all": {} } }));
    Ok(())
}

#[test]
fn empty_search_matches_all() -> Result {
    let body = Search::<User>::new("users", "xxxxxx").body();
    assert_eq!(body, json!({ "query": { "match_all": {} } }));
    Ok(())
}

#[test]
fn combinators_build_bool_clauses() {
    let and = Keyword::<Root>::at("a")
        .eq("x")
        .and(Keyword::<Root>::at("b").eq("y"));
    assert_eq!(
        and.to_value(),
        json!({ "bool": { "must": [
            { "term": { "a": "x" } },
            { "term": { "b": "y" } }
        ] } })
    );

    let chained = Keyword::<Root>::at("a")
        .eq("x")
        .and(Keyword::<Root>::at("b").eq("y"))
        .and(Keyword::<Root>::at("c").eq("z"));
    assert_eq!(
        chained.to_value(),
        json!({ "bool": { "must": [
            { "term": { "a": "x" } },
            { "term": { "b": "y" } },
            { "term": { "c": "z" } }
        ] } })
    );

    let or = Keyword::<Root>::at("a")
        .eq("x")
        .or(Keyword::<Root>::at("b").eq("y"));
    assert_eq!(
        or.to_value(),
        json!({ "bool": { "should": [
            { "term": { "a": "x" } },
            { "term": { "b": "y" } }
        ] } })
    );

    let negated = Keyword::<Root>::at("a").eq("x").not();
    assert_eq!(
        negated.to_value(),
        json!({ "bool": { "must_not": [ { "term": { "a": "x" } } ] } })
    );
}

#[test]
fn operators_render_expected_clauses() {
    assert_eq!(
        Keyword::<Root>::at("status")
            .any_of(["paid", "shipped"])
            .to_value(),
        json!({ "terms": { "status": ["paid", "shipped"] } })
    );

    assert_eq!(
        Keyword::<Root>::at("email").prefix("test-").to_value(),
        json!({ "prefix": { "email": "test-" } })
    );

    assert_eq!(
        Number::<crate::kind::Long, Root>::at("n")
            .between(1, 10)
            .to_value(),
        json!({ "range": { "n": { "gte": 1, "lte": 10 } } })
    );

    assert_eq!(
        Text::<Root>::at("bio").exists().to_value(),
        json!({ "exists": { "field": "bio" } })
    );

    // `all` is "no element fails the predicate".
    let all = User::orders().all(Order::status().eq("paid"));
    assert_eq!(
        all.to_value(),
        json!({ "bool": { "must_not": [
            { "nested": {
                "path": "orders",
                "query": { "bool": { "must_not": [
                    { "term": { "orders.status": "paid" } }
                ] } }
            } }
        ] } })
    );
}

#[test]
fn extended_term_and_text_operators() {
    assert_eq!(
        Keyword::<Root>::at("sku").wildcard("C-?23*").to_value(),
        json!({ "wildcard": { "sku": "C-?23*" } })
    );

    assert_eq!(
        Keyword::<Root>::at("sku").regexp("c-[0-9]+").to_value(),
        json!({ "regexp": { "sku": "c-[0-9]+" } })
    );

    assert_eq!(
        Keyword::<Root>::at("city").fuzzy("bostn").to_value(),
        json!({ "fuzzy": { "city": "bostn" } })
    );

    assert_eq!(
        Text::<Root>::at("bio")
            .match_phrase_prefix("software eng")
            .to_value(),
        json!({ "match_phrase_prefix": { "bio": "software eng" } })
    );

    assert_eq!(
        Text::<Root>::at("bio").matches_fuzzy("enginer").to_value(),
        json!({ "match": { "bio": { "query": "enginer", "fuzziness": "AUTO" } } })
    );
}

#[test]
fn builders_render_shorthand_without_options() {
    // With no options a leaf builder still emits the DSL shorthand.
    assert_eq!(
        Keyword::<Root>::at("status").eq("paid").to_value(),
        json!({ "term": { "status": "paid" } })
    );
    assert_eq!(
        Number::<crate::kind::Long, Root>::at("n").gte(5).to_value(),
        json!({ "range": { "n": { "gte": 5 } } })
    );
}

#[test]
fn universal_boost_and_name_expand_the_clause() {
    assert_eq!(
        Keyword::<Root>::at("status")
            .eq("paid")
            .boost(2.0)
            .name("paid_clause")
            .to_value(),
        json!({ "term": { "status": {
            "value": "paid", "boost": 2.0, "_name": "paid_clause"
        } } })
    );

    // `terms` carries boost beside the field, not inside it.
    assert_eq!(
        Keyword::<Root>::at("status")
            .any_of(["paid", "shipped"])
            .boost(1.5)
            .to_value(),
        json!({ "terms": { "status": ["paid", "shipped"], "boost": 1.5 } })
    );

    // `range` merges options into the bounds object.
    assert_eq!(
        Number::<crate::kind::Long, Root>::at("n")
            .gte(5)
            .boost(2.0)
            .to_value(),
        json!({ "range": { "n": { "gte": 5, "boost": 2.0 } } })
    );
}

#[test]
fn string_query_options_render() {
    assert_eq!(
        Keyword::<Root>::at("code")
            .wildcard("*acme*")
            .case_insensitive()
            .boost(3.0)
            .to_value(),
        json!({ "wildcard": { "code": {
            "value": "*acme*", "case_insensitive": true, "boost": 3.0
        } } })
    );

    assert_eq!(
        Keyword::<Root>::at("city")
            .fuzzy("bostn")
            .fuzziness(Fuzziness::Auto)
            .prefix_length(1)
            .to_value(),
        json!({ "fuzzy": { "city": {
            "value": "bostn", "fuzziness": "AUTO", "prefix_length": 1
        } } })
    );

    assert_eq!(
        Text::<Root>::at("bio")
            .matches("ada")
            .fuzziness(Fuzziness::Auto)
            .operator(Operator::And)
            .to_value(),
        json!({ "match": { "bio": {
            "query": "ada", "fuzziness": "AUTO", "operator": "AND"
        } } })
    );

    assert_eq!(
        Text::<Root>::at("title")
            .match_phrase("ada lovelace")
            .slop(2)
            .to_value(),
        json!({ "match_phrase": { "title": { "query": "ada lovelace", "slop": 2 } } })
    );
}

#[test]
fn multi_match_carries_field_weights_and_options() {
    let query = multi_match(
        "acme",
        [
            Text::<Root>::at("name").boosted(3.0),
            Text::<Root>::at("code"),
        ],
    )
    .match_type(MultiMatchType::BestFields)
    .tie_breaker(0.5)
    .minimum_should_match(crate::MinimumShouldMatch::percent(75));
    assert_eq!(
        query.to_value(),
        json!({ "multi_match": {
            "query": "acme",
            "fields": ["name^3", "code"],
            "type": "best_fields",
            "tie_breaker": 0.5,
            "minimum_should_match": "75%"
        } })
    );
}

#[test]
fn nested_query_options_render() {
    let q = User::orders()
        .any(Order::status().eq("delivered"))
        .score_mode(NestedScoreMode::Max)
        .ignore_unmapped(true);
    assert_eq!(
        q.to_value(),
        json!({ "nested": {
            "path": "orders",
            "query": { "term": { "orders.status": "delivered" } },
            "score_mode": "max",
            "ignore_unmapped": true
        } })
    );
}

#[test]
fn geo_distance_options_render() {
    let here = GeoPoint::new(52.37, 4.90);
    assert_eq!(
        Geo::<Root>::at("location")
            .within(Distance::km(10.0), here)
            .distance_type(crate::DistanceType::Plane)
            .to_value(),
        json!({ "geo_distance": {
            "distance": "10km",
            "location": { "lat": 52.37, "lon": 4.90 },
            "distance_type": "plane"
        } })
    );
}

#[test]
fn sort_builder_options_render() {
    assert_eq!(
        crate::Sort::score().to_value(),
        json!({ "_score": { "order": "desc" } })
    );

    let body = Search::<User>::new("users", "xxxxxx")
        .sort(
            User::order_count()
                .desc()
                .missing_first()
                .mode(crate::SortMode::Max),
        )
        .body();
    assert_eq!(
        body.pointer("/sort/0").cloned().unwrap_or_default(),
        json!({ "orderCount": { "order": "desc", "missing": "_first", "mode": "max" } })
    );
}

#[test]
fn sort_and_geo_typed_options_render() {
    use crate::{NumericType, ScriptSortType, ValidationMethod};

    // Sort numeric_type coercion token.
    let body = Search::<User>::new("users", "xxxxxx")
        .sort(User::order_count().asc().numeric_type(NumericType::Long))
        .body();
    assert_eq!(
        body.pointer("/sort/0").cloned().unwrap_or_default(),
        json!({ "orderCount": { "order": "asc", "numeric_type": "long" } })
    );

    // Script sort emits its typed value kind.
    assert_eq!(
        crate::Sort::script(ScriptSortType::Number, "doc['n'].value", SortOrder::Desc).to_value(),
        json!({ "_script": {
            "type": "number",
            "script": { "source": "doc['n'].value" },
            "order": "desc"
        } })
    );

    // Geo validation_method uppercase token.
    assert_eq!(
        Geo::<Root>::at("location")
            .within(Distance::km(5.0), GeoPoint::new(0.0, 0.0))
            .validation_method(ValidationMethod::IgnoreMalformed)
            .to_value(),
        json!({ "geo_distance": {
            "distance": "5km",
            "location": { "lat": 0.0, "lon": 0.0 },
            "validation_method": "IGNORE_MALFORMED"
        } })
    );
}

#[test]
fn sort_sugar_covers_text_bool_geo() {
    // Text sorts via the case-insensitive subfield automatically.
    assert_eq!(
        Text::<Root>::at("title").asc().to_value(),
        json!({ "title.keyword_lowercase": { "order": "asc" } })
    );

    // Bool sorts directly.
    assert_eq!(
        crate::Bool::<Root>::at("active").desc().to_value(),
        json!({ "active": { "order": "desc" } })
    );

    // Geo distance-from: ascending (nearest first) by default; `.desc()` flips.
    let here = GeoPoint::new(52.37, 4.90);
    assert_eq!(
        Geo::<Root>::at("location").distance_from(here).to_value(),
        json!({ "_geo_distance": { "location": { "lat": 52.37, "lon": 4.90 }, "order": "asc" } })
    );
    assert_eq!(
        Geo::<Root>::at("location")
            .distance_from(here)
            .desc()
            .to_value(),
        json!({ "_geo_distance": { "location": { "lat": 52.37, "lon": 4.90 }, "order": "desc" } })
    );
}

#[test]
fn builder_or_composes_into_a_should_bool() {
    // `.or()` on a builder lifts both sides into a should-bool.
    let q = Text::<Root>::at("name")
        .matches("acme")
        .boost(2.0)
        .or(Keyword::<Root>::at("code")
            .wildcard("*acme*")
            .case_insensitive());
    assert_eq!(
        q.to_value(),
        json!({ "bool": { "should": [
            { "match": { "name": { "query": "acme", "boost": 2.0 } } },
            { "wildcard": { "code": { "value": "*acme*", "case_insensitive": true } } }
        ] } })
    );
}

#[test]
fn min_should_match_makes_a_should_group_constraining() -> Result {
    let body = User::query()
        .filter(User::email().eq("ada@example.com"))
        .should(User::full_name().matches("ada"))
        .should(User::full_name().matches("lovelace"))
        .min_should_match(1)
        .body();
    assert_eq!(
        body.pointer("/query/bool/minimum_should_match")
            .cloned()
            .unwrap_or_default(),
        json!(1)
    );
    Ok(())
}

#[test]
fn query_min_should_match_and_boost_on_a_should_group() {
    let q = Keyword::<Root>::at("a")
        .eq("x")
        .or(Keyword::<Root>::at("b").eq("y"))
        .min_should_match(1)
        .boost(2.0);
    assert_eq!(
        q.to_value(),
        json!({ "bool": {
            "should": [ { "term": { "a": "x" } }, { "term": { "b": "y" } } ],
            "minimum_should_match": 1,
            "boost": 2.0
        } })
    );
}

#[test]
fn compound_queries_render() {
    assert_eq!(
        crate::constant_score(Keyword::<Root>::at("status").eq("paid"))
            .boost(1.5)
            .to_value(),
        json!({ "constant_score": {
            "filter": { "term": { "status": "paid" } },
            "boost": 1.5
        } })
    );

    assert_eq!(
        crate::dis_max([
            Text::<Root>::at("title").matches("ada"),
            Text::<Root>::at("body").matches("ada"),
        ])
        .tie_breaker(0.5)
        .to_value(),
        json!({ "dis_max": {
            "queries": [
                { "match": { "title": "ada" } },
                { "match": { "body": "ada" } }
            ],
            "tie_breaker": 0.5
        } })
    );

    assert_eq!(
        crate::boosting(
            Text::<Root>::at("title").matches("ada"),
            Keyword::<Root>::at("status").eq("archived"),
            0.5,
        )
        .to_value(),
        json!({ "boosting": {
            "positive": { "match": { "title": "ada" } },
            "negative": { "term": { "status": "archived" } },
            "negative_boost": 0.5
        } })
    );

    assert_eq!(
        crate::function_score(Text::<Root>::at("title").matches("ada"))
            .weight_when(2.0, Keyword::<Root>::at("status").eq("featured"))
            .boost_mode(BoostMode::Sum)
            .to_value(),
        json!({ "function_score": {
            "query": { "match": { "title": "ada" } },
            "functions": [ { "weight": 2.0, "filter": { "term": { "status": "featured" } } } ],
            "boost_mode": "sum"
        } })
    );
}

#[test]
fn ids_and_fulltext_queries_render() {
    assert_eq!(
        crate::ids::<Root>(["1", "2", "3"]).to_value(),
        json!({ "ids": { "values": ["1", "2", "3"] } })
    );

    assert_eq!(
        crate::query_string::<Root>("ada AND lovelace")
            .default_field("bio")
            .default_operator(Operator::And)
            .to_value(),
        json!({ "query_string": {
            "query": "ada AND lovelace",
            "default_field": "bio",
            "default_operator": "AND"
        } })
    );

    assert_eq!(
        crate::simple_query_string::<Root>("ada +lovelace")
            .fields([
                Text::<Root>::at("bio").boosted(2.0),
                Text::<Root>::at("name")
            ])
            .to_value(),
        json!({ "simple_query_string": {
            "query": "ada +lovelace",
            "fields": ["bio^2", "name"]
        } })
    );

    assert_eq!(
        crate::combined_fields("ada", [Text::<Root>::at("title"), Text::<Root>::at("body")])
            .operator(Operator::And)
            .to_value(),
        json!({ "combined_fields": {
            "query": "ada",
            "fields": ["title", "body"],
            "operator": "AND"
        } })
    );
}

#[test]
fn relevance_queries_render() {
    assert_eq!(
        crate::script_score(
            Text::<Root>::at("title").matches("ada"),
            "doc['boost'].value"
        )
        .to_value(),
        json!({ "script_score": {
            "query": { "match": { "title": "ada" } },
            "script": { "source": "doc['boost'].value" }
        } })
    );

    assert_eq!(
        crate::distance_feature::<Root>("createdAt", "now", "7d")
            .boost(2.0)
            .to_value(),
        json!({ "distance_feature": {
            "field": "createdAt",
            "origin": "now",
            "pivot": "7d",
            "boost": 2.0
        } })
    );

    assert_eq!(
        crate::rank_feature::<Root>("pagerank")
            .saturation(8.0)
            .to_value(),
        json!({ "rank_feature": { "field": "pagerank", "saturation": { "pivot": 8.0 } } })
    );
}

#[test]
fn search_level_features_render() -> Result {
    let body = User::query()
        .query(User::full_name().matches("ada"))
        .min_score(1.5)
        .track_total_hits(true)
        .track_scores(true)
        .collapse("email")
        .search_after([json!("ada"), json!(42)])
        .post_filter(User::email().eq("ada@example.com"))
        .highlight(
            crate::Highlight::new()
                .field("fullName")
                .pre_tags(["<em>"])
                .post_tags(["</em>"]),
        )
        .body();

    assert_eq!(
        body.pointer("/min_score").cloned().unwrap_or_default(),
        json!(1.5)
    );
    assert_eq!(
        body.pointer("/track_total_hits")
            .cloned()
            .unwrap_or_default(),
        json!(true)
    );
    assert_eq!(
        body.pointer("/collapse").cloned().unwrap_or_default(),
        json!({ "field": "email" })
    );
    assert_eq!(
        body.pointer("/search_after").cloned().unwrap_or_default(),
        json!(["ada", 42])
    );
    assert_eq!(
        body.pointer("/post_filter").cloned().unwrap_or_default(),
        json!({ "term": { "email": "ada@example.com" } })
    );
    assert_eq!(
        body.pointer("/highlight").cloned().unwrap_or_default(),
        json!({ "fields": { "fullName": {} }, "pre_tags": ["<em>"], "post_tags": ["</em>"] })
    );
    Ok(())
}

#[test]
fn ids_body_includes_search_level_but_not_highlight() -> Result {
    let body = User::query()
        .min_score(2.0)
        .highlight(crate::Highlight::new().field("fullName"))
        .ids_body();
    assert_eq!(
        body.pointer("/min_score").cloned().unwrap_or_default(),
        json!(2.0)
    );
    assert!(body.pointer("/highlight").is_none());
    Ok(())
}

#[cfg(feature = "uuid")]
#[test]
fn uuid_is_a_keyword_value() {
    let id = crate::uuid::Uuid::nil();
    assert_eq!(
        Keyword::<Root>::at("ownerId").eq(id).to_value(),
        json!({ "term": { "ownerId": "00000000-0000-0000-0000-000000000000" } })
    );
    // `any_of` over uuids works too.
    assert_eq!(
        Keyword::<Root>::at("ownerId").any_of([id]).to_value(),
        json!({ "terms": { "ownerId": ["00000000-0000-0000-0000-000000000000"] } })
    );
}

#[test]
fn subfield_accessors_target_the_right_subfield() {
    // Exact / wildcard go to the `.keyword` subfield of a text field.
    assert_eq!(
        User::full_name().keyword().eq("Ada Lovelace").to_value(),
        json!({ "term": { "fullName.keyword": "Ada Lovelace" } })
    );
    assert_eq!(
        User::full_name()
            .keyword()
            .wildcard("*lovelace*")
            .case_insensitive()
            .to_value(),
        json!({ "wildcard": { "fullName.keyword": {
            "value": "*lovelace*", "case_insensitive": true
        } } })
    );

    // Case-insensitive sort goes to `.keyword_lowercase`.
    assert_eq!(
        User::full_name().keyword_lowercase().asc().to_value(),
        json!({ "fullName.keyword_lowercase": { "order": "asc" } })
    );

    // A keyword field's `.text` subfield is full-text searchable.
    assert_eq!(
        User::email().text().matches("ada").to_value(),
        json!({ "match": { "email.text": "ada" } })
    );
}

#[test]
fn date_accepts_bare_strings() {
    assert_eq!(
        Date::<Root>::at("created_at").gte("2024-01-01").to_value(),
        json!({ "range": { "created_at": { "gte": "2024-01-01" } } })
    );
}

#[cfg(feature = "chrono")]
#[test]
fn date_accepts_typed_chrono_values() {
    use crate::chrono::{NaiveDate, NaiveDateTime};

    let day = NaiveDate::from_ymd_opt(2024, 1, 1).expect("valid date");
    assert_eq!(
        Date::<Root>::at("created_at").gte(day).to_value(),
        json!({ "range": { "created_at": { "gte": "2024-01-01" } } })
    );

    let stamp = day.and_hms_opt(9, 30, 0).expect("valid time");
    let _: NaiveDateTime = stamp;
    assert_eq!(
        Date::<Root>::at("created_at")
            .between(day, stamp)
            .to_value(),
        json!({ "range": { "created_at": {
            "gte": "2024-01-01", "lte": "2024-01-01T09:30:00"
        } } })
    );
}

#[test]
fn enum_params_render_their_tokens() {
    use crate::{MinimumShouldMatch, RangeRelation, ZeroTermsQuery};

    // minimum_should_match: a bare count is a number; raw passes through verbatim.
    assert_eq!(
        Text::<Root>::at("bio")
            .matches("a b c")
            .minimum_should_match(2)
            .to_value(),
        json!({ "match": { "bio": { "query": "a b c", "minimum_should_match": 2 } } })
    );
    assert_eq!(
        Text::<Root>::at("bio")
            .matches("a b c")
            .minimum_should_match(MinimumShouldMatch::raw("3<90%"))
            .to_value(),
        json!({ "match": { "bio": { "query": "a b c", "minimum_should_match": "3<90%" } } })
    );

    // Fuzziness: a fixed edit count renders as a number; bounded AUTO as a string.
    assert_eq!(
        Keyword::<Root>::at("city")
            .fuzzy("bostn")
            .fuzziness(Fuzziness::Edits(2))
            .to_value(),
        json!({ "fuzzy": { "city": { "value": "bostn", "fuzziness": 2 } } })
    );
    assert_eq!(
        Text::<Root>::at("bio")
            .matches("ada")
            .fuzziness(Fuzziness::AutoBounds(3, 6))
            .to_value(),
        json!({ "match": { "bio": { "query": "ada", "fuzziness": "AUTO:3:6" } } })
    );

    // zero_terms_query.
    assert_eq!(
        Text::<Root>::at("bio")
            .matches("the")
            .zero_terms_query(ZeroTermsQuery::All)
            .to_value(),
        json!({ "match": { "bio": { "query": "the", "zero_terms_query": "all" } } })
    );

    // range relation (uppercase tokens).
    assert_eq!(
        Number::<crate::kind::Long, Root>::at("n")
            .between(1, 10)
            .relation(RangeRelation::Within)
            .to_value(),
        json!({ "range": { "n": { "relation": "WITHIN", "gte": 1, "lte": 10 } } })
    );

    // nested score_mode keeps `none` (filter-only).
    assert_eq!(
        User::orders()
            .any(Order::status().eq("delivered"))
            .score_mode(NestedScoreMode::None)
            .to_value(),
        json!({ "nested": {
            "path": "orders",
            "query": { "term": { "orders.status": "delivered" } },
            "score_mode": "none"
        } })
    );
}

#[test]
fn any_of_covers_every_handle() {
    // Number.
    assert_eq!(
        Number::<crate::kind::Long, Root>::at("n")
            .any_of([1, 2, 3])
            .to_value(),
        json!({ "terms": { "n": [1, 2, 3] } })
    );

    // Date.
    assert_eq!(
        Date::<Root>::at("created_at")
            .any_of(["2024-01-01", "2024-02-01"])
            .to_value(),
        json!({ "terms": { "created_at": ["2024-01-01", "2024-02-01"] } })
    );

    // Text routes through the exact `.keyword` subfield.
    assert_eq!(
        Text::<Root>::at("title")
            .any_of(["Rust", "OpenSearch"])
            .to_value(),
        json!({ "terms": { "title.keyword": ["Rust", "OpenSearch"] } })
    );
}

#[test]
fn multi_match_spans_text_fields() {
    let query = multi_match(
        "ada lovelace",
        [Text::<Root>::at("fullName"), Text::<Root>::at("bio")],
    );
    assert_eq!(
        query.to_value(),
        json!({ "multi_match": {
            "query": "ada lovelace",
            "fields": ["fullName", "bio"]
        } })
    );
}

#[test]
fn geo_queries_render_expected_clauses() {
    let here = GeoPoint::new(52.37, 4.90);

    assert_eq!(
        Geo::<Root>::at("location")
            .within(Distance::km(10.0), here)
            .to_value(),
        json!({ "geo_distance": {
            "distance": "10km",
            "location": { "lat": 52.37, "lon": 4.90 }
        } })
    );

    assert_eq!(
        Geo::<Root>::at("location")
            .within_box(GeoPoint::new(53.0, 4.0), GeoPoint::new(52.0, 5.0))
            .to_value(),
        json!({ "geo_bounding_box": { "location": {
            "top_left": { "lat": 53.0, "lon": 4.0 },
            "bottom_right": { "lat": 52.0, "lon": 5.0 }
        } } })
    );

    assert_eq!(
        Geo::<Root>::at("location")
            .within_polygon([
                GeoPoint::new(0.0, 0.0),
                GeoPoint::new(0.0, 1.0),
                GeoPoint::new(1.0, 1.0),
            ])
            .to_value(),
        json!({ "geo_polygon": { "location": { "points": [
            { "lat": 0.0, "lon": 0.0 },
            { "lat": 0.0, "lon": 1.0 },
            { "lat": 1.0, "lon": 1.0 }
        ] } } })
    );
}

#[test]
fn geo_distance_sort_in_search_body() -> Result {
    let body = Search::<User>::new("places", "xxxxxx")
        .sort(Geo::<Root>::at("location").distance_sort(
            GeoPoint::new(52.37, 4.90),
            SortOrder::Asc,
            crate::DistanceUnit::Kilometers,
        ))
        .body();

    let expected = json!({
        "query": { "match_all": {} },
        "sort": [ { "_geo_distance": {
            "location": { "lat": 52.37, "lon": 4.90 },
            "order": "asc",
            "unit": "km"
        } } ]
    });
    assert_eq!(body, expected);
    Ok(())
}

#[test]
fn optional_filters_apply_only_when_some() -> Result {
    let email: Option<&str> = Some("ada@example.com");
    let min_orders: Option<i64> = None;

    let body = User::query()
        .filter(email.map(|value| User::email().eq(value)))
        .filter(min_orders.map(|value| User::order_count().gte(value)))
        .body();

    // Only the present filter survives; the `None` one is skipped entirely.
    let expected = json!({
        "query": { "bool": { "filter": [
            { "term": { "email": "ada@example.com" } }
        ] } }
    });
    assert_eq!(body, expected);
    Ok(())
}

#[test]
fn absent_clause_is_identity_in_combinators() {
    let none: Option<Query> = None;
    let query = Keyword::at("a").eq("x").and(none);
    // `and(None)` leaves the original leaf untouched — no bool wrapper.
    assert_eq!(query.to_value(), json!({ "term": { "a": "x" } }));
}

#[derive(Debug, Deserialize)]
struct DecodedUser {
    email: String,
    #[serde(rename = "orderCount")]
    order_count: i64,
}

#[derive(Debug, Deserialize)]
struct DecodedOrder {
    status: String,
}

#[test]
fn msearch_ndjson_renders_one_header_and_body_per_slot() -> Result {
    // Handles are document-type-free, so the typed slot is `Search<Decoded…>`.
    let users = Search::<DecodedUser>::new("users", "xxxxxx")
        .filter(User::email().eq("ada@example.com"))
        .size(5);
    let orders = Search::<DecodedOrder>::new("orders", "yyyyyy");

    let ndjson = (&users, &orders).ndjson("")?;
    let lines: Vec<serde_json::Value> = ndjson
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;

    let expected = vec![
        json!({ "index": "users_xxxxxx" }),
        json!({
            "query": { "bool": { "filter": [ { "term": { "email": "ada@example.com" } } ] } },
            "size": 5
        }),
        json!({ "index": "orders_yyyyyy" }),
        json!({ "query": { "match_all": {} } }),
    ];
    assert_eq!(lines, expected);
    Ok(())
}

#[test]
fn msearch_ndjson_prepends_the_index_prefix_to_each_header() -> Result {
    let users = Search::<DecodedUser>::new("users", "xxxxxx");
    let orders = Search::<DecodedOrder>::new("orders", "yyyyyy");

    let ndjson = (&users, &orders).ndjson("dev_")?;
    let headers: Vec<serde_json::Value> = ndjson
        .lines()
        .step_by(2)
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;

    assert_eq!(
        headers,
        vec![
            json!({ "index": "dev_users_xxxxxx" }),
            json!({ "index": "dev_orders_yyyyyy" }),
        ]
    );
    Ok(())
}

#[test]
fn client_prefixes_single_and_comma_joined_paths() -> Result {
    let plain = Client::connect("http://localhost:9200")?;
    assert_eq!(plain.prefixed("users_xxxxxx"), "users_xxxxxx");
    assert_eq!(
        plain.prefixed("users_xxxxxx,orders_yyyyyy"),
        "users_xxxxxx,orders_yyyyyy"
    );

    let prefixed = Client::connect("http://localhost:9200")?.index_prefix("dev_");
    assert_eq!(prefixed.prefixed("users_xxxxxx"), "dev_users_xxxxxx");
    assert_eq!(
        prefixed.prefixed("users_xxxxxx,orders_yyyyyy"),
        "dev_users_xxxxxx,dev_orders_yyyyyy"
    );
    Ok(())
}

#[test]
fn multi_decode_strips_the_prefix_then_the_generation_suffix() -> Result {
    // A prefixed deployment returns prefixed, generation-suffixed `_index`
    // values (`dev_orders_yyyyyy_3`); decode strips the client prefix *and*
    // normalizes the generation suffix so dispatch matches physical_index().
    let response = json!({
        "took": 1,
        "hits": { "total": { "value": 1 }, "hits": [
            { "_index": "dev_orders_yyyyyy_3", "_id": "9", "_score": 2.0,
              "_source": { "status": "open" } }
        ] }
    });

    let page: SearchResponse<StoreItem> = crate::multi::decode_response(response, "dev_")?;
    let hit = page.hits.first().ok_or("expected a hit")?;
    match &hit.source {
        StoreItem::Order(order) => assert_eq!(order.status, "open"),
        StoreItem::User(_) => panic!("expected an order"),
    }
    Ok(())
}

#[test]
fn msearch_decodes_each_slot_with_its_own_type() -> Result {
    let users = Search::<DecodedUser>::new("users", "xxxxxx");
    let orders = Search::<DecodedOrder>::new("orders", "yyyyyy");

    let responses = vec![
        json!({ "took": 1, "hits": { "total": { "value": 7 }, "hits": [
            { "_id": "1", "_score": 1.0,
              "_source": { "email": "ada@example.com", "orderCount": 2 } }
        ] } }),
        json!({ "took": 2, "hits": { "total": { "value": 3 }, "hits": [
            { "_id": "9", "_score": 1.0, "_source": { "status": "open" } }
        ] } }),
    ];

    let (users_page, orders_page) = (&users, &orders).decode(responses)?;
    assert_eq!(users_page.total, 7);
    assert_eq!(
        users_page
            .hits
            .first()
            .ok_or("expected a user hit")?
            .source
            .email,
        "ada@example.com"
    );
    assert_eq!(orders_page.total, 3);
    assert_eq!(
        orders_page
            .hits
            .first()
            .ok_or("expected an order hit")?
            .source
            .status,
        "open"
    );
    Ok(())
}

impl FlussoScope for DecodedUser {
    const PATH: &'static [Segment] = &[];
}
impl FlussoRoot for DecodedUser {
    type Context = ();
    const INDEX: &'static str = "users";
    const SCHEMA_HASH: &'static str = "xxxxxx";
}

impl FlussoScope for DecodedOrder {
    const PATH: &'static [Segment] = &[];
}
impl FlussoRoot for DecodedOrder {
    type Context = ();
    const INDEX: &'static str = "orders";
    const SCHEMA_HASH: &'static str = "yyyyyy";
}

/// A hand-written union over the two decoded types — exactly what the
/// `FlussoMultiDocument` derive will generate.
#[derive(Debug)]
enum StoreItem {
    User(DecodedUser),
    Order(DecodedOrder),
}

impl FlussoMultiDocument for StoreItem {
    const TARGETS: &'static [(&'static str, &'static str)] = &[
        (DecodedUser::INDEX, DecodedUser::SCHEMA_HASH),
        (DecodedOrder::INDEX, DecodedOrder::SCHEMA_HASH),
    ];

    fn decode(physical_index: &str, source: serde_json::Value) -> crate::Result<Self> {
        if physical_index == DecodedUser::physical_index() {
            return Ok(Self::User(serde_json::from_value(source)?));
        }
        if physical_index == DecodedOrder::physical_index() {
            return Ok(Self::Order(serde_json::from_value(source)?));
        }
        Err(crate::Error::UnexpectedIndex {
            index: physical_index.to_owned(),
        })
    }
}

/// A document whose schema hash is purely numeric — the eight-hex `SCHEMA_HASH`
/// can be all digits, the edge the suffix normalization must not trip on.
#[derive(Debug, serde::Deserialize)]
struct NumericDoc {
    n: i64,
}
impl FlussoScope for NumericDoc {
    const PATH: &'static [Segment] = &[];
}
impl FlussoRoot for NumericDoc {
    type Context = ();
    const INDEX: &'static str = "numbers";
    const SCHEMA_HASH: &'static str = "12345678";
}

#[derive(Debug)]
enum NumericItem {
    Numbers(NumericDoc),
}

impl FlussoMultiDocument for NumericItem {
    const TARGETS: &'static [(&'static str, &'static str)] =
        &[(NumericDoc::INDEX, NumericDoc::SCHEMA_HASH)];

    fn decode(physical_index: &str, source: serde_json::Value) -> crate::Result<Self> {
        if physical_index == NumericDoc::physical_index() {
            return Ok(Self::Numbers(serde_json::from_value(source)?));
        }
        Err(crate::Error::UnexpectedIndex {
            index: physical_index.to_owned(),
        })
    }
}

#[test]
fn multi_search_addresses_every_target_index() {
    let search = StoreItem::query()
        .filter(User::email().eq("ada@example.com"))
        .size(20);

    assert_eq!(search.physical_path(), "users_xxxxxx,orders_yyyyyy");
    assert_eq!(
        search.body(),
        json!({
            "query": { "bool": { "filter": [
                { "term": { "email": "ada@example.com" } }
            ] } },
            "size": 20
        })
    );
    assert_eq!(
        search.count_body(),
        json!({ "query": { "bool": { "filter": [
            { "term": { "email": "ada@example.com" } }
        ] } } })
    );
}

#[test]
fn multi_decode_dispatches_hits_by_physical_index() -> Result {
    // A blended, interleaved page: order, user, order — ranked together. Each
    // `_index` is the concrete generation index behind the hash alias
    // (`orders_yyyyyy_1`), which is what a real cluster returns.
    let response = json!({
        "took": 4,
        "hits": {
            "total": { "value": 3 },
            "max_score": 2.0,
            "hits": [
                { "_index": "orders_yyyyyy_1", "_id": "9", "_score": 2.0,
                  "_source": { "status": "open" } },
                { "_index": "users_xxxxxx_1", "_id": "1", "_score": 1.5,
                  "_source": { "email": "ada@example.com", "orderCount": 2 } },
                { "_index": "orders_yyyyyy_1", "_id": "7", "_score": 1.0,
                  "_source": { "status": "shipped" } }
            ]
        }
    });

    let page: SearchResponse<StoreItem> = crate::multi::decode_response(response, "")?;
    assert_eq!(page.total, 3);
    assert_eq!(page.max_score, Some(2.0));

    let kinds: Vec<&str> = page
        .hits
        .iter()
        .map(|hit| match &hit.source {
            StoreItem::User(_) => "user",
            StoreItem::Order(_) => "order",
        })
        .collect();
    assert_eq!(kinds, ["order", "user", "order"]);

    let first = page.hits.first().ok_or("expected a hit")?;
    assert_eq!(first.id, "9");
    match &first.source {
        StoreItem::Order(order) => assert_eq!(order.status, "open"),
        StoreItem::User(_) => panic!("expected the top hit to be an order"),
    }

    let second = page.hits.get(1).ok_or("expected a second hit")?;
    match &second.source {
        StoreItem::User(user) => assert_eq!(user.email, "ada@example.com"),
        StoreItem::Order(_) => panic!("expected the second hit to be a user"),
    }
    Ok(())
}

#[test]
fn multi_decode_rejects_a_hit_from_an_unclaimed_index() {
    // A generation-suffixed index no variant claims still errors, reporting the
    // name as received (the normalization only collapses suffixes onto a *known*
    // target).
    let response = json!({
        "took": 1,
        "hits": { "total": { "value": 1 }, "hits": [
            { "_index": "ghosts_zzzzzz_4", "_id": "1", "_score": 1.0, "_source": {} }
        ] }
    });

    match crate::multi::decode_response::<StoreItem>(response, "") {
        Err(crate::Error::UnexpectedIndex { index }) => {
            assert_eq!(index, "ghosts_zzzzzz_4");
        }
        other => panic!("expected an unexpected-index error, got {other:?}"),
    }
}

#[test]
fn multi_decode_accepts_both_a_generation_and_a_legacy_index_for_a_target() -> Result {
    // A legacy un-suffixed `{logical}_{hash}` (a pre-generations index) and a
    // generation `{logical}_{hash}_{n}` both dispatch to the same variant.
    let response = json!({
        "took": 1,
        "hits": { "total": { "value": 2 }, "hits": [
            { "_index": "orders_yyyyyy", "_id": "1", "_score": 1.0,
              "_source": { "status": "legacy" } },
            { "_index": "orders_yyyyyy_7", "_id": "2", "_score": 1.0,
              "_source": { "status": "current" } }
        ] }
    });

    let page: SearchResponse<StoreItem> = crate::multi::decode_response(response, "")?;
    let statuses: Vec<&str> = page
        .hits
        .iter()
        .map(|hit| match &hit.source {
            StoreItem::Order(order) => order.status.as_str(),
            StoreItem::User(_) => "user",
        })
        .collect();
    assert_eq!(statuses, ["legacy", "current"]);
    Ok(())
}

#[test]
fn multi_decode_does_not_mistake_a_numeric_hash_for_a_generation() -> Result {
    // The eight-hex schema hash can be all digits. A legacy un-suffixed
    // `numbers_12345678` must dispatch to its target, not be read as generation
    // `8` of a `numbers_1234567` that doesn't exist — the dispatch is anchored on
    // the union's known `{logical}_{hash}`, not a blind trailing-`_{digits}` trim.
    let response = json!({
        "took": 1,
        "hits": { "total": { "value": 2 }, "hits": [
            { "_index": "numbers_12345678", "_id": "1", "_score": 1.0,
              "_source": { "n": 1 } },
            { "_index": "numbers_12345678_2", "_id": "2", "_score": 1.0,
              "_source": { "n": 2 } }
        ] }
    });

    let page: SearchResponse<NumericItem> = crate::multi::decode_response(response, "")?;
    let ns: Vec<i64> = page
        .hits
        .iter()
        .map(|hit| match &hit.source {
            NumericItem::Numbers(doc) => doc.n,
        })
        .collect();
    assert_eq!(ns, [1, 2]);
    Ok(())
}

#[test]
fn msearch_surfaces_a_slot_error_with_its_position() {
    let users = Search::<DecodedUser>::new("users", "xxxxxx");
    let orders = Search::<DecodedOrder>::new("orders", "yyyyyy");

    // Slot 0 succeeds; slot 1 carries a per-slot error object.
    let responses = vec![
        json!({ "took": 1, "hits": { "total": { "value": 0 }, "hits": [] } }),
        json!({ "error": { "type": "search_phase_execution_exception" }, "status": 400 }),
    ];

    match (&users, &orders).decode(responses) {
        Err(crate::Error::Msearch { slot, status, .. }) => {
            assert_eq!(slot, 1);
            assert_eq!(status, 400);
        }
        other => panic!("expected a slot error, got {other:?}"),
    }
}

#[test]
fn decodes_a_search_response() -> Result {
    let raw = json!({
        "took": 7,
        "timed_out": false,
        "_shards": { "total": 5, "successful": 5, "skipped": 0, "failed": 0 },
        "hits": {
            "total": { "value": 42, "relation": "eq" },
            "max_score": 1.5,
            "hits": [
                {
                    "_index": "users_3f2a1b9c",
                    "_id": "1",
                    "_score": 1.5,
                    "_source": { "email": "ada@example.com", "orderCount": 9 }
                },
                {
                    "_index": "users_3f2a1b9c",
                    "_id": "2",
                    "_score": 0.9,
                    "_source": { "email": "bob@example.com", "orderCount": 3 }
                }
            ]
        }
    });

    let page: SearchResponse<DecodedUser> = SearchResponse::from_value(raw)?;

    assert_eq!(page.total, 42);
    assert_eq!(page.max_score, Some(1.5));
    assert_eq!(page.took, Duration::from_millis(7));
    assert_eq!(page.hits.len(), 2);
    assert!(!page.is_partial());
    assert_eq!(page.shards.total, 5);
    assert_eq!(page.shards.failed, 0);

    let first = page.hits.first().ok_or("expected a hit")?;
    assert_eq!(first.id, "1");
    assert_eq!(first.score, 1.5);
    assert_eq!(first.source.email, "ada@example.com");
    assert_eq!(first.source.order_count, 9);

    Ok(())
}

#[test]
fn flags_a_partial_response_when_shards_fail() -> Result {
    let raw = json!({
        "took": 12,
        "timed_out": false,
        "_shards": { "total": 5, "successful": 4, "skipped": 0, "failed": 1 },
        "hits": {
            "total": { "value": 8, "relation": "eq" },
            "max_score": null,
            "hits": []
        }
    });

    let page: SearchResponse<DecodedUser> = SearchResponse::from_value(raw)?;
    assert!(page.is_partial());
    assert_eq!(page.shards.failed, 1);
    assert!(!page.timed_out);
    Ok(())
}

#[test]
fn flags_a_partial_response_when_timed_out() -> Result {
    let raw = json!({
        "took": 30,
        "timed_out": true,
        "_shards": { "total": 5, "successful": 5, "skipped": 0, "failed": 0 },
        "hits": {
            "total": { "value": 3, "relation": "gte" },
            "max_score": null,
            "hits": []
        }
    });

    let page: SearchResponse<DecodedUser> = SearchResponse::from_value(raw)?;
    assert!(page.is_partial());
    assert!(page.timed_out);
    assert_eq!(page.shards.failed, 0);
    Ok(())
}

#[test]
fn decodes_an_empty_page() -> Result {
    let raw = json!({
        "took": 1,
        "hits": {
            "total": { "value": 0, "relation": "eq" },
            "max_score": null,
            "hits": []
        }
    });

    let page: SearchResponse<DecodedUser> = SearchResponse::from_value(raw)?;
    assert_eq!(page.total, 0);
    assert_eq!(page.max_score, None);
    assert!(page.hits.is_empty());
    Ok(())
}

// --- Nesting-aware sort + SortBuilder (issue #49) --------------------------

#[test]
fn root_field_sorts_plainly() {
    // A root / flattened-object field (scope `Root`, empty PATH) sorts with no
    // `nested` wrapper and no auto `mode`.
    assert_eq!(
        Keyword::<crate::Root>::at("account.createdAt")
            .asc()
            .to_value(),
        json!({ "account.createdAt": { "order": "asc" } })
    );
}

#[test]
fn one_level_nested_field_wraps_in_its_nested_clause() {
    // `orders.placedAt` lives in the `orders` nested array: the sort wraps in
    // that boundary and defaults `mode` from the direction (`desc → max`).
    assert_eq!(
        Order::placed_at().desc().to_value(),
        json!({ "orders.placedAt": {
            "order": "desc",
            "mode": "max",
            "nested": { "path": "orders" }
        } })
    );
}

#[test]
fn doubly_nested_field_renders_the_recursive_chain() {
    // The object hop (`shipping`) extends the path but isn't a boundary, so the
    // chain is orders → orders.shipping.packages (issue #49 worked example).
    assert_eq!(
        Package::weight().desc().to_value(),
        json!({ "orders.shipping.packages.weight": {
            "order": "desc",
            "mode": "max",
            "nested": { "path": "orders", "nested": { "path": "orders.shipping.packages" } }
        } })
    );
}

#[test]
fn ascending_nested_sort_defaults_mode_to_min() {
    let value = Order::placed_at().asc().to_value();
    assert_eq!(value["orders.placedAt"]["mode"], json!("min"));
}

// --- Map-key sort with language fallback (issue #58) -----------------------

#[test]
fn text_map_sort_key_with_or_renders_a_folded_string_fallback_script() {
    // "sort by it, else en": a string map sorts on each key's case/accent-folded
    // `.keyword_lowercase` subfield (parity with a plain text sort), walking the
    // keys in order so a row with only `en` still orders by `en`.
    let sort = TextMap::<Root>::at("name").sort_key("it").or("en").desc();
    assert_eq!(
        sort.to_value(),
        json!({ "_script": {
            "type": "string",
            "order": "desc",
            "script": {
                "source": "for (def f : params.fields) { if (doc.containsKey(f) && doc[f].size() > 0) { return doc[f].value; } } return params.missing;",
                "params": {
                    "fields": ["name.it.keyword_lowercase", "name.en.keyword_lowercase"],
                    "missing": "",
                }
            }
        } })
    );
}

#[test]
fn single_map_sort_key_needs_no_or() {
    let value = KeywordMap::<Root>::at("codes")
        .sort_key("ean")
        .asc()
        .to_value();
    assert_eq!(value["_script"]["type"], json!("string"));
    assert_eq!(
        value["_script"]["script"]["params"]["fields"],
        json!(["codes.ean.keyword_lowercase"])
    );
}

#[test]
fn a_keyword_map_without_subfields_sorts_on_the_bare_key_lowercased() {
    let value = KeywordMap::<Root, NoSubfields>::leaf("codes")
        .sort_key("ean")
        .asc()
        .to_value();
    assert_eq!(
        value["_script"]["script"]["params"]["fields"],
        json!(["codes.ean"])
    );
    assert!(
        value["_script"]["script"]["source"]
            .as_str()
            .unwrap_or_default()
            .contains("toLowerCase")
    );
}

#[test]
fn a_map_key_has_the_plain_field_surface() {
    let title = TextMap::<Root>::at("title");
    assert_eq!(
        title.key("en").keyword().wildcard("*Exc*").to_value(),
        json!({ "wildcard": { "title.en.keyword": "*Exc*" } })
    );
    assert_eq!(
        title.key("en").keyword_lowercase().prefix("caf").to_value(),
        json!({ "prefix": { "title.en.keyword_lowercase": "caf" } })
    );
    assert_eq!(
        title.key("en").match_phrase_prefix("exc").to_value(),
        json!({ "match_phrase_prefix": { "title.en": "exc" } })
    );
    assert_eq!(
        KeywordMap::<Root>::at("codes")
            .key("ean")
            .eq("Foo Bar")
            .to_value(),
        json!({ "term": { "codes.ean": "Foo Bar" } })
    );
    assert_eq!(
        KeywordMap::<Root>::at("codes")
            .key("ean")
            .text()
            .matches("foo")
            .to_value(),
        json!({ "match": { "codes.ean.text": "foo" } })
    );
}

#[test]
fn a_map_key_with_subfields_sorts_like_a_plain_field() {
    assert_eq!(
        TextMap::<Root>::at("title").key("en").asc().to_value(),
        Text::<Root>::at("title.en").asc().to_value()
    );
    assert_eq!(
        KeywordMap::<Root>::at("codes").key("ean").desc().to_value(),
        json!({ "codes.ean": { "order": "desc" } })
    );
}

#[test]
fn text_map_analyzed_family_renders_a_multi_match_per_type() {
    let title = TextMap::<Root>::at("title");
    for (query, kind) in [
        (title.matches("excav"), "best_fields"),
        (title.match_phrase("excav"), "phrase"),
        (title.match_bool_prefix("excav"), "bool_prefix"),
    ] {
        assert_eq!(
            query.to_value(),
            json!({ "multi_match": { "query": "excav", "type": kind, "fields": ["title.*"] } })
        );
    }
    assert_eq!(
        title.match_phrase_prefix("excav").to_value(),
        json!({ "multi_match": {
            "query": "excav", "type": "phrase_prefix", "lenient": true, "fields": ["title.*"]
        } })
    );
    assert_eq!(
        title.matches_fuzzy("excav").to_value(),
        json!({ "multi_match": {
            "query": "excav", "type": "best_fields", "fuzziness": "AUTO", "fields": ["title.*"]
        } })
    );
}

#[test]
fn text_map_analyzed_family_takes_prefer_only_preferred_and_match_options() {
    let title = TextMap::<Root>::at("title");
    assert_eq!(
        title
            .matches("scarpe")
            .prefer("it", 3.0)
            .prefer("en", 1.5)
            .to_value()["multi_match"]["fields"],
        json!(["title.it^3", "title.en^1.5", "title.*"])
    );
    assert_eq!(
        title
            .match_phrase("scarpe rosse")
            .prefer("it", 2.0)
            .only_preferred()
            .slop(1)
            .boost(2.0)
            .name("phrase")
            .to_value(),
        json!({ "multi_match": {
            "query": "scarpe rosse", "type": "phrase", "slop": 1,
            "fields": ["title.it^2"], "boost": 2.0, "_name": "phrase"
        } })
    );
    let value = title
        .matches("a b")
        .operator(Operator::And)
        .minimum_should_match(1)
        .tie_breaker(0.3)
        .match_type(MultiMatchType::MostFields)
        .to_value();
    assert_eq!(value["multi_match"]["type"], json!("most_fields"));
    assert_eq!(value["multi_match"]["operator"], json!("AND"));
    assert_eq!(value["multi_match"]["tie_breaker"], json!(0.3_f32));
}

#[test]
fn text_map_any_of_and_subfield_views_target_one_subfield_of_every_key() {
    let title = TextMap::<Root>::at("title");
    assert_eq!(
        title
            .any_of(["Red Shoes", "a\"b"])
            .prefer("it", 2.0)
            .to_value(),
        json!({ "query_string": {
            "query": r#""Red Shoes" OR "a\"b""#,
            "fields": ["title.it.keyword^2", "title.*.keyword"],
        } })
    );
    assert_eq!(
        title.keyword().eq("Red Shoes").to_value(),
        json!({ "query_string": { "query": "\"Red Shoes\"", "fields": ["title.*.keyword"] } })
    );
    assert_eq!(
        title.keyword_lowercase().prefix("red").to_value(),
        json!({ "query_string": { "query": "red*", "fields": ["title.*.keyword_lowercase"] } })
    );
    assert_eq!(
        title.keyword().key("en").eq("x").to_value(),
        json!({ "term": { "title.en.keyword": "x" } })
    );
    assert_eq!(
        title.keyword().has_key("en").to_value(),
        json!({ "exists": { "field": "title.en.keyword" } })
    );
    assert_eq!(
        title.keyword().exists().to_value(),
        json!({ "exists": { "field": "title.*.keyword" } })
    );
    assert_eq!(
        title.keyword().sort_key("en").asc().to_value()["_script"]["script"]["params"]["fields"],
        json!(["title.en.keyword"])
    );
}

#[test]
fn keyword_map_without_subfields_mirrors_the_exact_family_over_its_keys() {
    let codes = KeywordMap::<Root, NoSubfields>::leaf("codes");
    let qs = |value: serde_json::Value| value["query_string"]["query"].clone();
    assert_eq!(
        codes.eq("Foo Bar").to_value(),
        json!({ "query_string": { "query": "\"Foo Bar\"", "fields": ["codes.*"] } })
    );
    assert_eq!(
        qs(codes.any_of(["a", "b"]).to_value()),
        json!(r#""a" OR "b""#)
    );
    assert_eq!(qs(codes.prefix("Foo B").to_value()), json!("Foo\\ B*"));
    assert_eq!(
        qs(codes.wildcard("F?o (*)").to_value()),
        json!("F?o\\ \\(*\\)")
    );
    assert_eq!(
        qs(codes.regexp("a/[0-9]+").to_value()),
        json!("/a\\/[0-9]+/")
    );
    assert_eq!(qs(codes.fuzzy("sael").to_value()), json!("sael~"));
    assert_eq!(qs(codes.fuzzy("").to_value()), json!("//"));
    assert_eq!(
        qs(codes.regexp(r"a\/b/c\\").to_value()),
        json!(r"/a\/b\/c\\/")
    );
    assert_eq!(qs(codes.wildcard(r"a\*b*").to_value()), json!(r"a\*b*"));
    assert_eq!(
        codes
            .fuzzy("sael")
            .fuzziness(Fuzziness::Edits(1))
            .prefix_length(1)
            .max_expansions(10)
            .transpositions(false)
            .prefer("sku", 2.0)
            .only_preferred()
            .to_value(),
        json!({ "query_string": {
            "query": "sael~", "fuzziness": 1, "fuzzy_prefix_length": 1,
            "fuzzy_max_expansions": 10, "fuzzy_transpositions": false,
            "fields": ["codes.sku^2"],
        } })
    );
    assert_eq!(
        codes.prefix("a").rewrite("constant_score").to_value()["query_string"]["rewrite"],
        json!("constant_score")
    );
    assert_eq!(
        codes.wildcard("a*").rewrite("top_terms_10").to_value()["query_string"]["rewrite"],
        json!("top_terms_10")
    );
    assert_eq!(
        codes.regexp("a.*").max_determinized_states(100).to_value()["query_string"]["max_determinized_states"],
        json!(100)
    );
    assert_eq!(
        codes.eq("x").prefer("ean", 2.0).to_value()["query_string"]["fields"],
        json!(["codes.ean^2", "codes.*"])
    );
}

#[test]
fn keyword_map_with_subfields_runs_the_exact_family_on_each_keys_keyword_subfield() {
    let codes = KeywordMap::<Root>::at("codes");
    let exact = KeywordMap::<Root, NoSubfields>::leaf("codes");
    let fields = |value: serde_json::Value| value["query_string"]["fields"].clone();
    let without_fields = |mut value: serde_json::Value| {
        value["query_string"]
            .as_object_mut()
            .unwrap()
            .remove("fields");
        value
    };
    let pairs = [
        (
            codes.eq("Foo Bar").to_value(),
            exact.eq("Foo Bar").to_value(),
        ),
        (
            codes.any_of(["a", "b"]).to_value(),
            exact.any_of(["a", "b"]).to_value(),
        ),
        (
            codes.prefix("Foo B").to_value(),
            exact.prefix("Foo B").to_value(),
        ),
        (
            codes.wildcard("F?o (*)").to_value(),
            exact.wildcard("F?o (*)").to_value(),
        ),
        (
            codes.regexp("a/[0-9]+").to_value(),
            exact.regexp("a/[0-9]+").to_value(),
        ),
        (
            codes.fuzzy("sael").to_value(),
            exact.fuzzy("sael").to_value(),
        ),
        (codes.fuzzy("").to_value(), exact.fuzzy("").to_value()),
        (codes.eq("").to_value(), exact.eq("").to_value()),
        (codes.eq("AND").to_value(), exact.eq("AND").to_value()),
    ];
    for (with, without) in pairs {
        assert_eq!(fields(with.clone()), json!(["codes.*.keyword"]), "{with}");
        assert_eq!(fields(without.clone()), json!(["codes.*"]), "{without}");
        assert_eq!(without_fields(with), without_fields(without));
    }
    assert_eq!(
        codes
            .eq("x")
            .prefer("ean", 2.0)
            .boost(1.5)
            .name("code")
            .to_value(),
        json!({ "query_string": {
            "query": "\"x\"", "fields": ["codes.ean.keyword^2", "codes.*.keyword"],
            "boost": 1.5, "_name": "code",
        } })
    );
    assert_eq!(
        codes
            .fuzzy("sael")
            .fuzziness(Fuzziness::Edits(1))
            .prefer("sku", 2.0)
            .only_preferred()
            .to_value(),
        json!({ "query_string": {
            "query": "sael~", "fuzziness": 1, "fields": ["codes.sku.keyword^2"],
        } })
    );
    assert_eq!(
        codes.prefix("a").only_preferred().to_value(),
        json!({ "match_none": {} })
    );
    let none: [&str; 0] = [];
    assert_eq!(codes.any_of(none).to_value(), json!({ "match_none": {} }));
    assert_eq!(
        codes.keyword().key("ean").eq("x").to_value(),
        json!({ "term": { "codes.ean.keyword": "x" } })
    );
    assert_eq!(
        codes.key("ean").eq("x").to_value(),
        json!({ "term": { "codes.ean": "x" } })
    );
}

#[test]
fn keyword_map_with_subfields_reaches_its_keys_through_subfield_views() {
    let codes = KeywordMap::<Root>::at("codes");
    assert_eq!(
        codes.text().matches("foo").prefer("ean", 2.0).to_value(),
        json!({ "multi_match": {
            "query": "foo", "type": "best_fields",
            "fields": ["codes.ean.text^2", "codes.*.text"],
        } })
    );
    assert_eq!(
        codes.text().key("ean").matches("foo").to_value(),
        json!({ "match": { "codes.ean.text": "foo" } })
    );
    assert_eq!(
        codes
            .keyword_lowercase()
            .eq("foo bar")
            .only_preferred()
            .prefer("ean", 1.0)
            .to_value(),
        json!({ "query_string": {
            "query": "\"foo bar\"", "fields": ["codes.ean.keyword_lowercase^1"],
        } })
    );
}

#[test]
fn an_empty_any_of_across_keys_matches_nothing() {
    let none: [&str; 0] = [];
    assert_eq!(
        KeywordMap::<Root, NoSubfields>::leaf("codes")
            .any_of(none)
            .to_value(),
        json!({ "match_none": {} })
    );
    assert_eq!(
        NumberMap::<crate::kind::Long, Root>::at("stock")
            .any_of(Vec::<i64>::new())
            .to_value(),
        json!({ "match_none": {} })
    );
}

#[test]
fn number_map_mirrors_the_value_and_range_family_over_its_keys() {
    let prices = NumberMap::<crate::kind::Double, Root>::at("prices");
    let qs = |value: serde_json::Value| value["query_string"]["query"].clone();
    assert_eq!(
        prices.eq(3.5).to_value(),
        json!({ "query_string": { "query": "\"3.5\"", "fields": ["prices.*"] } })
    );
    assert_eq!(
        qs(prices.any_of([3.5, -2.0]).to_value()),
        json!(r#""3.5" OR "-2.0""#)
    );
    assert_eq!(qs(prices.lt(10).to_value()), json!(r#"[* TO "10"}"#));
    assert_eq!(qs(prices.lte(10).to_value()), json!(r#"[* TO "10"]"#));
    assert_eq!(qs(prices.gt(3.2).to_value()), json!(r#"{"3.2" TO *]"#));
    assert_eq!(qs(prices.gte(-5).to_value()), json!(r#"["-5" TO *]"#));
    assert_eq!(
        qs(prices.between(10, 50).to_value()),
        json!(r#"["10" TO "50"]"#)
    );
    assert_eq!(
        prices
            .between(10, 50)
            .prefer("eur", 2.0)
            .only_preferred()
            .to_value()["query_string"]["fields"],
        json!(["prices.eur^2"])
    );
}

#[test]
fn date_map_mirrors_the_value_and_range_family_over_its_keys() {
    let when = DateMap::<Root>::at("released");
    assert_eq!(
        when.gte("now-1d")
            .time_zone("+01:00")
            .prefer("eu", 2.0)
            .to_value(),
        json!({ "query_string": {
            "query": r#"["now-1d" TO *]"#, "time_zone": "+01:00",
            "fields": ["released.eu^2", "released.*"],
        } })
    );
    assert_eq!(
        when.eq("2024-01-10").to_value()["query_string"]["query"],
        json!("\"2024-01-10\"")
    );
    assert_eq!(
        when.between("2024-01-01", "2024-12-31").to_value()["query_string"]["query"],
        json!(r#"["2024-01-01" TO "2024-12-31"]"#)
    );
}

#[test]
fn a_cross_key_query_in_a_nested_scope_lifts_like_a_field_query() {
    let prices = NumberMap::<crate::kind::Double, Order>::at("orders.prices");
    let value = User::orders().any(prices.gt(5)).to_value();
    assert_eq!(value["nested"]["path"], json!("orders"));
    assert_eq!(
        value["nested"]["query"],
        json!({ "query_string": { "query": r#"{"5" TO *]"#, "fields": ["orders.prices.*"] } })
    );
    let names = TextMap::<Order>::at("orders.names");
    let value = User::orders()
        .any(names.matches("x").prefer("it", 2.0))
        .to_value();
    assert_eq!(
        value["nested"]["query"]["multi_match"]["fields"],
        json!(["orders.names.it^2", "orders.names.*"])
    );
}

#[test]
fn map_bare_terms_take_an_operator_word_literally() {
    let codes = KeywordMap::<Root, NoSubfields>::leaf("codes");
    let qs = |value: serde_json::Value| value["query_string"]["query"].clone();
    for word in ["AND", "OR", "NOT"] {
        assert_eq!(
            qs(codes.fuzzy(word).to_value()),
            json!(format!("\\{word}~"))
        );
        assert_eq!(
            qs(codes.wildcard(word).to_value()),
            json!(format!("\\{word}"))
        );
        assert_eq!(
            qs(codes.prefix(word).to_value()),
            json!(format!("\\{word}*"))
        );
        assert_eq!(qs(codes.eq(word).to_value()), json!(format!("\"{word}\"")));
    }
    assert_eq!(qs(codes.prefix("ORANGE").to_value()), json!("\\ORANGE*"));
    assert_eq!(qs(codes.fuzzy("and").to_value()), json!("and~"));
    assert_eq!(qs(codes.fuzzy("&&").to_value()), json!("\\&\\&~"));
    assert_eq!(qs(codes.wildcard("||").to_value()), json!("\\|\\|"));
    assert_eq!(qs(codes.prefix("!").to_value()), json!("\\!*"));
    assert_eq!(
        qs(TextMap::<Root>::at("title").contains("NOT").to_value()),
        json!("*\\NOT*")
    );
}

#[test]
fn map_wildcard_copies_a_user_escape_as_a_pair() {
    let codes = KeywordMap::<Root, NoSubfields>::leaf("codes");
    let qs = |value: serde_json::Value| value["query_string"]["query"].clone();
    assert_eq!(qs(codes.wildcard(r"a\ b").to_value()), json!(r"a\ b"));
    assert_eq!(qs(codes.wildcard(r"a\-b").to_value()), json!(r"a\-b"));
    assert_eq!(qs(codes.wildcard(r"a\\b").to_value()), json!(r"a\\b"));
    assert_eq!(qs(codes.wildcard(r"a\").to_value()), json!(r"a\\"));
    assert_eq!(qs(codes.wildcard(r"\AND").to_value()), json!(r"\AND"));
    assert_eq!(codes.wildcard("").to_value(), json!({ "match_none": {} }));
}

#[test]
fn map_an_empty_exact_value_matches_only_the_empty_value() {
    let codes = KeywordMap::<Root, NoSubfields>::leaf("codes");
    let qs = |value: serde_json::Value| value["query_string"]["query"].clone();
    assert_eq!(qs(codes.eq("").to_value()), json!("//"));
    assert_eq!(
        qs(codes.any_of(["", "a"]).to_value()),
        json!(r#"// OR "a""#)
    );
}

#[test]
fn map_only_preferred_with_no_preferred_key_matches_nothing() {
    let none = json!({ "match_none": {} });
    let title = TextMap::<Root>::at("title");
    assert_eq!(title.matches("x").only_preferred().to_value(), none);
    assert_eq!(title.match_phrase("x").only_preferred().to_value(), none);
    assert_eq!(title.contains("x").only_preferred().to_value(), none);
    assert_eq!(
        title
            .keyword_lowercase()
            .eq("x")
            .only_preferred()
            .to_value(),
        none
    );
    assert_eq!(
        KeywordMap::<Root, NoSubfields>::leaf("codes")
            .wildcard("x*")
            .only_preferred()
            .to_value(),
        none
    );
    assert_eq!(
        NumberMap::<crate::kind::Long, Root>::at("prices")
            .gt(1)
            .only_preferred()
            .name("cheap")
            .to_value(),
        json!({ "match_none": { "_name": "cheap" } })
    );
    assert_eq!(
        DateMap::<Root>::at("released")
            .gte("now-1d")
            .only_preferred()
            .to_value(),
        none
    );
}

#[test]
fn map_contains_escapes_the_value_and_spans_every_key() {
    let value = TextMap::<Root>::at("title")
        .contains("a b*(c)")
        .prefer("it", 2.0)
        .to_value();
    assert_eq!(
        value,
        json!({ "query_string": {
            "query": "*a\\ b\\*\\(c\\)*",
            "fields": ["title.it.keyword_lowercase^2", "title.*.keyword_lowercase"],
        } })
    );
    let value = KeywordMap::<Root>::at("codes")
        .contains("x")
        .prefer("ean", 1.0)
        .only_preferred()
        .to_value();
    assert_eq!(
        value["query_string"]["fields"],
        json!(["codes.ean.keyword_lowercase^1"])
    );
}

#[test]
fn map_contains_an_empty_or_blank_value_matches_nothing() {
    let title = TextMap::<Root>::at("title");
    assert_eq!(title.contains("").to_value(), json!({ "match_none": {} }));
    assert_eq!(
        title.contains(" \t").name("blank").to_value(),
        json!({ "match_none": { "_name": "blank" } })
    );
    assert_eq!(
        KeywordMap::<Root>::at("codes").contains("").to_value(),
        json!({ "match_none": {} })
    );
}

#[test]
fn number_map_sort_key_renders_a_number_script_over_bare_keys() {
    // Numeric values are doc-valued on the bare key path (no `.keyword`).
    let value = NumberMap::<crate::kind::Double, Root>::at("prices")
        .sort_key("usd")
        .or("eur")
        .asc()
        .to_value();
    assert_eq!(value["_script"]["type"], json!("number"));
    assert_eq!(value["_script"]["order"], json!("asc"));
    assert_eq!(
        value["_script"]["script"]["params"]["fields"],
        json!(["prices.usd", "prices.eur"])
    );
    assert_eq!(value["_script"]["script"]["params"]["missing"], json!(0));
}

#[test]
fn date_map_sort_key_sorts_by_epoch_millis() {
    let value = DateMap::<Root>::at("releaseDates")
        .sort_key("eu")
        .asc()
        .to_value();
    assert_eq!(value["_script"]["type"], json!("number"));
    assert!(
        value["_script"]["script"]["source"]
            .as_str()
            .unwrap_or_default()
            .contains("toEpochMilli")
    );
    assert_eq!(
        value["_script"]["script"]["params"]["fields"],
        json!(["releaseDates.eu"])
    );
}

#[test]
fn map_sort_flows_through_by_with_request_direction_and_skips_none() {
    let sorts = SortBuilder::new()
        // The same `.by(handle, dir)` as any other sort, with request optionality.
        .by(
            TextMap::<Root>::at("name").sort_key("it").or("en"),
            SortOrder::Desc,
        )
        // A `None` direction self-skips.
        .by(TextMap::<Root>::at("label").sort_key("fr"), None::<OrderBy>)
        .build();

    let rendered: Vec<_> = sorts.iter().map(Sort::to_value).collect();
    assert_eq!(
        rendered,
        vec![json!({ "_script": {
            "type": "string",
            "order": "desc",
            "script": {
                "source": "for (def f : params.fields) { if (doc.containsKey(f) && doc[f].size() > 0) { return doc[f].value; } } return params.missing;",
                "params": {
                    "fields": ["name.it.keyword_lowercase", "name.en.keyword_lowercase"],
                    "missing": "",
                }
            }
        } })]
    );
}

#[test]
fn map_sort_missing_resolves_to_a_direction_correct_sentinel() {
    // `missing_last` on a descending string sort = the *low* extreme (empty
    // string), since descending puts low values last. It writes the script's
    // fallback value, not the (ignored) `missing` body field.
    let desc_last = TextMap::<Root>::at("name")
        .sort_key("it")
        .desc()
        .missing_last()
        .to_value();
    assert_eq!(
        desc_last["_script"]["script"]["params"]["missing"],
        json!("")
    );
    assert_eq!(desc_last["_script"].get("missing"), None);

    // Ascending + missing_last = the *high* extreme, via `OrderBy` through `by`.
    let asc_last = SortBuilder::new()
        .by(
            TextMap::<Root>::at("name").sort_key("it"),
            OrderBy::asc().missing_last(),
        )
        .build();
    let value = asc_last.first().map(Sort::to_value).unwrap_or_default();
    assert_eq!(
        value["_script"]["script"]["params"]["missing"],
        json!("\u{10ffff}")
    );

    // A numeric map sentinel is an i64 extreme, not a string.
    let nums = NumberMap::<crate::kind::Long, Root>::at("prices")
        .sort_key("usd")
        .asc()
        .missing_first()
        .to_value();
    assert_eq!(
        nums["_script"]["script"]["params"]["missing"],
        json!(i64::MIN)
    );
}

#[test]
fn map_sort_drops_field_only_modifiers() {
    // `numeric_type`/`unmapped_type`/`format` are field-sort-only and would be
    // dead (or rejected) keys on a `_script` sort, so they're dropped — an
    // `OrderBy` carrying them onto a map sort can't produce a bad request.
    let value = SortBuilder::new()
        .by(
            NumberMap::<crate::kind::Long, Root>::at("prices").sort_key("usd"),
            OrderBy::asc()
                .numeric_type(crate::NumericType::Long)
                .unmapped_type("long")
                .format("epoch_millis"),
        )
        .build()
        .first()
        .map(Sort::to_value)
        .unwrap_or_default();
    let body = &value["_script"];
    assert_eq!(body.get("numeric_type"), None);
    assert_eq!(body.get("unmapped_type"), None);
    assert_eq!(body.get("format"), None);
    // Direction still applies.
    assert_eq!(body["order"], json!("asc"));
}

#[test]
fn map_sorts_dedup_by_field_path_not_by_script() {
    // Two *different* map fields both render `_script` yet must coexist; the
    // same field added twice dedups (first wins), like any other `by`.
    let sorts = SortBuilder::new()
        .by(TextMap::<Root>::at("name").sort_key("it"), SortOrder::Asc)
        .by(TextMap::<Root>::at("label").sort_key("en"), SortOrder::Asc)
        .by(TextMap::<Root>::at("name").sort_key("en"), SortOrder::Desc) // same path → dropped
        .build();
    assert_eq!(sorts.len(), 2);
}

#[test]
fn nested_map_sort_wraps_in_its_nested_clause() {
    // A map inside the `orders` nested array renders the matching `nested`
    // wrapper and defaults `mode` from the direction, like a field sort.
    let value = TextMap::<Order>::at("orders.translations")
        .sort_key("it")
        .desc()
        .to_value();
    assert_eq!(value["_script"]["nested"], json!({ "path": "orders" }));
    assert_eq!(value["_script"]["mode"], json!("max"));
}

#[test]
fn sort_builder_takes_order_orderby_and_options() {
    let sorts = SortBuilder::new()
        .by(User::order_count(), SortOrder::Desc)
        .by(Order::placed_at(), OrderBy::asc().missing_last())
        .by(User::email(), Some(SortOrder::Asc))
        .by(User::full_name(), None::<OrderBy>) // None skips the field
        .build();

    let rendered: Vec<_> = sorts.iter().map(Sort::to_value).collect();
    assert_eq!(
        rendered,
        vec![
            json!({ "orderCount": { "order": "desc" } }),
            json!({ "orders.placedAt": {
                "order": "asc", "mode": "min", "missing": "_last",
                "nested": { "path": "orders" }
            } }),
            json!({ "email": { "order": "asc" } }),
        ]
    );
}

#[test]
fn sort_builder_umbrella_accepts_a_consumer_request_enum() {
    enum Dir {
        Asc,
        Desc,
    }
    impl From<Dir> for OrderBy {
        fn from(dir: Dir) -> Self {
            match dir {
                Dir::Asc => OrderBy::asc(),
                Dir::Desc => OrderBy::desc().missing_first(),
            }
        }
    }

    // `Option<Dir>` flows straight in: `Some` orders, `None` skips.
    let sorts = SortBuilder::new()
        .by(User::order_count(), Some(Dir::Desc))
        .by(User::email(), Some(Dir::Asc))
        .by(User::full_name(), None::<Dir>)
        .build();

    let rendered: Vec<_> = sorts.iter().map(Sort::to_value).collect();
    assert_eq!(
        rendered,
        vec![
            json!({ "orderCount": { "order": "desc", "missing": "_first" } }),
            json!({ "email": { "order": "asc" } }),
        ]
    );
}

// Regression: #525.
#[test]
fn sort_builder_takes_every_direction_form_bare_or_optional() {
    enum Dir {
        Asc,
        Desc,
    }
    impl From<Dir> for OrderBy {
        fn from(dir: Dir) -> Self {
            match dir {
                Dir::Asc => OrderBy::asc(),
                Dir::Desc => OrderBy::desc().missing_first(),
            }
        }
    }

    let sorts = SortBuilder::new()
        .by(User::order_count(), Dir::Desc)
        .by(User::email(), Some(Dir::Asc))
        .by(User::full_name(), None::<Dir>)
        .by(Order::status(), SortOrder::Asc)
        .by(Order::placed_at(), Some(SortOrder::Desc))
        .by(Package::weight(), OrderBy::desc().missing_last())
        .by(Keyword::<Root>::at("city"), Some(OrderBy::asc()))
        .build();

    let rendered: Vec<_> = sorts.iter().map(Sort::to_value).collect();
    assert_eq!(
        rendered,
        vec![
            json!({ "orderCount": { "order": "desc", "missing": "_first" } }),
            json!({ "email": { "order": "asc" } }),
            json!({ "orders.status": {
                "order": "asc", "mode": "min", "nested": { "path": "orders" }
            } }),
            json!({ "orders.placedAt": {
                "order": "desc", "mode": "max", "nested": { "path": "orders" }
            } }),
            json!({ "orders.shipping.packages.weight": {
                "order": "desc", "mode": "max", "missing": "_last",
                "nested": { "path": "orders", "nested": { "path": "orders.shipping.packages" } }
            } }),
            json!({ "city": { "order": "asc" } }),
        ]
    );
}

#[test]
fn sort_builder_score_if_and_dedup_and_fallback() {
    // score_if(false) adds nothing; a repeated key is deduped (first wins); the
    // fallback only lands when the builder is otherwise empty.
    let sorts = SortBuilder::new()
        .score_if(false)
        .by(User::order_count(), SortOrder::Desc)
        .by(User::order_count(), SortOrder::Asc) // same key → dropped
        .or_default(User::email().asc())
        .build();
    let rendered: Vec<_> = sorts.iter().map(Sort::to_value).collect();
    assert_eq!(rendered, vec![json!({ "orderCount": { "order": "desc" } })]);

    let empty = SortBuilder::new()
        .by(User::full_name(), None::<OrderBy>)
        .or_default(User::email().asc())
        .build();
    assert_eq!(
        empty.iter().map(Sort::to_value).collect::<Vec<_>>(),
        vec![json!({ "email": { "order": "asc" } })]
    );
}

#[test]
fn sort_builder_score_if_true_and_tiebreak() {
    let sorts = SortBuilder::new()
        .score_if(true)
        .by(User::order_count(), SortOrder::Desc)
        .tiebreak(User::email())
        .build();
    let rendered: Vec<_> = sorts.iter().map(Sort::to_value).collect();
    assert_eq!(
        rendered,
        vec![
            json!({ "_score": { "order": "desc" } }),
            json!({ "orderCount": { "order": "desc" } }),
            json!({ "email": { "order": "asc" } }),
        ]
    );
}

fn rendered(sorts: &[Sort]) -> Vec<Value> {
    sorts.iter().map(Sort::to_value).collect()
}

// Regression: #519.
#[test]
fn sort_builder_tiebreak_keeps_the_default_when_nothing_was_requested() {
    let sorts = SortBuilder::new()
        .by(User::order_count(), None::<OrderBy>)
        .or_default(User::order_count().desc())
        .tiebreak(User::email())
        .build();

    assert_eq!(
        rendered(&sorts),
        vec![
            json!({ "orderCount": { "order": "desc" } }),
            json!({ "email": { "order": "asc" } }),
        ]
    );
}

#[test]
fn sort_builder_tiebreak_called_first_still_sorts_last() {
    let sorts = SortBuilder::new()
        .tiebreak(User::email())
        .by(User::order_count(), SortOrder::Desc)
        .score()
        .raw(Keyword::<Root>::at("city").asc())
        .build();

    assert_eq!(
        rendered(&sorts),
        vec![
            json!({ "orderCount": { "order": "desc" } }),
            json!({ "_score": { "order": "desc" } }),
            json!({ "city": { "order": "asc" } }),
            json!({ "email": { "order": "asc" } }),
        ]
    );
}

#[test]
fn sort_builder_tiebreak_on_the_defaults_field_is_dropped() {
    let sorts = SortBuilder::new()
        .tiebreak(User::email())
        .or_default(User::email().desc())
        .build();

    assert_eq!(
        rendered(&sorts),
        vec![json!({ "email": { "order": "desc" } })]
    );
}

#[test]
fn sort_builder_tiebreak_on_a_requested_field_keeps_the_requested_direction() {
    let sorts = SortBuilder::new()
        .tiebreak(User::email())
        .by(User::email(), SortOrder::Desc)
        .build();

    assert_eq!(
        rendered(&sorts),
        vec![json!({ "email": { "order": "desc" } })]
    );
}

#[test]
fn sort_builder_tiebreaks_keep_their_order_and_the_first_of_a_field() {
    let sorts = SortBuilder::new()
        .tiebreak(User::email())
        .tiebreak(User::order_count())
        .tiebreak(User::email())
        .by(Keyword::<Root>::at("city"), SortOrder::Desc)
        .build();

    assert_eq!(
        rendered(&sorts),
        vec![
            json!({ "city": { "order": "desc" } }),
            json!({ "email": { "order": "asc" } }),
            json!({ "orderCount": { "order": "asc" } }),
        ]
    );
}

#[test]
fn sort_builder_near_skips_none_and_raw_is_exempt_from_dedup() {
    let here = GeoPoint::new(40.0, -74.0);
    let location = || Geo::<crate::Root>::at("location");
    let none_sorts = SortBuilder::new().near(location(), None).build();
    assert!(none_sorts.is_empty());

    let sorts = SortBuilder::new()
        .near(location(), here)
        .raw(location().distance_from(here)) // same key, but raw isn't deduped
        .raw(None::<Sort>) // None adds nothing
        .build();
    assert_eq!(sorts.len(), 2);
    assert!(
        sorts
            .iter()
            .all(|s| s.to_value().get("_geo_distance").is_some())
    );
}

#[test]
fn sorts_plural_matches_repeated_sort() {
    let built = SortBuilder::new()
        .by(User::order_count(), SortOrder::Desc)
        .tiebreak(User::email())
        .build();

    let plural = User::query().sorts(built.clone()).body();
    let singular = User::query()
        .sort(built[0].clone())
        .sort(built[1].clone())
        .body();
    assert_eq!(plural, singular);
}

// ───────────────────────────── page cursors ─────────────────────────────

/// Every handle clones and prints whatever its kind and subfield markers, and a
/// combined search over a union that is neither `Clone` nor shared clones too
/// (issue #530).
#[test]
fn handles_and_searches_clone_whatever_their_markers() {
    use crate::rules::{Optional, RuleBool, RuleDate, RuleKeyword, RuleNumber};
    use crate::{Bool, Enum, kind};

    fn cloned<T: Clone + std::fmt::Debug>(value: &T) -> String {
        format!("{:?}", value.clone())
    }

    cloned(&Keyword::<Root>::at("k"));
    cloned(&Keyword::<Root, NoSubfields>::leaf("k"));
    cloned(&Text::<Root>::at("t"));
    cloned(&Text::<Root, NoSubfields>::leaf("t"));
    cloned(&Enum::<Root>::at("e"));
    cloned(&Bool::<Root>::at("b"));
    cloned(&Date::<Root>::at("d"));
    cloned(&Number::<kind::Byte>::at("n"));
    cloned(&Number::<kind::Short>::at("n"));
    cloned(&Number::<kind::Integer>::at("n"));
    cloned(&Number::<kind::Long>::at("n"));
    cloned(&Number::<kind::Float>::at("n"));
    cloned(&Number::<kind::Double>::at("n"));
    cloned(&Number::<kind::Decimal>::at("n"));
    cloned(&TextMap::<Root>::at("m"));
    cloned(&KeywordMap::<Root>::at("m"));
    cloned(&NumberMap::<kind::Long>::at("m"));
    cloned(&DateMap::<Root>::at("m"));
    cloned(&RuleKeyword::<Optional>::at("k").assume_present());
    cloned(&RuleBool::<Optional>::at("b").assume_present());
    cloned(&RuleNumber::<kind::Long, Optional>::at("n").assume_present());
    cloned(&RuleDate::<Optional>::at("d"));

    let search = StoreItem::query().size(5);
    assert!(cloned(&search).contains("users_xxxxxx"));
    assert!(cloned(&search.clone().cursor(None)).contains("users_xxxxxx"));
}

mod cursor {
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::{DecodedUser, Result, StoreItem, User};
    use std::collections::HashMap;

    use crate::cursor::{
        PageBody, PageCursor, PageRequest, PinnedView, check_hit_indexes, effective_sort,
        fingerprint, next_after, page_body, rewrite_generations, total_sort,
    };
    use crate::{Error, FlussoMultiDocument, SearchResponse, SortBuilder, Sortable};

    fn pin(id: &str) -> PinnedView {
        PinnedView {
            id: id.to_owned(),
            keep_alive: Duration::from_secs(60),
        }
    }

    /// A page body with the request's own effective sort.
    fn body_of(
        request: &PageRequest<'_>,
        pinned: Option<&PinnedView>,
        path: &str,
        after: Option<Vec<Value>>,
    ) -> PageBody {
        page_body(request, effective_sort(request), pinned, path, after)
    }

    #[test]
    fn a_cursor_round_trips_through_its_string_form() -> Result {
        let cursor = PageCursor::new(Some(pin("pit-id==")), vec![json!(4.5), json!("abc")], 42);
        let token = cursor.to_string();
        assert!(
            token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "token must be URL-safe: {token}"
        );
        assert_eq!(token.parse::<PageCursor>()?, cursor);
        Ok(())
    }

    /// A double OpenSearch wrote is read as that double (issue #366): in
    /// `_source`, as a hit's sort value, and from a cursor token's
    /// `search_after`. `906404.2095968979` is one serde_json's default parser
    /// reads one unit in the last place off; `float_roundtrip`, which this
    /// crate turns on, reads it exactly. Built alone (`cargo nextest run -p
    /// flusso-query`) the test fails without the feature; a workspace build
    /// also gets it from `source-postgres`.
    #[test]
    fn a_double_is_read_as_opensearch_wrote_it() -> Result {
        #[derive(serde::Deserialize)]
        struct Priced {
            price: f64,
        }
        let exact = 906_404.209_596_897_9_f64;
        let text = r#"{"took":1,"timed_out":false,
            "_shards":{"total":1,"successful":1,"skipped":0,"failed":0},
            "hits":{"total":{"value":1,"relation":"eq"},"max_score":null,"hits":[
              {"_index":"x","_id":"1","_score":null,"_source":{"price":906404.2095968979},
               "sort":[906404.2095968979,"1"]}]}}"#;
        let response: Value = serde_json::from_str(text)?;
        let page = SearchResponse::<Priced>::from_value(response.clone())?;
        let hit = page.hits.first().unwrap();
        assert_eq!(hit.source.price.to_bits(), exact.to_bits());
        assert_eq!(
            hit.sort.first().and_then(Value::as_f64).map(f64::to_bits),
            Some(exact.to_bits())
        );
        let after = next_after(&response, 1).unwrap();
        assert_eq!(serde_json::to_string(&after)?, r#"[906404.2095968979,"1"]"#);

        let cursor = PageCursor::new(None, vec![json!(exact), json!("1")], 7);
        assert_eq!(cursor.to_string().parse::<PageCursor>()?, cursor);
        Ok(())
    }

    #[test]
    fn a_cursor_serializes_as_a_plain_string() -> Result {
        let cursor = PageCursor::new(Some(pin("pit")), vec![json!(1)], 7);
        let value = serde_json::to_value(&cursor)?;
        assert_eq!(value, Value::String(cursor.to_string()));
        let back: PageCursor = serde_json::from_value(value)?;
        assert_eq!(back, cursor);
        Ok(())
    }

    #[test]
    fn a_live_cursor_carries_no_point_in_time() -> Result {
        let cursor = PageCursor::new(None, vec![json!("7")], 3);
        let token = cursor.to_string();
        let back: PageCursor = token.parse()?;
        assert!(!back.is_pinned());
        assert_eq!(back, cursor);
        assert!(PageCursor::new(Some(pin("p")), Vec::new(), 3).is_pinned());
        Ok(())
    }

    #[test]
    fn a_live_first_page_has_no_pit_and_a_pinned_one_does() -> Result {
        let search = || User::query().size(20);
        let body = search().body();
        let live = search().cursor(None);
        let request = live.request(body.clone(), "users_xxxxxx", None)?;
        assert!(request.pin.is_none(), "a cursor walk is live by default");
        let live_body = body_of(&request, None, "users_xxxxxx", None).body;
        assert!(live_body.get("pit").is_none());
        assert!(live_body.get("search_after").is_none());
        assert_eq!(
            live_body["sort"],
            json!([{ "_score": { "order": "desc" } }, { "_id": { "order": "asc" } }])
        );
        let pinned = search().cursor(None).point_in_time();
        assert_eq!(
            pinned.request(body.clone(), "users_xxxxxx", None)?.pin,
            Some(Duration::from_secs(60))
        );
        let kept = search().cursor(None).keep_alive(Duration::from_secs(5));
        assert!(
            kept.request(body, "users_xxxxxx", None)?.pin == Some(Duration::from_secs(5)),
            "keep_alive implies a pin"
        );
        Ok(())
    }

    #[test]
    fn a_pinned_cursor_keeps_its_keep_alive_across_the_token() -> Result {
        let view = PinnedView {
            id: "PIT".into(),
            keep_alive: Duration::from_secs(600),
        };
        let cursor = PageCursor::new(Some(view), vec![json!("1")], 9);
        let back: PageCursor = cursor.to_string().parse()?;
        assert_eq!(
            back, cursor,
            "a resumed pinned walk renews its own keep-alive"
        );
        Ok(())
    }

    #[test]
    fn a_pinned_page_refuses_hits_from_an_index_it_does_not_address() {
        let page = |index: &str| json!({ "hits": { "hits": [ { "_index": index, "_id": "1" } ] } });
        let targets = vec!["users_00000001".to_string()];
        assert!(check_hit_indexes(&page("e2e_users_00000001_3"), &targets, "e2e_").is_ok());
        assert!(check_hit_indexes(&page("users_00000001"), &targets, "").is_ok());
        assert!(matches!(
            check_hit_indexes(&page("e2e_secrets_00000009_1"), &targets, "e2e_"),
            Err(Error::CursorMismatch)
        ));
    }

    #[test]
    fn a_live_resume_follows_the_hash_alias_to_its_current_generation() {
        let sort = vec![
            json!({ "_score": { "order": "desc" } }),
            json!({ "_index": { "order": "asc" } }),
            json!({ "_id": { "order": "asc" } }),
        ];
        let targets = vec!["users_00000001".to_string(), "orders_00000002".to_string()];
        let current = HashMap::from([
            (
                "e2e_users_00000001".to_string(),
                "e2e_users_00000001_2".to_string(),
            ),
            (
                "e2e_orders_00000002".to_string(),
                "e2e_orders_00000002_1".to_string(),
            ),
        ]);
        let mut after = vec![json!(1.0), json!("e2e_users_00000001_1"), json!("7")];
        rewrite_generations(&mut after, &sort, &targets, "e2e_", &current);
        assert_eq!(
            after,
            vec![json!(1.0), json!("e2e_users_00000001_2"), json!("7")]
        );

        let mut unchanged = vec![json!(1.0), json!("e2e_orders_00000002_1"), json!("7")];
        rewrite_generations(&mut unchanged, &sort, &targets, "e2e_", &current);
        assert_eq!(unchanged[1], json!("e2e_orders_00000002_1"));

        let mut foreign = vec![json!(1.0), json!("e2e_legacy_index"), json!("7")];
        rewrite_generations(&mut foreign, &sort, &targets, "e2e_", &current);
        assert_eq!(
            foreign[1],
            json!("e2e_legacy_index"),
            "an unknown index is left alone"
        );

        let mut unaliased = vec![json!(1.0), json!("e2e_users_00000001_1"), json!("7")];
        rewrite_generations(&mut unaliased, &sort, &targets, "e2e_", &HashMap::new());
        assert_eq!(
            unaliased[1],
            json!("e2e_users_00000001_1"),
            "no alias, no rewrite"
        );
    }

    #[test]
    fn a_malformed_token_is_a_cursor_error() {
        for token in [
            "",
            "not base64!",
            "bm90IGpzb24",
            "eyJ2Ijo5LCJwaXQiOiJwIiwiYWZ0ZXIiOltdLCJmcCI6IjAifQ",
        ] {
            assert!(
                matches!(token.parse::<PageCursor>(), Err(Error::Cursor(_))),
                "{token:?} should be rejected"
            );
        }
    }

    #[test]
    fn the_fingerprint_is_pinned() {
        // FNV-1a 64 of `{}` then `users_1`: a token must keep validating
        // across builds, so this value must never drift.
        assert_eq!(fingerprint(&json!({}), "users_1"), 0xd974_4414_9395_a08f);
    }

    #[test]
    fn total_sort_appends_missing_tiebreaks_only() {
        let sort = vec![json!({ "email": { "order": "desc" } })];
        assert_eq!(
            total_sort(sort.clone(), &["_id"]),
            vec![
                json!({ "email": { "order": "desc" } }),
                json!({ "_id": { "order": "asc" } }),
            ]
        );
        let with_id = vec![json!({ "_id": { "order": "desc" } })];
        assert_eq!(total_sort(with_id.clone(), &["_id"]), with_id);
        assert_eq!(
            total_sort(Vec::new(), &["_index", "_id"]),
            vec![
                json!({ "_index": { "order": "asc" } }),
                json!({ "_id": { "order": "asc" } }),
            ]
        );
    }

    #[test]
    fn a_pinned_first_page_carries_the_pit_and_a_total_sort_but_no_search_after() -> Result {
        let search = User::query()
            .filter(User::email().eq("a@b.c"))
            .sorts(SortBuilder::new().by(User::email(), crate::OrderBy::asc()))
            .size(20);
        let body = search.body();
        let cursor_search = search.cursor(None).keep_alive(Duration::from_secs(90));
        let request = cursor_search.request(body, "users_xxxxxx", None)?;
        let view = PinnedView {
            id: "PIT".into(),
            keep_alive: request.pin.ok_or("keep_alive pins the walk")?,
        };
        let body = body_of(&request, Some(&view), "users_xxxxxx", None).body;
        assert_eq!(
            body,
            json!({
                "query": { "bool": { "filter": [ { "term": { "email": "a@b.c" } } ] } },
                "sort": [ { "email": { "order": "asc" } }, { "_id": { "order": "asc" } } ],
                "size": 20,
                "pit": { "id": "PIT", "keep_alive": "90000ms" },
            })
        );
        Ok(())
    }

    #[test]
    fn a_resumed_page_searches_after_the_cursor() -> Result {
        let cursor = PageCursor::new(Some(pin("PIT2")), vec![json!("a@b.c"), json!("7")], 0);
        let search = User::query().size(5).cursor(cursor);
        let request = search.request(User::query().size(5).body(), "users_xxxxxx", None)?;
        let body = body_of(
            &request,
            Some(&pin("PIT2")),
            "users_xxxxxx",
            Some(vec![json!("a@b.c"), json!("7")]),
        )
        .body;
        assert_eq!(body["search_after"], json!(["a@b.c", "7"]));
        assert_eq!(body["pit"]["id"], json!("PIT2"));
        assert_eq!(
            body["sort"],
            json!([{ "_score": { "order": "desc" } }, { "_id": { "order": "asc" } }]),
            "an unsorted walk keeps relevance order"
        );
        Ok(())
    }

    #[test]
    fn the_fingerprint_binds_the_query_but_not_the_page_size() -> Result {
        let fp = |search: crate::Search<User>| -> std::result::Result<u64, Error> {
            let body = search.body();
            let cursor = search.cursor(None);
            let request = cursor.request(body, "users_xxxxxx", None)?;
            Ok(body_of(&request, Some(&pin("PIT")), "users_xxxxxx", None).fingerprint)
        };
        let base = fp(User::query().filter(User::email().eq("x")).size(10))?;
        assert_eq!(
            base,
            fp(User::query().filter(User::email().eq("x")).size(50))?
        );
        assert_ne!(
            base,
            fp(User::query().filter(User::email().eq("y")).size(10))?
        );
        assert_ne!(
            base,
            fp(User::query()
                .filter(User::email().eq("x"))
                .sort(User::email().desc())
                .size(10))?
        );
        let cursor = PageCursor::new(Some(pin("PIT")), Vec::new(), base);
        assert!(cursor.check(base).is_ok());
        assert!(matches!(cursor.check(base ^ 1), Err(Error::CursorMismatch)));
        Ok(())
    }

    #[test]
    fn send_and_ids_share_a_cursor_but_deployments_do_not() -> Result {
        let search = User::query().filter(User::email().eq("x")).size(10);
        let send_body = search.body();
        let ids_body = search.ids_body();
        let cursor = search.cursor(None);
        let send = body_of(
            &cursor.request(send_body, "users_xxxxxx", None)?,
            Some(&pin("PIT")),
            "users_xxxxxx",
            None,
        );
        let ids_request = cursor.request(ids_body, "users_xxxxxx", None)?;
        let ids = body_of(&ids_request, Some(&pin("PIT")), "users_xxxxxx", None);
        assert_eq!(send.fingerprint, ids.fingerprint);
        assert_eq!(
            ids.body["_source"],
            json!(false),
            "ids still fetch no source"
        );
        let prefixed = body_of(
            &ids_request,
            Some(&pin("PIT")),
            "staging_users_xxxxxx",
            None,
        );
        assert_ne!(
            ids.fingerprint, prefixed.fingerprint,
            "a cursor is bound to the prefixed index it walked"
        );
        Ok(())
    }

    #[test]
    fn a_positioned_search_refuses_a_cursor() {
        let from = User::query().from(10);
        let body = from.body();
        assert!(matches!(
            from.cursor(None).request(body, "users_xxxxxx", None),
            Err(Error::Cursor(_))
        ));
        let after = User::query().search_after([1]);
        let body = after.body();
        assert!(matches!(
            after.cursor(None).request(body, "users_xxxxxx", None),
            Err(Error::Cursor(_))
        ));
        assert!(matches!(
            StoreItem::query().from(3).cursor(None).request(None),
            Err(Error::Cursor(_))
        ));
    }

    #[test]
    fn a_combined_cursor_breaks_ties_on_index_then_id() -> Result {
        let search = StoreItem::query().size(3).cursor(None);
        let body = body_of(
            &search.request(None)?,
            Some(&pin("PIT")),
            "users_xxxxxx",
            None,
        )
        .body;
        assert_eq!(
            body["sort"],
            json!([
                { "_score": { "order": "desc" } },
                { "_index": { "order": "asc" } },
                { "_id": { "order": "asc" } },
            ])
        );
        Ok(())
    }

    #[test]
    fn next_follows_a_full_page_and_stops_after_a_short_one() {
        let page = |n: usize| {
            let hits: Vec<Value> = (0..n)
                .map(|i| json!({ "_id": i.to_string(), "sort": [i] }))
                .collect();
            json!({ "hits": { "hits": hits } })
        };
        assert_eq!(next_after(&page(3), 3), Some(vec![json!(2)]));
        assert_eq!(next_after(&page(2), 3), None);
        assert_eq!(next_after(&page(0), 3), None);
        assert_eq!(next_after(&page(0), 0), None);
    }

    #[test]
    fn hits_decode_their_sort_values() -> Result {
        let response = json!({
            "took": 1,
            "hits": {
                "total": { "value": 1 },
                "hits": [{
                    "_index": "users_xxxxxx_1", "_id": "7", "_score": null,
                    "sort": ["a@b.c", "7"], "_source": { "email": "a@b.c", "orderCount": 1 }
                }]
            }
        });
        let single: SearchResponse<DecodedUser> = SearchResponse::from_value(response.clone())?;
        let hit = single.hits.first().ok_or("one hit")?;
        assert_eq!(hit.sort, vec![json!("a@b.c"), json!("7")]);
        assert!(single.next.is_none());
        let multi: SearchResponse<StoreItem> = crate::multi::decode_response(response, "")?;
        assert_eq!(multi.hits.first().ok_or("one hit")?.sort.len(), 2);
        Ok(())
    }
}

// ──────────────────────────── streaming a walk ────────────────────────────

mod walk {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use futures::TryStreamExt;
    use serde_json::json;

    use crate::cursor::{PageCursor, PinnedView};
    use crate::walk::{FetchPage, Fetched, Walk};
    use crate::{Client, Error};

    type Result = std::result::Result<(), Box<dyn std::error::Error>>;

    /// The pages a fake walk serves, in order: each one's items, or `Err(())`
    /// for a page that fails. Every page but the last hands out a next cursor.
    type Script = Vec<std::result::Result<Vec<u32>, ()>>;

    fn cursor_after(page: usize, pinned: bool) -> PageCursor {
        let view = pinned.then(|| PinnedView {
            id: format!("pit-{page}"),
            keep_alive: Duration::from_secs(60),
        });
        PageCursor::new(view, vec![json!(page)], 1)
    }

    /// A walk over `script`, recording the cursor each fetch was asked for.
    fn scripted(script: Script, pinned: bool) -> (Walk<u32>, Arc<Mutex<Vec<Option<PageCursor>>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        let pages = script.len();
        let script = Arc::new(script);
        let fetch: FetchPage<u32> = Box::new(move |_client, cursor| {
            let mut log = log.lock().unwrap();
            let page = log.len();
            log.push(cursor);
            let outcome = script.get(page).cloned().unwrap_or(Ok(Vec::new()));
            Box::pin(async move {
                match outcome {
                    Ok(items) => Ok(Fetched {
                        items,
                        next: (page + 1 < pages).then(|| cursor_after(page, pinned)),
                    }),
                    Err(()) => Err(Error::Cursor(format!("page {page} failed"))),
                }
            })
        });
        let client = Client::connect("http://127.0.0.1:9").unwrap();
        (Walk::new(&client, None, fetch), asked)
    }

    #[tokio::test]
    async fn a_walk_yields_every_item_across_pages_and_resumes_each_page_after_the_last() -> Result
    {
        let (walk, asked) = scripted(vec![Ok(vec![1, 2]), Ok(vec![3, 4]), Ok(vec![5])], false);
        let items: Vec<u32> = walk.try_collect().await?;
        assert_eq!(items, [1, 2, 3, 4, 5]);
        let asked = asked.lock().unwrap();
        assert_eq!(
            *asked,
            [
                None,
                Some(cursor_after(0, false)),
                Some(cursor_after(1, false))
            ],
            "page one starts fresh; each later page resumes after the previous one"
        );
        Ok(())
    }

    #[test]
    fn a_walk_is_send_and_static() {
        fn assert_send<W: Send + 'static>() {}
        assert_send::<Walk<crate::Hit<super::DecodedUser>>>();
        assert_send::<Walk<crate::SearchResponse<super::StoreItem>>>();
        assert_send::<Walk<String>>();
    }

    #[tokio::test]
    async fn an_empty_last_page_ends_the_walk() -> Result {
        let (walk, _) = scripted(vec![Ok(vec![1]), Ok(Vec::new())], false);
        let items: Vec<u32> = walk.try_collect().await?;
        assert_eq!(items, [1]);
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_page_ends_the_walk_and_keeps_its_cursor_for_a_retry() -> Result {
        let (mut walk, _) = scripted(vec![Ok(vec![1]), Err(()), Ok(vec![3])], false);
        assert_eq!(walk.try_next().await?, Some(1));
        assert!(matches!(walk.try_next().await, Err(Error::Cursor(_))));
        assert!(walk.is_finished());
        assert_eq!(walk.try_next().await?, None, "nothing after the error");
        assert_eq!(
            walk.cursor(),
            Some(&cursor_after(0, false)),
            "the cursor still names the failed page"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_mismatched_or_expired_page_leaves_nothing_to_retry_or_close() -> Result {
        for error in [
            || Error::CursorMismatch,
            || Error::CursorExpired {
                body: String::new(),
            },
        ] {
            let fetch: FetchPage<u32> =
                Box::new(move |_client, _cursor| Box::pin(async move { Err(error()) }));
            let client = Client::connect("http://127.0.0.1:9")?;
            let mut walk = Walk::new(&client, Some(cursor_after(0, true)), fetch);
            assert!(walk.try_next().await.is_err());
            assert!(
                walk.cursor().is_none(),
                "a foreign or dead point-in-time is not this walk's to retry or close"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn the_checkpoint_is_the_page_after_the_last_one_fetched() -> Result {
        let (mut walk, _) = scripted(vec![Ok(vec![1, 2]), Ok(vec![3])], false);
        assert!(walk.cursor().is_none(), "nothing fetched yet");
        assert_eq!(walk.try_next().await?, Some(1));
        assert_eq!(walk.cursor(), Some(&cursor_after(0, false)));
        assert_eq!(walk.try_next().await?, Some(2));
        assert_eq!(walk.try_next().await?, Some(3));
        assert!(
            walk.cursor().is_none() && walk.is_finished(),
            "the last page leaves nothing"
        );
        Ok(())
    }

    #[tokio::test]
    async fn into_cursor_keeps_a_pinned_position_and_close_releases_it() -> Result {
        let (mut walk, _) = scripted(vec![Ok(vec![1]), Ok(vec![2])], true);
        assert_eq!(walk.try_next().await?, Some(1));
        let kept = walk
            .into_cursor()
            .ok_or("a pinned walk mid-way has a cursor")?;
        assert!(
            kept.is_pinned(),
            "into_cursor hands the pinned view back open"
        );

        let (walk, _) = scripted(vec![Ok(vec![1])], false);
        walk.close().await?;
        Ok(())
    }
}

mod fence {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use serde::Deserialize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use crate::{Client, Error, Search, UnavailableCause};

    type Result = std::result::Result<(), Box<dyn std::error::Error>>;

    #[derive(Debug, Deserialize)]
    struct Doc {}

    /// How the stub answers one `/wait`.
    #[derive(Debug, Clone, Copy)]
    enum Reply {
        /// A status, extra header lines (each ending in `\r\n`), and a body.
        Answer(u16, &'static str, &'static str),
        /// Hold the request this long, then close the connection unanswered:
        /// the daemon going away while the long-poll is open.
        DropAfter(Duration),
        /// Read the request and never answer.
        Silent,
        /// Send the status line and part of a promised body, then close.
        StatusThenDrop(u16),
        /// Wait like a daemon whose own wait is capped at `cap`: the request's
        /// `timeout_ms`, at most `cap`, then `408`.
        Capped(Duration),
    }

    const REACHED: Reply = Reply::Answer(200, "", r#"{"reached":true,"position":"0/20"}"#);
    /// What a 0.17 daemon (and `main`) answers before it is live.
    const STARTING: Reply = Reply::Answer(503, "", r#"{"error":"not live yet"}"#);
    /// What a daemon with #375 answers while it stops.
    const STOPPING: Reply = Reply::Answer(
        503,
        "retry-after: 1\r\n",
        r#"{"error":"flusso is stopping","reason":"stopping"}"#,
    );

    type Seen = Arc<Mutex<Vec<String>>>;

    /// One HTTP server standing in for both flusso and OpenSearch: every
    /// request line is recorded, each `/wait` takes the next of `replies` (the
    /// last one repeats), anything else gets an empty search result.
    async fn stub(replies: &[Reply]) -> std::io::Result<(String, Seen)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let seen = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(accept(listener, replies.to_vec(), Arc::clone(&seen)));
        Ok((base, seen))
    }

    /// [`stub`] on an address that refuses connections for `down`, then
    /// starts listening: flusso restarting.
    async fn stub_after(down: Duration, replies: &[Reply]) -> std::io::Result<(String, Seen)> {
        let address = TcpListener::bind("127.0.0.1:0").await?.local_addr()?;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        let replies = replies.to_vec();
        tokio::spawn(async move {
            tokio::time::sleep(down).await;
            if let Ok(listener) = TcpListener::bind(address).await {
                accept(listener, replies, recorded).await;
            }
        });
        Ok((format!("http://{address}"), seen))
    }

    async fn accept(listener: TcpListener, replies: Vec<Reply>, seen: Seen) {
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(answer(socket, Arc::clone(&replies), Arc::clone(&seen)));
        }
    }

    async fn answer(mut socket: TcpStream, replies: Arc<Mutex<VecDeque<Reply>>>, seen: Seen) {
        let mut buffer = vec![0u8; 16 * 1024];
        let mut read = 0;
        // Enough to hold the head and the small bodies these tests send; a
        // request is complete once its head is.
        while let Some(spare) = buffer.get_mut(read..) {
            let Ok(n) = socket.read(spare).await else {
                return;
            };
            if n == 0 {
                break;
            }
            read += n;
            if buffer
                .get(..read)
                .is_some_and(|b| b.windows(4).any(|w| w == b"\r\n\r\n"))
            {
                break;
            }
        }
        let head = String::from_utf8_lossy(buffer.get(..read).unwrap_or_default()).into_owned();
        let line = head.lines().next().unwrap_or_default().to_owned();
        let reply = if line.contains(" /wait?") {
            replies.lock().ok().and_then(|mut replies| {
                if replies.len() > 1 {
                    replies.pop_front()
                } else {
                    replies.front().copied()
                }
            })
        } else {
            Some(Reply::Answer(
                200,
                "",
                r#"{"found":false,"hits":{"hits":[]},"count":0}"#,
            ))
        };
        if let Ok(mut seen) = seen.lock() {
            seen.push(line.clone());
        }
        let (status, headers, body) = match reply {
            Some(Reply::Answer(status, headers, body)) => (status, headers, body),
            Some(Reply::DropAfter(after)) => {
                tokio::time::sleep(after).await;
                return;
            }
            Some(Reply::StatusThenDrop(status)) => {
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: 100\r\nconnection: close\r\n\r\n{{\"err"
                );
                let _ = socket.write_all(head.as_bytes()).await;
                return;
            }
            Some(Reply::Silent) => {
                tokio::time::sleep(Duration::from_secs(60)).await;
                return;
            }
            Some(Reply::Capped(cap)) => {
                let asked = Duration::from_millis(timeout_ms(&line).unwrap_or(0));
                tokio::time::sleep(asked.min(cap)).await;
                (408, "", r#"{"reached":false,"position":"0/8"}"#)
            }
            None => return,
        };
        let response = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{headers}connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
    }

    fn timeout_ms(line: &str) -> Option<u64> {
        let (_, rest) = line.split_once("timeout_ms=")?;
        rest.split(['&', ' ']).next()?.parse().ok()
    }

    /// Every request line, with each `timeout_ms` (what is left of the
    /// deadline, so it varies by a few milliseconds) written as `T`.
    fn requests(seen: &Seen) -> Vec<String> {
        seen.lock()
            .map(|seen| seen.iter().map(|line| without_timeout(line)).collect())
            .unwrap_or_default()
    }

    fn without_timeout(line: &str) -> String {
        match timeout_ms(line) {
            Some(ms) => line.replace(&format!("timeout_ms={ms}"), "timeout_ms=T"),
            None => line.to_owned(),
        }
    }

    fn waits(seen: &Seen) -> Vec<String> {
        requests(seen)
            .into_iter()
            .filter(|line| line.contains("/wait?"))
            .collect()
    }

    fn asked_timeouts(seen: &Seen) -> Vec<u64> {
        seen.lock()
            .map(|seen| seen.iter().filter_map(|line| timeout_ms(line)).collect())
            .unwrap_or_default()
    }

    fn fenced(reads: &str, flusso: &str, timeout: Duration) -> std::result::Result<Client, Error> {
        Ok(Client::connect(reads)?
            .flusso(flusso)?
            .fence_timeout(timeout))
    }

    #[tokio::test]
    async fn a_get_waits_until_applied_then_reads() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        let client = Client::connect(&base)?.flusso(&base)?;

        let found: Option<Doc> = client.after("0/10").get_one("users", "abc", 7).await?;
        assert!(found.is_none());
        assert_eq!(
            requests(&seen),
            vec![
                "GET /wait?position=0%2F10&until=applied&timeout_ms=T&index=users HTTP/1.1",
                "GET /users_abc/_doc/7 HTTP/1.1",
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_default_deadline_is_twenty_seconds() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        Client::connect(&base)?.flusso(&base)?.wait("0/10").await?;
        let asked = asked_timeouts(&seen);
        assert!(
            matches!(asked.as_slice(), [ms] if (19_500..=19_750).contains(ms)),
            "flusso is asked for 20 s less the margin for its answer: {asked:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_search_waits_until_searchable_on_the_configured_sink() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        let client = Client::connect(&base)?
            .flusso(&base)?
            .fence_sink("primary")
            .fence_timeout(Duration::from_millis(1500));

        Search::<Doc>::new("users", "abc")
            .count(&client.after("0/10"))
            .await?;
        assert_eq!(
            requests(&seen),
            vec![
                "GET /wait?position=0%2F10&until=searchable&timeout_ms=T&sink=primary&index=users HTTP/1.1",
                "POST /users_abc/_count HTTP/1.1",
            ]
        );
        let asked = asked_timeouts(&seen);
        assert!(
            matches!(asked.as_slice(), [ms] if (1_000..=1_250).contains(ms)),
            "{asked:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_fenced_client_waits_once_per_level() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        let client = Client::connect(&base)?.flusso(&base)?;
        let fresh = client.after("0/10");

        let _: Option<Doc> = fresh.get_one("users", "abc", 1).await?;
        let _: Option<Doc> = fresh.clone().get_one("users", "abc", 2).await?;
        Search::<Doc>::new("users", "abc").count(&fresh).await?;
        Search::<Doc>::new("users", "abc").count(&fresh).await?;
        let _: Option<Doc> = fresh.get_one("users", "abc", 3).await?;

        assert_eq!(
            waits(&seen),
            vec![
                "GET /wait?position=0%2F10&until=applied&timeout_ms=T&index=users HTTP/1.1",
                "GET /wait?position=0%2F10&until=searchable&timeout_ms=T&index=users HTTP/1.1",
            ],
            "searchable covers applied, and neither is asked twice"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_fenced_client_waits_once_per_level_and_index() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        let client = Client::connect(&base)?.flusso(&base)?;
        let fresh = client.after("0/10");

        let _: Option<Doc> = fresh.get_one("users", "abc", 1).await?;
        Search::<Doc>::new("orders", "def").count(&fresh).await?;
        Search::<Doc>::new("users", "abc").count(&fresh).await?;
        Search::<Doc>::new("orders", "def").count(&fresh).await?;
        let _: Option<Doc> = fresh.get_one("orders", "def", 2).await?;

        assert_eq!(
            waits(&seen),
            vec![
                "GET /wait?position=0%2F10&until=applied&timeout_ms=T&index=users HTTP/1.1",
                "GET /wait?position=0%2F10&until=searchable&timeout_ms=T&index=orders HTTP/1.1",
                "GET /wait?position=0%2F10&until=searchable&timeout_ms=T&index=users HTTP/1.1",
            ],
            "one index passing says nothing of another; searchable covers applied"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_combined_search_and_a_multi_search_wait_on_every_index_they_read() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        let client = Client::connect(&base)?.flusso(&base)?;

        let _ = crate::MultiSearch::<super::StoreItem>::new()
            .count(&client.after("0/10"))
            .await;
        let users = Search::<Doc>::new("users", "abc");
        let tags = Search::<Doc>::new("tags", "ghi");
        let _ = client.after("0/11").msearch((&users, &tags)).await;
        let _ = client
            .after("0/12")
            .msearch_all(&[
                Search::<Doc>::new("users", "abc"),
                Search::<Doc>::new("tags", "ghi"),
            ])
            .await;

        assert_eq!(
            waits(&seen),
            vec![
                "GET /wait?position=0%2F10&until=searchable&timeout_ms=T&index=users&index=orders HTTP/1.1",
                "GET /wait?position=0%2F11&until=searchable&timeout_ms=T&index=users&index=tags HTTP/1.1",
                "GET /wait?position=0%2F12&until=searchable&timeout_ms=T&index=users&index=tags HTTP/1.1",
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn wait_on_names_its_indexes_and_wait_names_none() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        let client = Client::connect(&base)?.flusso(&base)?;
        client.wait_on("0/10", &["users", "orders"]).await?;
        client.wait("0/10").await?;
        assert_eq!(
            waits(&seen),
            vec![
                "GET /wait?position=0%2F10&until=searchable&timeout_ms=T&index=users&index=orders HTTP/1.1",
                "GET /wait?position=0%2F10&until=searchable&timeout_ms=T HTTP/1.1",
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_unfenced_client_never_asks_flusso() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        let client = Client::connect(&base)?.flusso(&base)?;
        let _: Option<Doc> = client.get_one("users", "abc", 1).await?;
        assert_eq!(requests(&seen), vec!["GET /users_abc/_doc/1 HTTP/1.1"]);
        Ok(())
    }

    #[tokio::test]
    async fn a_timeout_fails_the_read_and_reads_nothing() -> Result {
        let (base, seen) = stub(&[Reply::Capped(Duration::from_secs(60))]).await?;
        let client = fenced(&base, &base, Duration::from_millis(300))?;

        let started = Instant::now();
        let error = client
            .after("0/10")
            .get_one::<Doc>("users", "abc", 7)
            .await
            .err()
            .ok_or("the read must fail")?;
        assert!(
            matches!(&error, Error::FenceTimeout { reached: Some(reached) } if reached == "0/8"),
            "{error}"
        );
        assert!(
            started.elapsed() <= Duration::from_millis(300),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            requests(&seen).len(),
            1,
            "one wait, the 408 arrived before the deadline, OpenSearch was never asked"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_restart_is_ridden_out() -> Result {
        // Refused for 300 ms, then two bare 503s (a 0.17 daemon starting),
        // then reached.
        let (base, seen) =
            stub_after(Duration::from_millis(300), &[STARTING, STARTING, REACHED]).await?;
        let reads = stub(&[REACHED]).await?;
        let client = fenced(&reads.0, &base, Duration::from_secs(5))?;

        let started = Instant::now();
        let found: Option<Doc> = client.after("0/10").get_one("users", "abc", 7).await?;
        assert!(found.is_none());
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(waits(&seen).len(), 3, "{:?}", requests(&seen));
        assert_eq!(requests(&reads.1), vec!["GET /users_abc/_doc/7 HTTP/1.1"]);
        Ok(())
    }

    /// A daemon still seeding or rebuilding the index answers `503` with the
    /// reason (#379): the fence asks again and passes once it is seeded.
    #[tokio::test]
    async fn a_rebuild_is_waited_out_and_never_read_as_reached() -> Result {
        const REBUILDING: Reply = Reply::Answer(
            503,
            "retry-after: 1\r\n",
            r#"{"error":"users on primary (rebuilding)","reason":"rebuilding","position":"0/20"}"#,
        );
        let (base, seen) = stub(&[REBUILDING, REACHED]).await?;
        fenced(&base, &base, Duration::from_secs(5))?
            .wait("0/10")
            .await?;
        assert_eq!(waits(&seen).len(), 2, "{:?}", requests(&seen));
        Ok(())
    }

    #[tokio::test]
    async fn a_connection_dropped_mid_wait_is_asked_again() -> Result {
        let (base, seen) = stub(&[Reply::DropAfter(Duration::from_millis(200)), REACHED]).await?;
        fenced(&base, &base, Duration::from_secs(5))?
            .wait("0/10")
            .await?;
        assert_eq!(waits(&seen).len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn a_gateway_answering_502_504_or_429_is_retried() -> Result {
        let (base, seen) = stub(&[
            Reply::Answer(502, "", "<html>Bad Gateway</html>"),
            Reply::Answer(504, "", ""),
            Reply::Answer(429, "", ""),
            Reply::Answer(503, "", ""),
            REACHED,
        ])
        .await?;
        fenced(&base, &base, Duration::from_secs(10))?
            .wait("0/10")
            .await?;
        assert_eq!(waits(&seen).len(), 5);
        Ok(())
    }

    #[tokio::test]
    async fn a_daemon_that_never_comes_back_fails_by_the_deadline() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        let closed = TcpListener::bind("127.0.0.1:0").await?;
        let dead = format!("http://{}", closed.local_addr()?);
        drop(closed);
        let client = fenced(&base, &dead, Duration::from_secs(1))?;

        let started = Instant::now();
        let error = client
            .after("0/10")
            .get_one::<Doc>("users", "abc", 7)
            .await
            .err()
            .ok_or("must fail")?;
        let elapsed = started.elapsed();

        assert!(
            matches!(&error, Error::FenceUnavailable { cause: UnavailableCause::Unreachable, reason } if reason.contains("unreachable")),
            "{error}"
        );
        assert!(
            elapsed >= Duration::from_millis(900) && elapsed <= Duration::from_millis(1100),
            "{elapsed:?}"
        );
        assert!(requests(&seen).is_empty(), "nothing was read");
        Ok(())
    }

    #[tokio::test]
    async fn a_peer_that_never_answers_fails_by_the_deadline() -> Result {
        let (base, _) = stub(&[Reply::Silent]).await?;
        let started = Instant::now();
        let error = fenced(&base, &base, Duration::from_secs(1))?
            .wait("0/10")
            .await
            .err()
            .ok_or("must fail")?;
        let elapsed = started.elapsed();
        assert!(
            matches!(&error, Error::FenceUnavailable { cause: UnavailableCause::Unreachable, reason } if reason.contains("in time")),
            "{error}"
        );
        assert!(elapsed <= Duration::from_millis(1100), "{elapsed:?}");
        Ok(())
    }

    #[tokio::test]
    async fn an_unready_daemon_names_its_cause() -> Result {
        for (reply, expected, text) in [
            (STARTING, UnavailableCause::Starting, "not live yet"),
            (STOPPING, UnavailableCause::Stopping, "flusso is stopping"),
            (
                Reply::Answer(
                    503,
                    "",
                    r#"{"error":"index t is rebuilding","reason":"rebuilding"}"#,
                ),
                UnavailableCause::Rebuilding,
                "index t is rebuilding",
            ),
            (
                Reply::Answer(
                    503,
                    "retry-after: 1\r\n",
                    r#"{"error":"users on primary (backfilling)","reason":"backfilling"}"#,
                ),
                UnavailableCause::Backfilling,
                "users on primary (backfilling)",
            ),
            (
                Reply::Answer(503, "", r#"{"error":"busy","reason":"moon phase"}"#),
                UnavailableCause::Unusable,
                "busy",
            ),
            (
                Reply::Answer(503, "", ""),
                UnavailableCause::Unreachable,
                "answered 503 Service Unavailable with no body",
            ),
        ] {
            let (base, seen) = stub(&[reply]).await?;
            let error = fenced(&base, &base, Duration::from_millis(300))?
                .wait_applied("0/10")
                .await
                .err()
                .ok_or("must fail")?;
            assert!(
                matches!(&error, Error::FenceUnavailable { cause, reason } if *cause == expected && reason == text),
                "{error}"
            );
            assert!(!waits(&seen).is_empty());
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_refusal_is_never_retried() -> Result {
        for (status, body) in [
            (400, r#"{"error":"invalid position"}"#),
            (404, r#"{"error":"unknown sink `audit`"}"#),
        ] {
            let (base, seen) = stub(&[Reply::Answer(status, "", body), REACHED]).await?;
            let error = Client::connect(&base)?
                .flusso(&base)?
                .wait("0/10")
                .await
                .err()
                .ok_or("must fail")?;
            assert!(
                matches!(&error, Error::FenceRefused { status: s, reason } if *s == status && body.contains(reason.as_str())),
                "{error}"
            );
            assert_eq!(waits(&seen).len(), 1, "{status} is not retried");
        }
        Ok(())
    }

    #[tokio::test]
    async fn an_immediate_408_is_not_hammered() -> Result {
        let (base, seen) = stub(&[Reply::Answer(
            408,
            "",
            r#"{"reached":false,"position":"0/8"}"#,
        )])
        .await?;
        let error = fenced(&base, &base, Duration::from_secs(1))?
            .wait("0/10")
            .await
            .err()
            .ok_or("must fail")?;
        assert!(matches!(error, Error::FenceTimeout { .. }), "{error}");
        let asked = waits(&seen).len();
        assert!(
            asked <= 6,
            "paced by the backoff, not hammered: {asked} requests in 1 s"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_refusal_whose_body_is_lost_stays_a_refusal() -> Result {
        for status in [400, 404] {
            let (base, seen) = stub(&[Reply::StatusThenDrop(status), REACHED]).await?;
            let error = fenced(&base, &base, Duration::from_secs(5))?
                .wait("0/10")
                .await
                .err()
                .ok_or("must fail")?;
            assert!(
                matches!(&error, Error::FenceRefused { status: s, reason } if *s == status && reason.contains("lost")),
                "{error}"
            );
            assert_eq!(waits(&seen).len(), 1, "{status} is not retried");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_redirect_loop_fails_at_once() -> Result {
        let (base, seen) = stub(&[Reply::Answer(302, "location: /wait?again=1\r\n", "")]).await?;
        let started = Instant::now();
        let error = fenced(&base, &base, Duration::from_secs(5))?
            .wait("0/10")
            .await
            .err()
            .ok_or("must fail")?;
        assert!(matches!(error, Error::FenceMisconfigured(_)), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        assert!(
            requests(&seen).len() <= 11,
            "one fence, one chain of redirects"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_certificate_the_client_refuses_fails_at_once() -> Result {
        let address = tls_stub().await?;
        let started = Instant::now();
        let error = fenced(
            "http://127.0.0.1:1",
            &format!("https://localhost:{}", address.port()),
            Duration::from_secs(5),
        )?
        .wait("0/10")
        .await
        .err()
        .ok_or("must fail")?;
        assert!(
            matches!(&error, Error::FenceMisconfigured(reason) if reason.contains("certificate")),
            "{error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        Ok(())
    }

    /// A TLS server presenting the repo's throwaway self-signed certificate,
    /// which no client trusts.
    async fn tls_stub() -> std::result::Result<std::net::SocketAddr, Box<dyn std::error::Error>> {
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};

        let certs = vec![CertificateDer::from_pem_slice(include_bytes!(
            "../tests/fixtures/tls/server.crt"
        ))?];
        let key =
            PrivateKeyDer::from_pem_slice(include_bytes!("../tests/fixtures/tls/server.key"))?;
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let _ = acceptor.accept(socket).await;
                });
            }
        });
        Ok(address)
    }

    #[tokio::test]
    async fn a_failed_fence_waits_again_and_a_late_success_counts_once() -> Result {
        let (base, seen) = stub(&[
            Reply::Answer(
                503,
                "retry-after: 10\r\n",
                r#"{"error":"stopping","reason":"stopping"}"#,
            ),
            STARTING,
            REACHED,
        ])
        .await?;
        let fresh = fenced(&base, &base, Duration::from_secs(2))?.after("0/10");

        assert!(fresh.get_one::<Doc>("users", "abc", 1).await.is_err());
        let _: Option<Doc> = fresh.get_one("users", "abc", 2).await?;
        let _: Option<Doc> = fresh.clone().get_one("users", "abc", 3).await?;

        assert_eq!(
            waits(&seen).len(),
            3,
            "the failure left applied unpassed; the success after one retry passed it: {:?}",
            requests(&seen)
        );
        Ok(())
    }

    #[tokio::test]
    async fn dropping_the_read_stops_asking() -> Result {
        let (base, seen) = stub(&[STARTING]).await?;
        let client = fenced(&base, &base, Duration::from_secs(30))?;

        let read = client.wait("0/10");
        assert!(
            tokio::time::timeout(Duration::from_millis(400), read)
                .await
                .is_err()
        );
        let asked = waits(&seen).len();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(waits(&seen).len(), asked, "nothing kept polling");
        Ok(())
    }

    #[tokio::test]
    async fn fencing_without_a_flusso_address_fails_at_once() -> Result {
        let (base, seen) = stub(&[REACHED]).await?;
        let error = Client::connect(&base)?
            .after("0/10")
            .get_one::<Doc>("users", "abc", 7)
            .await
            .err()
            .ok_or("must fail")?;
        assert!(matches!(error, Error::FenceMisconfigured(_)), "{error}");
        assert!(requests(&seen).is_empty(), "nothing was read");
        Ok(())
    }

    #[test]
    fn the_flusso_endpoint_must_be_an_http_url() {
        let client = Client::connect("http://localhost:9200");
        assert!(
            client
                .and_then(|client| client.flusso("ftp://flusso"))
                .is_err()
        );
    }
}

/// The fence's retry loop on paused time, with the request replaced by a
/// script: pacing, the deadline, jitter. Deterministic.
mod fence_pacing {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::time::Instant;

    use crate::fence::{Ask, Attempt, run};
    use crate::{Error, UnavailableCause};

    const SECOND: Duration = Duration::from_secs(1);

    fn unavailable(retry_after: Option<Duration>) -> Attempt {
        Attempt::Unavailable {
            cause: UnavailableCause::Stopping,
            reason: "stopping".to_owned(),
            retry_after,
        }
    }

    /// Run one fence of `timeout` whose every request answers `answer(ask)`
    /// at once; returns the outcome, when each request was made (from the
    /// start), and each ask.
    async fn fence(
        timeout: Duration,
        seed: Option<u64>,
        answer: impl Fn(Duration) -> Attempt,
    ) -> (crate::Result<()>, Vec<Duration>, Vec<Ask>, Duration) {
        let start = Instant::now();
        let asks = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&asks);
        let result = run(timeout, seed, |ask| {
            let at = start.elapsed();
            if let Ok(mut asks) = recorded.lock() {
                asks.push((at, ask));
                // On paused time a loop that never sleeps never ends: fail, don't hang.
                assert!(asks.len() <= 1_000, "the fence is spinning");
            }
            let attempt = answer(at);
            async move { Ok(attempt) }
        })
        .await;
        let elapsed = start.elapsed();
        let asks = asks.lock().map(|asks| asks.clone()).unwrap_or_default();
        (
            result,
            asks.iter().map(|(at, _)| *at).collect(),
            asks.iter().map(|(_, ask)| *ask).collect(),
            elapsed,
        )
    }

    /// Jitter never costs the last retry that fits: with `Retry-After: 1` and
    /// 1.3 s in all, the second ask is made whatever the seed draws.
    #[tokio::test(start_paused = true)]
    async fn jitter_never_drops_a_retry_that_fits() {
        for seed in 0..64 {
            let (_, at, _, elapsed) = fence(Duration::from_millis(1300), Some(seed), |_| {
                unavailable(Some(SECOND))
            })
            .await;
            assert!(at.len() >= 2, "seed {seed}: asked once only, at {at:?}");
            assert!(elapsed <= Duration::from_millis(1300), "seed {seed}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_408_that_comes_back_at_once_does_not_spin() {
        let (result, at, _, elapsed) = fence(SECOND, Some(1), |_| Attempt::TimedOut {
            reached: Some("0/8".to_owned()),
        })
        .await;
        assert!(
            matches!(result, Err(Error::FenceTimeout { .. })),
            "{result:?}"
        );
        assert!(at.len() <= 4, "paced by the backoff: {at:?}");
        assert!(elapsed <= SECOND);
    }

    #[tokio::test(start_paused = true)]
    async fn a_408_after_an_honest_wait_is_asked_again_at_once() {
        // flusso held the first request for 95% of what it was asked, then
        // answered 408 with time still left: no pause before the next ask.
        let start = Instant::now();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&asked);
        let result = run(Duration::from_secs(10), Some(1), |ask: Ask| {
            let first = recorded.lock().map(|mut asked| {
                asked.push(start.elapsed());
                asked.len() == 1
            });
            async move {
                if first.unwrap_or(false) {
                    tokio::time::sleep(ask.wait.mul_f64(0.95)).await;
                    Ok(Attempt::TimedOut { reached: None })
                } else {
                    Ok(Attempt::Reached)
                }
            }
        })
        .await;
        assert!(result.is_ok(), "{result:?}");
        let asked = asked.lock().map(|asked| asked.clone()).unwrap_or_default();
        let held = Duration::from_millis(9750).mul_f64(0.95);
        assert!(
            matches!(asked.as_slice(), [Duration::ZERO, again] if *again >= held && *again - held < Duration::from_millis(2)),
            "asked again as soon as the 408 came back (timers tick in milliseconds): {asked:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_zero_does_not_spin() {
        let (result, at, _, elapsed) =
            fence(SECOND, Some(1), |_| unavailable(Some(Duration::ZERO))).await;
        assert!(
            matches!(
                result,
                Err(Error::FenceUnavailable {
                    cause: UnavailableCause::Stopping,
                    ..
                })
            ),
            "{result:?}"
        );
        assert!(at.len() <= 4, "paced by the backoff: {at:?}");
        assert_eq!(elapsed, SECOND, "unavailable to the end");
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_sets_the_pause_and_jitter_never_goes_below_it() {
        let (_, at, _, _) = fence(Duration::from_secs(10), Some(7), |_| {
            unavailable(Some(SECOND))
        })
        .await;
        let gaps: Vec<Duration> = at
            .windows(2)
            .filter_map(|w| Some(*w.get(1)? - *w.first()?))
            .collect();
        assert!(gaps.len() >= 5, "{at:?}");
        assert!(
            gaps.iter().all(|gap| *gap >= SECOND && *gap <= SECOND * 3),
            "never below the hint; at most half again on the larger of it and the 2 s backoff: {gaps:?}"
        );
        assert!(
            gaps.windows(2).any(|w| w.first() != w.get(1)),
            "jittered: {gaps:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_retry_after_past_the_deadline_fails_at_once() {
        let (result, at, _, elapsed) = fence(Duration::from_secs(2), Some(1), |_| {
            unavailable(Some(Duration::from_secs(10)))
        })
        .await;
        assert!(
            matches!(result, Err(Error::FenceUnavailable { .. })),
            "{result:?}"
        );
        assert_eq!(at.len(), 1);
        assert_eq!(elapsed, Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn every_request_fits_the_deadline_and_asks_for_at_least_a_millisecond() {
        let timeout = Duration::from_millis(1234);
        let (_, at, asks, elapsed) = fence(timeout, Some(3), |_| unavailable(None)).await;
        assert!(asks.len() > 3);
        for (at, ask) in at.iter().zip(&asks) {
            assert!(ask.wait >= Duration::from_millis(1), "{ask:?}");
            assert!(
                ask.wait < ask.budget,
                "flusso answers before the request gives up: {ask:?}"
            );
            assert!(*at + ask.budget <= timeout, "{at:?} + {ask:?}");
        }
        assert_eq!(elapsed, timeout, "returns by the deadline");
    }

    #[tokio::test(start_paused = true)]
    async fn the_deadline_is_counted_once_across_capped_server_waits() {
        // A daemon whose own wait is capped at 250 ms (60 s in flusso).
        let timeout = SECOND;
        let start = Instant::now();
        let asks = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&asks);
        let result = run(timeout, Some(5), |ask: Ask| {
            if let Ok(mut asks) = recorded.lock() {
                asks.push(ask.wait);
            }
            async move {
                tokio::time::sleep(ask.wait.min(Duration::from_millis(250))).await;
                Ok(Attempt::TimedOut { reached: None })
            }
        })
        .await;
        let elapsed = start.elapsed();
        let asks = asks.lock().map(|asks| asks.clone()).unwrap_or_default();

        assert!(
            matches!(result, Err(Error::FenceTimeout { .. })),
            "{result:?}"
        );
        assert!(elapsed <= timeout, "{elapsed:?}");
        assert!(asks.len() >= 2, "{asks:?}");
        assert!(
            asks.windows(2).all(|w| w.get(1) < w.first()),
            "each request asks for what is left: {asks:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_never_answers_ends_at_the_deadline() {
        let start = Instant::now();
        let result = run(SECOND, Some(1), |ask: Ask| async move {
            tokio::time::sleep(ask.budget).await;
            Ok(Attempt::Unavailable {
                cause: UnavailableCause::Unreachable,
                reason: "flusso did not answer in time".to_owned(),
                retry_after: None,
            })
        })
        .await;
        assert!(
            matches!(result, Err(Error::FenceUnavailable { .. })),
            "{result:?}"
        );
        assert_eq!(start.elapsed(), SECOND);
    }

    /// The most requests in any 100 ms window among `clients` fences that
    /// lose flusso at the same instant, while it stays away for 6 s.
    async fn busiest_window(clients: u64, jitter: bool, retry_after: Option<Duration>) -> usize {
        let start = Instant::now();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fences = (0..clients).map(|client| {
            let seen = Arc::clone(&seen);
            async move {
                run(Duration::from_secs(6), jitter.then_some(client), |_| {
                    if let Ok(mut seen) = seen.lock() {
                        seen.push(start.elapsed());
                    }
                    async move { Ok(unavailable(retry_after)) }
                })
                .await
            }
        });
        futures::future::join_all(fences).await;
        let seen = seen.lock().map(|seen| seen.clone()).unwrap_or_default();
        let mut windows = std::collections::BTreeMap::<u128, usize>::new();
        for at in seen.iter().filter(|at| **at >= SECOND) {
            *windows.entry(at.as_millis() / 100).or_default() += 1;
        }
        windows.values().copied().max().unwrap_or(0)
    }

    #[tokio::test(start_paused = true)]
    async fn clients_that_lose_flusso_together_spread_their_retries() {
        let backoff = (
            busiest_window(500, false, None).await,
            busiest_window(500, true, None).await,
        );
        let hinted = (
            busiest_window(500, false, Some(SECOND)).await,
            busiest_window(500, true, Some(SECOND)).await,
        );
        assert_eq!(
            backoff.0, 500,
            "without jitter every client asks in the same window"
        );
        assert_eq!(hinted.0, 500, "and so with one Retry-After");
        assert!(backoff.1 <= 150, "{backoff:?}");
        assert!(hinted.1 <= 150, "{hinted:?}");
    }
}

/// `GeoPoint` reads every form a `geo` field reaches `_source` in (issue #307):
/// the two-column form writes `{lat, lon}`, a one-column field holds whatever
/// its `text`/`jsonb` column holds, which OpenSearch indexes as a point.
mod geo_point {
    use serde_json::{Value, json};

    use crate::GeoPoint;

    /// A format that is not self-describing (MessagePack, postcard, bincode):
    /// a struct is its fields in order, and `deserialize_any` is unsupported.
    struct Compact(Vec<f64>);

    impl<'de> serde::Deserializer<'de> for Compact {
        type Error = serde::de::value::Error;

        fn deserialize_any<V: serde::de::Visitor<'de>>(
            self,
            _: V,
        ) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("not self-describing"))
        }

        fn deserialize_struct<V: serde::de::Visitor<'de>>(
            self,
            _: &'static str,
            _: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, Self::Error> {
            visitor.visit_seq(serde::de::value::SeqDeserializer::new(self.0.into_iter()))
        }

        fn is_human_readable(&self) -> bool {
            false
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
            byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map
            enum identifier ignored_any
        }
    }

    #[test]
    fn a_compact_format_reads_the_fields_in_the_order_it_wrote_them() {
        use serde::Deserialize;

        let point = GeoPoint::deserialize(Compact(vec![1.5, 2.5])).unwrap();
        assert_eq!((point.lat, point.lon), (1.5, 2.5));
    }

    fn read(value: Value) -> GeoPoint {
        serde_json::from_value(value.clone())
            .unwrap_or_else(|error| panic!("{value} should read as a point: {error}"))
    }

    #[track_caller]
    fn assert_point(value: Value, lat: f64, lon: f64) {
        let point = read(value.clone());
        assert!(
            (point.lat - lat).abs() < 1e-6 && (point.lon - lon).abs() < 1e-6,
            "{value} read as lat {}, lon {}; expected lat {lat}, lon {lon}",
            point.lat,
            point.lon,
        );
    }

    #[track_caller]
    fn assert_rejected(value: Value) {
        if let Ok(point) = serde_json::from_value::<GeoPoint>(value.clone()) {
            panic!("{value} should be rejected, read as {point:?}");
        }
    }

    #[test]
    fn an_object_reads_lat_and_lon_by_name() {
        assert_point(json!({ "lat": 1.5, "lon": 2.5 }), 1.5, 2.5);
        assert_point(json!({ "lon": 2.5, "lat": 1.5 }), 1.5, 2.5);
        assert_point(json!({ "lat": "1.5", "lon": "2.5" }), 1.5, 2.5);
    }

    #[test]
    fn an_array_is_lon_then_lat() {
        assert_point(json!([2.5, 1.5]), 1.5, 2.5);
        assert_point(json!([2.5, 1.5, 7.0]), 1.5, 2.5);
        assert_point(json!([-74, 40]), 40.0, -74.0);
    }

    #[test]
    fn a_string_is_lat_then_lon() {
        assert_point(json!("1.5,2.5"), 1.5, 2.5);
        assert_point(json!(" 1.5 , 2.5 "), 1.5, 2.5);
        assert_point(json!("1.5,2.5,7"), 1.5, 2.5);
        assert_point(json!("1e0,2.5"), 1.0, 2.5);
    }

    #[test]
    fn a_geohash_reads_as_its_cells_south_west_corner() {
        assert_point(json!("s0"), 0.0, 0.0);
        assert_point(json!("u"), 45.0, 0.0);
        assert_point(json!("s00twy01mtw0"), 1.0, 1.0);
        assert_point(json!({ "geohash": "u" }), 45.0, 0.0);
    }

    #[test]
    fn a_wkt_point_is_lon_then_lat() {
        assert_point(json!("POINT (2.5 1.5)"), 1.5, 2.5);
        assert_point(json!("point(2.5 1.5 7)"), 1.5, 2.5);
        assert_point(json!(" POINT ( -74 40 ) "), 40.0, -74.0);
    }

    #[test]
    fn a_geojson_point_is_lon_then_lat() {
        assert_point(
            json!({ "type": "Point", "coordinates": [2.5, 1.5] }),
            1.5,
            2.5,
        );
        assert_point(
            json!({ "coordinates": [2.5, 1.5, 3], "type": "point" }),
            1.5,
            2.5,
        );
    }

    #[test]
    fn a_null_reads_as_none() {
        let point: Option<GeoPoint> = serde_json::from_value(Value::Null).unwrap();
        assert!(point.is_none());
    }

    #[test]
    fn out_of_range_coordinates_are_rejected() {
        assert_rejected(json!({ "lat": 91, "lon": 0 }));
        assert_rejected(json!({ "lat": 0, "lon": -181 }));
        assert_rejected(json!([200, 0]));
        assert_rejected(json!("1.5,200"));
        assert_rejected(json!("POINT (0 -90.5)"));
        assert_rejected(json!({ "type": "Point", "coordinates": [0, 95] }));
    }

    #[test]
    fn the_wrong_number_of_coordinates_is_rejected() {
        assert_rejected(json!([2.5]));
        assert_rejected(json!([]));
        assert_rejected(json!([2.5, 1.5, 7, 8]));
        assert_rejected(json!("1.5,2.5,7,8"));
        assert_rejected(json!("POINT (2.5)"));
        assert_rejected(json!({ "type": "Point", "coordinates": [2.5] }));
        assert_rejected(json!({ "lat": 1.5 }));
        assert_rejected(json!([[2.5, 1.5]]));
        assert_rejected(json!([{ "lat": 1.5, "lon": 2.5 }]));
    }

    #[test]
    fn non_numeric_coordinates_are_rejected() {
        assert_rejected(json!({ "lat": "north", "lon": 2.5 }));
        assert_rejected(json!({ "lat": null, "lon": 2.5 }));
        assert_rejected(json!(["2.5", "1.5"]));
        assert_rejected(json!([null, 1.5]));
        assert_rejected(json!("NaN,2.5"));
        assert_rejected(json!("1.5,east"));
        assert_rejected(json!({ "type": "Point", "coordinates": ["2.5", "1.5"] }));
        assert_rejected(json!(true));
        assert_rejected(json!(1.5));
    }

    #[test]
    fn what_opensearch_refuses_as_a_point_is_rejected() {
        assert_rejected(json!(""));
        assert_rejected(json!("S0"));
        assert_rejected(json!("sa"));
        assert_rejected(json!("POINT EMPTY"));
        assert_rejected(json!("POINT (2.5,1.5)"));
        assert_rejected(json!("MULTIPOINT (2.5 1.5)"));
        assert_rejected(json!({ "type": "LineString", "coordinates": [[2.5, 1.5], [3, 4]] }));
        assert_rejected(json!({ "geohash": "s0", "lat": 1 }));
    }

    #[test]
    fn an_object_ignores_keys_beside_lat_and_lon() {
        // A `#[serde(flatten)]` point is handed its siblings too.
        assert_point(json!({ "id": 7, "lat": 1.5, "lon": 2.5 }), 1.5, 2.5);
    }

    #[test]
    fn a_point_still_serializes_as_an_object() {
        assert_eq!(
            serde_json::to_value(GeoPoint::new(1.5, 2.5)).unwrap(),
            json!({ "lat": 1.5, "lon": 2.5 })
        );
    }
}

mod private_keys;
