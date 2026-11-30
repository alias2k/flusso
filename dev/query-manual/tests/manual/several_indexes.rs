//! `docs/src/query/several-indexes.md`.
use flusso_query::{Client, FlussoRoot};
use serde_json::json;

use crate::stub::{find, stub};

#[derive(Debug, serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

#[derive(Debug, serde::Deserialize, FlussoRoot)]
#[flusso(index = "orders")]
struct Order {
    id: i32,
}

async fn msearch(client: Client, q: String) -> crate::Fallible {
// ANCHOR: msearch
let users_q  = User::query().query(User::full_name().matches(&q)).size(10);
let orders_q = Order::query().filter(Order::status().eq("open")).size(5);

let (users, orders) = client.msearch((&users_q, &orders_q)).await?;
// ANCHOR_END: msearch
    Ok(())
}

async fn blended(client: Client) -> crate::Fallible {
// ANCHOR: blended
use flusso_query::{multi_match, FlussoMultiDocument};

#[derive(Debug, FlussoMultiDocument)]
enum StoreItem {
    User(User),
    Order(Order),
}

let page = StoreItem::query()
    .query(multi_match("ada", [User::full_name(), Order::customer_name()]))
    .size(20)
    .send(&client)
    .await?;

for hit in page.hits {
    match hit.source {
        StoreItem::User(u) => { /* … */ }
        StoreItem::Order(o) => { /* … */ }
    }
}
// ANCHOR_END: blended
    Ok(())
}

/// One round trip; each slot keeps its own query and size.
#[tokio::test]
async fn several_searches_go_in_one_msearch_each_with_its_own_size() {
    let (client, sent) = stub().await;
    msearch(client, "ada".to_owned()).await.unwrap();
    let request = sent.only();
    assert!(request.line.contains("/_msearch"), "{}", request.line);
    let lines = request.lines();
    assert_eq!(lines.len(), 4);
    assert!(lines[0]["index"].as_str().unwrap().starts_with("users_"));
    assert_eq!(lines[1]["size"], json!(10));
    assert_eq!(lines[1]["query"], json!({ "bool": { "must": [{ "match": { "fullName": "ada" } }] } }));
    assert!(lines[2]["index"].as_str().unwrap().starts_with("orders_"));
    assert_eq!(lines[3]["size"], json!(5));
    assert_eq!(lines[3]["query"], json!({ "bool": { "filter": [{ "term": { "status": "open" } }] } }));
}

/// One query over both indexes, ranked as one list.
#[tokio::test]
async fn a_blended_search_queries_every_index_of_the_union_at_once() {
    let (client, sent) = stub().await;
    blended(client).await.unwrap();
    let request = sent.only();
    assert!(request.line.contains("/users_") && request.line.contains(",orders_"), "{}", request.line);
    let body = request.json();
    assert_eq!(body["size"], json!(20));
    let multi_match = find(&body, "multi_match");
    assert_eq!(multi_match.len(), 1, "{body}");
    assert_eq!(multi_match[0], &json!({ "query": "ada", "fields": ["fullName", "customerName"] }));
}
