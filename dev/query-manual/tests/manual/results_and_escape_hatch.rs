//! `docs/src/query/results-and-escape-hatch.md`. Its block showing the
//! response types is on the guard's allow-list.
use flusso_query::{Client, FlussoRoot, SearchResponse};

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

async fn raw(client: Client) -> crate::Fallible {
// ANCHOR: raw
let page: SearchResponse<User> = User::query()
    .raw(serde_json::json!({
        "knn": { "embedding": { "vector": [/* … */], "k": 10 } }
    }))
    .send(&client)
    .await?;
// ANCHOR_END: raw
    Ok(())
}
