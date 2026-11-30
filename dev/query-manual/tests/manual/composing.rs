//! `docs/src/query/composing.md`. The page says `.and()`/`.or()` on a builder
//! need `use flusso_query::AsQuery;`, so its blocks leave that import out.
use flusso_query::{AsQuery, Client, FlussoRoot};
use serde_json::json;

use crate::stub::stub;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

async fn two_styles(client: Client) -> crate::Fallible {
// ANCHOR: styles
use flusso_user_query::Orders;

// Combinator style.
let q = User::email().eq("ada@example.com")
    .and(User::order_count().gte(5))
    .and(User::orders().any(Orders::status().eq("delivered").and(Orders::total().gt(0))));
User::query().query(q).send(&client).await?;

// Clause style.
User::query()
    .query(User::full_name().matches("ada"))         // scored (must)
    .filter(User::order_count().gte(5))              // cached, no score
    .must_not(User::email().prefix("test-"))
    .should(User::orders().any(Orders::status().eq("delivered")))
    .send(&client)
    .await?;
// ANCHOR_END: styles
    Ok(())
}

struct Params {
    email: Option<String>,
    min_orders: Option<i64>,
}

async fn optional_filters(client: Client, params: Params) -> crate::Fallible {
// ANCHOR: optional
User::query()
    .filter(params.email.map(|e| User::email().eq(e)))
    .filter(params.min_orders.map(|n| User::order_count().gte(n)))
    .send(&client).await?;
// ANCHOR_END: optional
    Ok(())
}

async fn options(client: Client) -> crate::Fallible {
// ANCHOR: options
use flusso_query::Fuzziness;

User::query()
    .should(User::full_name().matches("acme").boost(2.0))
    .should(User::full_name().keyword().wildcard("*acme*").case_insensitive())
    .should(User::full_name().matches("acme").fuzziness(Fuzziness::Auto))
    .min_should_match(1)
    .send(&client).await?;
// ANCHOR_END: options
    Ok(())
}

async fn values(client: Client) -> crate::Fallible {
// ANCHOR: values
use flusso_query::Search;

fn busy_users() -> Search<User> {
    User::query().filter(User::order_count().gte(5))
}
let page = busy_users().send(&client).await?;
let next = busy_users().from(20).send(&client).await?;
// ANCHOR_END: values
    Ok(())
}

/// Both styles: the combinator ANDs its three clauses, the nested one ANDing
/// its own two; the clause style puts each clause in the bool slot the page's
/// table names.
#[tokio::test]
async fn each_clause_lands_in_its_bool_slot() {
    let (client, sent) = stub().await;
    two_styles(client).await.unwrap();
    let all = sent.all();
    assert_eq!(all.len(), 2);
    assert_eq!(
        all[0].json()["query"],
        json!({ "bool": { "must": [{ "bool": { "must": [
            { "term": { "email": "ada@example.com" } },
            { "range": { "orderCount": { "gte": 5 } } },
            { "nested": { "path": "orders", "query": { "bool": { "must": [
                { "term": { "orders.status": "delivered" } },
                { "range": { "orders.total": { "gt": 0 } } },
            ] } } } },
        ] } }] } })
    );
    assert_eq!(
        all[1].json()["query"],
        json!({ "bool": {
            "must": [{ "match": { "fullName": "ada" } }],
            "filter": [{ "range": { "orderCount": { "gte": 5 } } }],
            "must_not": [{ "prefix": { "email": "test-" } }],
            "should": [{ "nested": { "path": "orders", "query": { "term": { "orders.status": "delivered" } } } }],
        } })
    );
}

/// "`None` contributes nothing"; a value filters exactly, a count from below.
#[tokio::test]
async fn an_absent_optional_filter_adds_nothing_to_the_query() {
    let (client, sent) = stub().await;
    let none = Params { email: None, min_orders: None };
    optional_filters(client, none).await.unwrap();
    assert_eq!(sent.only().json(), User::query().body());

    let (client, sent) = stub().await;
    let both = Params { email: Some("ada@example.com".to_owned()), min_orders: Some(5) };
    optional_filters(client, both).await.unwrap();
    assert_eq!(
        sent.only().json()["query"],
        json!({ "bool": { "filter": [
            { "term": { "email": "ada@example.com" } },
            { "range": { "orderCount": { "gte": 5 } } },
        ] } })
    );
}

/// Each option lands on its own query, and `min_should_match` makes the
/// `should` group a constraint.
#[tokio::test]
async fn each_option_lands_on_its_own_query() {
    let (client, sent) = stub().await;
    options(client).await.unwrap();
    assert_eq!(
        sent.only().json()["query"],
        json!({ "bool": {
            "should": [
                { "match": { "fullName": { "query": "acme", "boost": 2.0 } } },
                { "wildcard": { "fullName.keyword": { "value": "*acme*", "case_insensitive": true } } },
                { "match": { "fullName": { "query": "acme", "fuzziness": "AUTO" } } },
            ],
            "minimum_should_match": 1,
        } })
    );
}

/// A `Search` is a value: the same helper runs twice, the second paged on.
#[tokio::test]
async fn a_search_built_in_a_helper_runs_twice() {
    let (client, sent) = stub().await;
    values(client).await.unwrap();
    let all = sent.all();
    assert_eq!(all.len(), 2);
    let busy = json!({ "bool": { "filter": [{ "range": { "orderCount": { "gte": 5 } } }] } });
    let (first, second) = (all[0].json(), all[1].json());
    assert_eq!(first["query"], busy);
    assert_eq!(second["query"], busy);
    assert_eq!(first.get("from"), None);
    assert_eq!(second["from"], json!(20));
}
