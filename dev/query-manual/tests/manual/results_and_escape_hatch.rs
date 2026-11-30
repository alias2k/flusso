//! `docs/src/query/results-and-escape-hatch.md`. Its block showing the
//! response types is on the guard's allow-list; [`response_types`] keeps it
//! honest.
use flusso_query::{Client, FlussoRoot, Hit, PageCursor, SearchResponse, ShardStats};
use serde_json::json;

use crate::stub::stub;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

async fn raw(client: Client) -> crate::Fallible {
// ANCHOR: raw
use flusso_query::SearchResponse;

let page: SearchResponse<User> = User::query()
    .raw(serde_json::json!({
        "knn": { "embedding": { "vector": [/* … */], "k": 10 } }
    }))
    .send(&client)
    .await?;
// ANCHOR_END: raw
    Ok(())
}

/// The page's `SearchResponse` and `Hit` blocks list exactly these fields:
/// a field added or removed fails this build. Change the page with it.
fn response_types(page: SearchResponse<User>) {
    let SearchResponse {
        total,
        max_score,
        hits,
        took,
        timed_out,
        shards,
        next,
    } = page;
    let _: (u64, Option<f32>, std::time::Duration, bool, ShardStats, Option<PageCursor>) =
        (total, max_score, took, timed_out, shards, next);
    for hit in hits {
        let Hit { id, score, sort, source } = hit;
        let _: (String, f32, Vec<serde_json::Value>, User) = (id, score, sort, source);
    }
}

/// "`raw` takes OpenSearch query DSL verbatim."
#[tokio::test]
async fn raw_dsl_is_sent_as_written() {
    let (client, sent) = stub().await;
    raw(client).await.unwrap();
    assert_eq!(
        sent.only().json()["query"],
        json!({ "knn": { "embedding": { "vector": [], "k": 10 } } })
    );
}
