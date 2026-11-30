//! `docs/src/query/nested.md`.
use flusso_query::{AsQuery, Client, FlussoFragment, FlussoRoot, Query, Sortable};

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
