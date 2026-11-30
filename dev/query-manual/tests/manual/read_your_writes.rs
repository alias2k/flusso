//! `docs/src/query/read-your-writes.md`.
use diesel::pg::Pg;
use diesel_async::AsyncConnection;
use flusso_query::{Client, FlussoRoot};

use crate::stub::stub;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

fn connect() -> crate::Fallible {
// ANCHOR: connect
use flusso_query::Client;

let client = Client::connect("https://opensearch:9200")?
    .flusso("http://flusso:9464")?      // flusso's public address, the one serving /status
    .fence_sink("primary");             // the [sinks.<name>] this cluster is fed by
// ANCHOR_END: connect
    Ok(())
}

struct NewUser;

async fn save_user<C>(conn: &mut C, user: &NewUser) -> crate::Fallible
where
    C: AsyncConnection<Backend = Pg> + Send,
{
    Ok(())
}

async fn position<C>(mut conn: C, user: NewUser) -> crate::Fallible
where
    C: AsyncConnection<Backend = Pg> + Send,
{
// ANCHOR: position
use flusso_query::position;

save_user(&mut conn, &user).await?;                                  // the write commits
let position = position::diesel_async::current(&mut conn).await?;   // then the position
// ANCHOR_END: position
    Ok(())
}

/// The page's table names the sync driver's call too.
fn sync_position<C>(conn: &mut C) -> crate::Fallible<String>
where
    C: diesel::Connection<Backend = Pg> + diesel::connection::LoadConnection,
{
    Ok(flusso_query::position::diesel::current(conn)?)
}

async fn fenced(client: Client, position: String, id: i32, team: String) -> crate::Fallible {
// ANCHOR: fenced
let fresh = client.after(&position);

let user = User::get(&fresh, id).await?;                 // waits until applied
let page = User::query()
    .filter(User::team().eq(team))
    .send(&fresh)                                        // waits until searchable
    .await?;
// ANCHOR_END: fenced
    Ok(())
}

async fn explicit(client: Client, position: String) -> crate::Fallible {
// ANCHOR: explicit
client.wait(&position).await?;           // searchable on every index: every read sees the commit
client.wait_on(&position, &["users"]).await?;  // searchable on these indexes only
client.wait_applied(&position).await?;   // applied: a get sees it; returns sooner under a backlog
// ANCHOR_END: explicit
    Ok(())
}

fn respond(user: Option<User>) {}

fn respond_accepted() {}

async fn timeout(client: Client, position: String, id: i32) -> crate::Fallible {
// ANCHOR: timeout
use flusso_query::Error;

match User::get(&client.after(&position), id).await {
    Ok(user) => respond(user),
    Err(Error::FenceTimeout { .. }) => respond_accepted(),   // saved; the index will catch up
    Err(error) => return Err(error.into()),
}
// ANCHOR_END: timeout
    Ok(())
}

/// A client fenced on flusso, both at the stub's address.
async fn fenced_client() -> (Client, crate::stub::Recorded) {
    let (client, sent) = stub().await;
    let base = sent.base();
    (client.flusso(&base).unwrap(), sent)
}

/// "waits until applied" before the `get`, "waits until searchable" before the
/// search: both reads go through the fenced client.
#[tokio::test]
async fn each_read_waits_on_its_level_before_it_reads() {
    let (client, sent) = fenced_client().await;
    fenced(client, "0/16B6C50".to_owned(), 7, "core".to_owned()).await.unwrap();
    let lines: Vec<String> = sent.all().into_iter().map(|sent| sent.line).collect();
    assert_eq!(lines.len(), 4, "{lines:#?}");
    assert!(lines[0].starts_with("GET /wait?") && lines[0].contains("until=applied"), "{lines:#?}");
    assert!(lines[0].contains("position=0%2F16B6C50") && lines[0].contains("index=users"), "{lines:#?}");
    assert!(lines[1].starts_with("GET /users_") && lines[1].contains("/_doc/7"), "{lines:#?}");
    assert!(lines[2].starts_with("GET /wait?") && lines[2].contains("until=searchable"), "{lines:#?}");
    assert!(lines[3].starts_with("POST /users_") && lines[3].contains("/_search"), "{lines:#?}");
    assert_eq!(
        sent.all()[3].json()["query"],
        serde_json::json!({ "bool": { "filter": [{ "term": { "team": "core" } }] } })
    );
}

/// The three explicit waits: searchable everywhere, searchable on `users`,
/// applied; each asks flusso and reads nothing.
#[tokio::test]
async fn an_explicit_wait_asks_flusso_at_its_level_and_reads_nothing() {
    let (client, sent) = fenced_client().await;
    explicit(client, "0/16B6C50".to_owned()).await.unwrap();
    let lines: Vec<String> = sent.all().into_iter().map(|sent| sent.line).collect();
    assert_eq!(lines.len(), 3, "{lines:#?}");
    assert!(lines.iter().all(|line| line.starts_with("GET /wait?")), "{lines:#?}");
    assert!(lines[0].contains("until=searchable") && !lines[0].contains("index="), "{lines:#?}");
    assert!(lines[1].contains("until=searchable") && lines[1].contains("index=users"), "{lines:#?}");
    assert!(lines[2].contains("until=applied") && !lines[2].contains("index="), "{lines:#?}");
}
