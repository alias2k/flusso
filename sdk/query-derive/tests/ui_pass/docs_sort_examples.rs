//! The `SortBuilder` example of the query manual (`docs/src/query/sorting.md`,
//! "SortBuilder", included from here by anchor) compiles against the
//! fixture's `users` index; `main` builds the search and never sends it.
//! `boundary.rs`'s `the_docs_sort_example_is_the_tested_one` keeps the page
//! including it.
use flusso_query::{Client, FlussoRoot, GeoPoint, Result, SortBuilder, SortOrder, Sortable};

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

struct Params {
    order: Option<SortOrder>,
    center: Option<GeoPoint>,
    q: Option<String>,
}

async fn search(client: Client, params: Params) -> Result<()> {
// docs/src/query/sorting.md includes this by anchor, flush left: mdBook keeps
// the indentation of included lines.
// ANCHOR: builder
let sorts = SortBuilder::new()
    .by(User::created_at(), params.order)        // Option<dir> skips itself
    .near(User::location(), params.center)       // optional geo distance
    .score_if(params.q.is_some())
    .tiebreak(User::id())
    .or_default(User::created_at().desc())
    .build();

User::query().sorts(sorts).send(&client).await?;
// ANCHOR_END: builder
    Ok(())
}

fn main() {
    let params = Params { order: None, center: None, q: None };
    let client = Client::connect("http://localhost:9200").unwrap();
    drop(search(client, params));
}
