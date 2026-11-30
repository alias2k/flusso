//! `docs/src/query/composing.md`.
use flusso_query::{AsQuery, Client, FlussoRoot, Fuzziness, Search};

#[derive(Clone, serde::Deserialize, FlussoRoot)]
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
fn busy_users() -> Search<User> {
    User::query().filter(User::order_count().gte(5))
}
let page = busy_users().send(&client).await?;
let next = busy_users().from(20).send(&client).await?;
// ANCHOR_END: values
    Ok(())
}
