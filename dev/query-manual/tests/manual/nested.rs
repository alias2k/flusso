//! `docs/src/query/nested.md`.
use flusso_query::{Client, FlussoFragment, FlussoRoot};
use serde_json::json;

use crate::stub::{find, stub};

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    orders: Vec<Order>,
}

#[derive(serde::Deserialize, FlussoFragment)]
struct Order {
    status: String,
}

// ANCHOR: scope
use flusso_query::{AsQuery, Query};
use flusso_user_query::Orders;

fn big_delivered() -> Query<Orders> {
    Orders::status().eq("delivered").and(Orders::total().gt(100))
}
// ANCHOR_END: scope

async fn filter_by(client: Client) -> crate::Fallible {
// ANCHOR: by
let q = User::email().eq("ada@example.com")
    .and(User::orders().any(big_delivered()));
User::query().filter(q).send(&client).await?;
// ANCHOR_END: by
    Ok(())
}

async fn filter_of(client: Client) -> crate::Fallible {
// ANCHOR: of
use flusso_query::Sortable;

let page = User::query()
    .filter(User::orders().any(Orders::status().eq("delivered")))     // by
    .filter_nested(                                                   // of
        User::orders()
            .matching(Orders::status().eq("delivered"))
            .sort(Orders::placed_at().desc())
            .size(5),
    )
    .send(&client).await?;

for hit in &page.hits {
    for order in &hit.source.orders {   // delivered, newest first, at most 5
    }
}
// ANCHOR_END: of
    Ok(())
}

/// "`User::orders().any(child)` … returns a `Query<Root>`, a nested clause at
/// the `orders` path."
#[tokio::test]
async fn a_lifted_child_query_is_a_nested_clause_at_the_orders_path() {
    let (client, sent) = stub().await;
    filter_by(client).await.unwrap();
    assert_eq!(
        sent.only().json()["query"],
        json!({ "bool": { "filter": [{ "bool": { "must": [
            { "term": { "email": "ada@example.com" } },
            { "nested": { "path": "orders", "query": { "bool": { "must": [
                { "term": { "orders.status": "delivered" } },
                { "range": { "orders.total": { "gt": 100 } } },
            ] } } } },
        ] } }] } })
    );
}

/// `filter_nested` asks for the matching orders through `inner_hits`, newest
/// first, at most five.
#[tokio::test]
async fn filter_nested_asks_for_the_matching_children_through_inner_hits() {
    let (client, sent) = stub().await;
    filter_of(client).await.unwrap();
    let body = sent.only().json();
    let delivered = json!({ "term": { "orders.status": "delivered" } });
    let nested = find(&body, "nested");
    assert_eq!(nested.len(), 2, "{body}");
    assert_eq!(nested[0], &json!({ "path": "orders", "query": delivered }));
    assert_eq!(nested[1]["path"], json!("orders"));
    assert_eq!(nested[1]["query"], delivered);
    assert_eq!(nested[1]["inner_hits"]["size"], json!(5));
    assert_eq!(nested[1]["inner_hits"]["sort"], json!([{ "orders.placedAt": { "order": "desc" } }]));
}
