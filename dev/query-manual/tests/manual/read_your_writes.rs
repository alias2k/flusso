//! `docs/src/query/read-your-writes.md`.
use diesel::pg::Pg;
use diesel_async::AsyncConnection;
use flusso_query::{Client, FlussoRoot};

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
