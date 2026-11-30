//! The `flusso-query` README's Rust blocks (`sdk/query/README.md`, the
//! crate's crates.io landing page), each kept equal to an anchor here by
//! `pages::every_repeated_example_is_the_tested_one`.

// ANCHOR: query
use flusso_query::{Client, FlussoFragment, FlussoRoot, Sortable};
use flusso_user_query::Orders;                      // the generated scope for users.orders

#[derive(Debug, serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]                          // the only input
struct User {
    id: i32,
    email: String,                                  // keyword, required → String
    #[serde(rename = "fullName")]
    full_name: Option<String>,                      // text, nullable → Option
    orders: Vec<Order>,                             // has_many → Vec
    #[serde(rename = "orderCount")]
    order_count: i64,                               // count → long
}

#[derive(Debug, serde::Deserialize, FlussoFragment)]
struct Order { status: String, total: f64 }

async fn busy_ada(client: &Client) -> anyhow::Result<()> {
    let page = User::query()
        .query(User::full_name().matches("ada"))                    // text → analyzed
        .filter(User::email().eq("ada@example.com"))                // keyword → exact
        .filter(User::order_count().gte(5))                         // long → range
        .filter(User::orders().any(Orders::status().eq("delivered")))  // nested, lifted
        .sort(User::order_count().desc())
        .size(20)
        .send(client)
        .await?;
    for hit in page.hits {
        println!("{} ({} orders)", hit.source.email, hit.source.order_count);
    }
    Ok(())
}
// ANCHOR_END: query

mod read_time {
use flusso_query::chrono::{DateTime, Utc};
use flusso_query::rules::Rules;
use flusso_query::{FlussoRoot, FlussoValue, Sortable};

#[derive(Clone)]
pub(super) struct Viewing {
    pub(super) now: DateTime<Utc>,
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize, FlussoValue)]
#[serde(rename_all = "lowercase")]
#[flusso(keyword)]
enum ContractState {
    Draft,
    Active,
    Closed,
}

pub(super) fn example(cx: Viewing) -> impl std::fmt::Debug {
// ANCHOR: read_time
#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "contracts", context = Viewing)]
struct Contract {
    id: String,
    #[flusso(rules = visible_state)]
    state: ContractState,
}

fn visible_state(cx: &Viewing) -> Rules<ContractState> {
    let doc = Contract::doc();
    Rules::when(doc.signed_at().missing()).then(ContractState::Draft)
        .when(doc.ends_at().lt(cx.now)).then(ContractState::Closed)
        .otherwise(doc.state())
}

Contract::query(&cx)
    .filter(Contract::state(&cx).eq(ContractState::Closed))
    .sort(Contract::state(&cx).asc())
// ANCHOR_END: read_time
}
}

struct Params {
    cursor: Option<flusso_query::PageCursor>,
}

async fn paging(client: &Client, params: Params) -> crate::Fallible {
// ANCHOR: paging
let page = User::query().size(50).cursor(params.cursor).send(client).await?;
// page.next: Option<PageCursor> — an opaque string; send it back for the next page
// ANCHOR_END: paging
    Ok(())
}

async fn fence<C>(mut conn: C, id: i32) -> crate::Fallible
where
    C: diesel_async::AsyncConnection<Backend = diesel::pg::Pg> + Send,
{
// ANCHOR: fence
let client = Client::connect("https://opensearch:9200")?.flusso("http://flusso:9464")?;

let position = flusso_query::position::diesel_async::current(&mut conn).await?;
let user = User::get(&client.after(&position), id).await?;
// ANCHOR_END: fence
    Ok(())
}
