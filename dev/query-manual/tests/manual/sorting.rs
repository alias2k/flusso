//! `docs/src/query/sorting.md`.
use flusso_query::{Client, FlussoRoot, GeoPoint, Result, Search, SortBuilder, SortOrder, Sortable};

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

fn tuned() -> Search<User> {
// ANCHOR: tuning
User::query()
    .sort(User::created_at().desc().missing_first())
    .sort(User::full_name().asc())
// ANCHOR_END: tuning
}

struct Params {
    order: Option<SortOrder>,
    center: Option<GeoPoint>,
    q: Option<String>,
}

async fn search(client: Client, params: Params) -> Result<()> {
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
