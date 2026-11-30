//! `docs/src/query/streaming.md`.
use std::sync::atomic::{AtomicBool, Ordering};

use flusso_query::{Client, FlussoRoot};
use serde_json::json;

use crate::stub::stub;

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
use super::Order;

// ANCHOR: http
use axum::body::Body;
use axum::extract::State;
use axum::http::header;
use axum::response::IntoResponse;
use axum::BoxError;
use flusso_query::{Client, FlussoRoot};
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
pub(super) fn route(client: Client) -> axum::Router {
    axum::Router::new()
        .route("/orders/export", axum::routing::get(export))
        .with_state(client)
}

pub(super) async fn respond(client: Client) -> axum::response::Response {
    export(State(client)).await.into_response()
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

static MARKED_DONE: AtomicBool = AtomicBool::new(false);

fn mark_done() -> crate::Fallible {
    MARKED_DONE.store(true, Ordering::SeqCst);
    Ok(())
}

async fn batch_job(client: Client) -> crate::Fallible {
// ANCHOR: batch
use flusso_query::{PageCursor, Sortable};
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

/// A walk with no sort keeps relevance order, then the tiebreak (Paging), and
/// asks for pages of the size it was given.
#[tokio::test]
async fn an_unsorted_walk_pages_by_relevance_then_id() {
    let (client, sent) = stub().await;
    terminals(client).await.unwrap();
    let body = sent.only().json();
    assert_eq!(body["query"], json!({ "bool": { "filter": [{ "term": { "status": "delivered" } }] } }));
    assert_eq!(body["size"], json!(500));
    assert_eq!(
        body["sort"],
        json!([{ "_score": { "order": "desc" } }, { "_id": { "order": "asc" } }])
    );
}

/// The export answers NDJSON, reading one pinned copy of the index.
#[tokio::test]
async fn the_export_streams_ndjson_from_a_point_in_time() {
    let (client, sent) = stub().await;
    let response = http::respond(client).await;
    assert_eq!(response.headers()[axum::http::header::CONTENT_TYPE], "application/x-ndjson");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(body.is_empty());
    let lines: Vec<String> = sent.all().into_iter().map(|sent| sent.line).collect();
    assert!(lines[0].starts_with("POST /orders_") && lines[0].contains("/_search/point_in_time"), "{lines:?}");
}

/// The last page leaves no cursor, so the job marks itself done.
#[tokio::test]
async fn the_last_page_marks_the_job_done() {
    let (client, sent) = stub().await;
    batch_job(client).await.unwrap();
    assert!(MARKED_DONE.load(Ordering::SeqCst));
    assert_eq!(sent.only().json()["size"], json!(1000));
    assert_eq!(
        sent.only().json()["sort"],
        json!([{ "createdAt": { "order": "asc" } }, { "_id": { "order": "asc" } }])
    );
}
