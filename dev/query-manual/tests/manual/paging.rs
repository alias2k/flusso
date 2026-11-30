//! `docs/src/query/paging.md`.
use flusso_query::{Client, FlussoRoot, Hit, PageCursor, Sortable};

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

fn export(hits: &[Hit<User>]) {}

async fn walk(client: Client) -> crate::Fallible {
// ANCHOR: cursor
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
