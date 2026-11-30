//! `docs/src/query/overview.md`.
// ANCHOR: fragments
use flusso_query::{FlussoFragment, FlussoRoot};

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

// The page shows one block: these imports serve the search `built` makes,
// which the page shows between the client and the send.
#[allow(unused_imports)]
async fn end_to_end() -> crate::Fallible {
// ANCHOR: client
use flusso_query::{Client, FlussoRoot, Sortable};
use flusso_user_query::Orders;              // the generated scope for users.orders

let client = Client::connect("https://localhost:9200")?
    .basic_auth("admin", std::env::var("OS_PASSWORD")?);
// ANCHOR_END: client
let search = built();
// ANCHOR: send
let page = search.send(&client).await?;

for hit in page.hits {
    let user: &User = &hit.source;
}
// ANCHOR_END: send
    Ok(())
}

fn built() -> flusso_query::Search<User> {
use flusso_query::Sortable;
use flusso_user_query::Orders;
// ANCHOR: search
let search = User::query()
    .query(User::full_name().matches("ada lovelace"))       // text → analyzed
    .filter(User::email().eq("ada@example.com"))            // keyword → exact
    .filter(User::order_count().gte(5))                     // long → range
    .filter(User::account().tier().eq("gold"))              // object, chained
    .filter(User::orders().any(Orders::status().eq("delivered")))  // nested, lifted
    .sort(User::order_count().desc())
    .size(20);
// ANCHOR_END: search
search
}

/// Each line's comment, read off the request it builds: `matches` on text is
/// an analyzed `match`, `eq` on a keyword an exact `term`, `gte` on a long a
/// `range`, the object's field a chained path, the nested clause lifted to
/// `orders`.
#[test]
fn each_clause_renders_as_its_comment_says() {
    assert_eq!(
        built().body(),
        serde_json::json!({
            "query": { "bool": {
                "must": [{ "match": { "fullName": "ada lovelace" } }],
                "filter": [
                    { "term": { "email": "ada@example.com" } },
                    { "range": { "orderCount": { "gte": 5 } } },
                    { "term": { "account.tier": "gold" } },
                    { "nested": { "path": "orders", "query": { "term": { "orders.status": "delivered" } } } },
                ],
            } },
            "sort": [{ "orderCount": { "order": "desc" } }],
            "size": 20,
        })
    );
}
