//! `docs/src/query/several-indexes.md`.
use flusso_query::{Client, FlussoMultiDocument, FlussoRoot, multi_match};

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
