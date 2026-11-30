//! `docs/src/query/overview.md`.
use flusso_query::{FlussoFragment, FlussoRoot};

// ANCHOR: fragments
#[derive(serde::Deserialize, FlussoFragment)]
struct Address { city: String, zip: Option<String> }

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
#[serde(rename_all = "camelCase")]
struct User {
    billing_address:  Address,     // checked against users.billingAddress
    shipping_address: Address,     // checked against users.shippingAddress
}
// ANCHOR_END: fragments

async fn end_to_end() -> crate::Fallible {
// ANCHOR: query
use flusso_query::{Client, FlussoRoot, Sortable};
use flusso_user_query::Orders;              // the generated scope for users.orders

let client = Client::connect("https://localhost:9200")?
    .basic_auth("admin", std::env::var("OS_PASSWORD")?);

let page = User::query()
    .query(User::full_name().matches("ada lovelace"))       // text → analyzed
    .filter(User::email().eq("ada@example.com"))            // keyword → exact
    .filter(User::order_count().gte(5))                     // long → range
    .filter(User::account().tier().eq("gold"))              // object, chained
    .filter(User::orders().any(Orders::status().eq("delivered")))  // nested, lifted
    .sort(User::order_count().desc())
    .size(20)
    .send(&client)
    .await?;

for hit in page.hits {
    let user: &User = &hit.source;
}
// ANCHOR_END: query
    Ok(())
}
