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

use flusso_user_query::Orders;

async fn two_styles(client: Client) -> crate::Fallible {
// ANCHOR: styles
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

/// The clause style puts each clause in the bool slot the page's table names.
#[tokio::test]
async fn each_clause_lands_in_its_bool_slot() {
    let (client, sent) = stub().await;
    two_styles(client).await.unwrap();
    let all = sent.all();
    assert_eq!(all.len(), 2);
    let clauses = &all[1].json()["query"]["bool"];
    for slot in ["must", "filter", "must_not", "should"] {
        assert_eq!(clauses[slot].as_array().map(Vec::len), Some(1), "{slot}: {clauses}");
    }
    assert_eq!(clauses["must_not"][0], json!({ "prefix": { "email": "test-" } }));
}

/// "`None` contributes nothing."
#[tokio::test]
async fn an_absent_optional_filter_adds_nothing_to_the_query() {
    let (client, sent) = stub().await;
    let none = Params { email: None, min_orders: None };
    optional_filters(client.clone(), none).await.unwrap();
    assert_eq!(sent.only().json(), User::query().body());

    let (client, sent) = stub().await;
    let both = Params { email: Some("ada@example.com".to_owned()), min_orders: Some(5) };
    optional_filters(client, both).await.unwrap();
    assert_eq!(sent.only().json()["query"]["bool"]["filter"].as_array().map(Vec::len), Some(2));
}

/// Each option lands on its own query, and `min_should_match` makes the
/// `should` group a constraint.
#[tokio::test]
async fn each_option_lands_on_its_own_query() {
    let (client, sent) = stub().await;
    options(client).await.unwrap();
    let clauses = &sent.only().json()["query"]["bool"];
    assert_eq!(clauses["minimum_should_match"], json!(1));
    assert_eq!(clauses["should"][0], json!({ "match": { "fullName": { "query": "acme", "boost": 2.0 } } }));
    assert_eq!(
        clauses["should"][1],
        json!({ "wildcard": { "fullName.keyword": { "value": "*acme*", "case_insensitive": true } } })
    );
    assert_eq!(
        clauses["should"][2],
        json!({ "match": { "fullName": { "query": "acme", "fuzziness": "AUTO" } } })
    );
}

/// A `Search` is a value: the same helper runs twice, the second paged on.
#[tokio::test]
async fn a_search_built_in_a_helper_runs_twice() {
    let (client, sent) = stub().await;
    values(client).await.unwrap();
    let all = sent.all();
    assert_eq!(all.len(), 2);
    let (first, second) = (all[0].json(), all[1].json());
    assert_eq!(first["query"], second["query"]);
    assert_eq!(first.get("from"), None);
    assert_eq!(second["from"], json!(20));
}
