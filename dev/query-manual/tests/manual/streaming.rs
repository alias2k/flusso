//! `docs/src/query/streaming.md`.
use flusso_query::{Client, FlussoRoot, PageCursor, Sortable};

#[derive(serde::Serialize, serde::Deserialize, FlussoRoot)]
#[flusso(index = "orders")]
struct Order {
    status: String,
}

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

fn export(order: Order) {}

async fn terminals(client: Client) -> crate::Fallible {
// ANCHOR: terminals
use futures::TryStreamExt;

let mut hits = Order::query()
    .filter(Order::status().eq("delivered"))
    .size(500)
    .cursor(None)
    .hits(&client);
while let Some(hit) = hits.try_next().await? {
    export(hit.source);
}
// ANCHOR_END: terminals
    Ok(())
}

mod http {
use axum::extract::State;
use flusso_query::{Client, FlussoRoot};

use super::Order;

// ANCHOR: http
use axum::body::Body;
use axum::http::header;
use axum::response::IntoResponse;
use axum::BoxError;
use futures::StreamExt;

async fn export(State(client): State<Client>) -> impl IntoResponse {
    let walk = Order::query()
        .size(500)
        .cursor(None)
        .point_in_time() // one consistent copy, however long the download takes
        .hits(&client);
    let lines = walk.map(|hit| -> Result<Vec<u8>, BoxError> {
        let mut line = serde_json::to_vec(&hit?.source)?;
        line.push(b'\n');
        Ok(line)
    });
    ([(header::CONTENT_TYPE, "application/x-ndjson")], Body::from_stream(lines))
}
// ANCHOR_END: http

/// The recipe is a handler axum accepts.
fn route(client: Client) -> axum::Router {
    axum::Router::new()
        .route("/orders/export", axum::routing::get(export))
        .with_state(client)
}
}

fn load_checkpoint() -> crate::Fallible<Option<String>> {
    Ok(None)
}

async fn process(hits: &[flusso_query::Hit<User>]) -> crate::Fallible {
    Ok(())
}

fn save_checkpoint(token: &str) -> crate::Fallible {
    Ok(())
}

fn mark_done() -> crate::Fallible {
    Ok(())
}

async fn batch_job(client: Client) -> crate::Fallible {
// ANCHOR: batch
use futures::TryStreamExt;

let start = load_checkpoint()?.map(|token| token.parse::<PageCursor>()).transpose()?;
let mut pages = User::query()
    .sort(User::created_at().asc()) // stable: a live walk must not sort on a value that changes
    .size(1000)
    .cursor(start)
    .pages(&client);
while let Some(page) = pages.try_next().await? {
    process(&page.hits).await?;
    match pages.cursor() {
        Some(next) => save_checkpoint(&next.to_string())?,
        None => mark_done()?, // the last page: a re-run must not start over
    }
}
// ANCHOR_END: batch
    Ok(())
}
