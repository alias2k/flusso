//! `docs/src/query/paging.md`.
use flusso_query::{Client, FlussoRoot, Hit};
use serde_json::json;

use crate::stub::stub;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

fn export(hits: &[Hit<User>]) {}

async fn walk(client: Client) -> crate::Fallible {
// ANCHOR: cursor
use flusso_query::{PageCursor, Sortable};

let mut cursor: Option<PageCursor> = None;
loop {
    let page = User::query()
        .filter(User::active().eq(true))
        .sort(User::created_at().desc())
        .size(500)
        .cursor(cursor)
        .send(&client)
        .await?;
    export(&page.hits);
    match page.next {
        Some(next) => cursor = Some(next),
        None => break,
    }
}
// ANCHOR_END: cursor
    Ok(())
}

/// "A cursor search appends `_id` ascending … unless the sort already holds
/// it", and the last page's `next` is `None`, which ends the loop.
#[tokio::test]
async fn a_cursor_walk_makes_its_sort_total_with_the_id_and_ends_on_the_last_page() {
    let (client, sent) = stub().await;
    walk(client).await.unwrap();
    let body = sent.only().json();
    assert_eq!(body["query"], json!({ "bool": { "filter": [{ "term": { "active": true } }] } }));
    assert_eq!(
        body["sort"],
        json!([{ "createdAt": { "order": "desc" } }, { "_id": { "order": "asc" } }])
    );
    assert_eq!(body["size"], json!(500));
}
