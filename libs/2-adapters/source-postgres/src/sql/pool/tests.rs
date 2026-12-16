#![allow(clippy::unwrap_used)]

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::Instant;

use super::*;
use crate::sql::Type;

fn is_send<T: Send>(_: T) {}

#[tokio::test]
async fn the_pool_futures_are_send() {
    let pool = Pool::connect_lazy(
        "postgres://u@127.0.0.1:1/d?sslmode=disable",
        PoolOptions::new(1, Session::Plain),
        SourceHealth::default(),
    )
    .unwrap();
    let id = 1_i32;
    let binds = [(&id as _, Type::INT4)];
    is_send(pool.query_one(Purpose::Other("a test"), "SELECT $1", &binds));
    is_send(pool.query(Purpose::Other("a test"), "SELECT 1", &[]));
    is_send(pool.run(Purpose::Other("a test"), |lent| {
        Box::pin(async move { lent.execute("SELECT 1", &[]).await })
    }));
}

/// A query future small enough to sit in a caller that rarely queries: the
/// lend and the query are boxed, not inline.
#[tokio::test]
async fn a_query_future_keeps_the_lend_and_the_query_out_of_line() {
    let pool = Pool::connect_lazy(
        "postgres://u@127.0.0.1:1/d?sslmode=disable",
        PoolOptions::new(1, Session::Plain),
        SourceHealth::default(),
    )
    .unwrap();

    let query = pool.query(Purpose::Other("a test"), "SELECT 1", &[]);
    let run = pool.run(Purpose::Other("a test"), |lent| {
        Box::pin(async move { lent.execute("SELECT 1", &[]).await })
    });

    assert!(size_of_val(&query) < 1024, "{} bytes", size_of_val(&query));
    assert!(size_of_val(&run) < 1024, "{} bytes", size_of_val(&run));
}

#[tokio::test]
async fn a_pool_is_never_built_with_deadpools_default_size() {
    for max_size in [1, 3] {
        let pool = Pool::connect_lazy(
            "postgres://u@127.0.0.1:1/d?sslmode=disable",
            PoolOptions::new(max_size, Session::Plain),
            SourceHealth::default(),
        )
        .unwrap();
        assert_eq!(pool.status().max_size, max_size);
    }
}

/// A server that accepts every connection and never answers.
async fn unanswering() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut accepted = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            accepted.push(socket);
        }
    });
    port
}

fn unanswered_pool(port: u16, options: PoolOptions) -> Pool {
    Pool::connect_lazy(
        &format!("postgres://u@127.0.0.1:{port}/d?sslmode=disable"),
        options,
        SourceHealth::default(),
    )
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_lend_is_bounded_as_a_whole() {
    let wait = Duration::from_secs(4);
    let pool = unanswered_pool(
        unanswering().await,
        PoolOptions::new(1, Session::Plain).wait(wait),
    );

    let started = Instant::now();
    let lent = pool.lend().await;

    assert!(
        matches!(lent, Err(SqlError::ConnectTimedOut { within }) if within == wait),
        "{lent:?}"
    );
    assert!(started.elapsed() < CREATE_WITHIN, "{:?}", started.elapsed());
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_answers_is_a_connect_timeout_not_a_full_pool() {
    let pool = unanswered_pool(unanswering().await, PoolOptions::new(1, Session::Plain));

    let lent = pool.lend().await;

    assert!(
        matches!(lent, Err(SqlError::ConnectTimedOut { within }) if within == DEFAULT_WAIT),
        "{lent:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_lend_waiting_for_a_slot_another_lend_holds_is_a_pool_timeout() {
    let wait = Duration::from_secs(4);
    let pool = unanswered_pool(
        unanswering().await,
        PoolOptions::new(1, Session::Plain).wait(wait),
    );
    let opening = pool.clone();
    let holder = tokio::spawn(async move { opening.shared.pool.get().await.map(drop) });
    tokio::time::sleep(Duration::from_secs(1)).await;

    let lent = pool.lend().await;

    assert!(
        matches!(lent, Err(SqlError::PoolTimedOut { waited }) if waited == wait),
        "{lent:?}"
    );
    holder.abort();
}

#[tokio::test(start_paused = true)]
async fn a_lend_within_a_shorter_bound_gives_up_by_it_while_the_pool_waits_longer() {
    let pool = unanswered_pool(unanswering().await, PoolOptions::new(1, Session::Plain));
    let opening = pool.clone();
    let holder = tokio::spawn(async move { opening.shared.pool.get().await.map(drop) });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let within = Duration::from_millis(100);

    let started = Instant::now();
    let lent = pool.lending_within(within).lend().await;

    assert!(
        matches!(lent, Err(SqlError::PoolTimedOut { waited }) if waited == within),
        "{lent:?}"
    );
    assert_eq!(started.elapsed(), within);
    assert_eq!(pool.wait, DEFAULT_WAIT);
    assert_eq!(pool.lending_within(DEFAULT_WAIT * 2).wait, DEFAULT_WAIT);
    holder.abort();
}

/// How a [`scripted`] server answers one startup.
#[derive(Clone, Copy)]
enum Answer {
    Refuse(&'static str),
    Accept,
}

/// A server that answers each connection's startup with the next of
/// `answers`, then accepts every later one and keeps it open without
/// answering anything else. Counts the connections.
async fn scripted(listener: TcpListener, answers: Vec<Answer>) -> Arc<AtomicU64> {
    let accepted = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&accepted);
    tokio::spawn(async move {
        let mut answers = answers.into_iter();
        let mut open = Vec::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let answer = answers.next().unwrap_or(Answer::Accept);
            let mut length = [0; 4];
            socket.read_exact(&mut length).await.unwrap();
            let mut startup = vec![0; usize::try_from(u32::from_be_bytes(length)).unwrap() - 4];
            socket.read_exact(&mut startup).await.unwrap();
            socket.write_all(&startup_answer(answer)).await.unwrap();
            open.push(socket);
        }
    });
    accepted
}

fn startup_answer(answer: Answer) -> Vec<u8> {
    match answer {
        Answer::Accept => {
            let mut bytes = vec![b'R', 0, 0, 0, 8, 0, 0, 0, 0];
            bytes.extend_from_slice(&[b'K', 0, 0, 0, 12, 0, 0, 0, 42, 0, 0, 0, 7]);
            bytes.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
            bytes
        }
        Answer::Refuse(code) => {
            let mut fields = Vec::new();
            for (tag, text) in [(b'S', "FATAL"), (b'C', code), (b'M', "not now")] {
                fields.push(tag);
                fields.extend_from_slice(text.as_bytes());
                fields.push(0);
            }
            fields.push(0);
            let length = u32::try_from(fields.len() + 4).unwrap();
            let mut bytes = vec![b'E'];
            bytes.extend_from_slice(&length.to_be_bytes());
            bytes.extend_from_slice(&fields);
            bytes
        }
    }
}

/// A pool with no heartbeat, so the server counts only the lends' connections.
fn bare_pool(port: u16, wait: Duration) -> Pool {
    Pool::unwatched(
        &format!("postgres://u@127.0.0.1:{port}/d?sslmode=disable"),
        PoolOptions::new(1, Session::Bare).wait(wait),
    )
    .unwrap()
}

#[tokio::test]
async fn a_server_listening_late_within_the_wait_is_reached() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let late = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        scripted(listener, Vec::new()).await
    });
    let pool = bare_pool(port, Duration::from_secs(5));

    let lent = pool.lend().await;

    assert!(lent.is_ok(), "{lent:?}");
    assert_eq!(late.await.unwrap().load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_server_not_yet_accepting_connections_is_tried_again() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = scripted(
        listener,
        vec![Answer::Refuse("57P03"), Answer::Refuse("57P03")],
    )
    .await;
    let pool = bare_pool(port, Duration::from_secs(5));

    let lent = pool.lend().await;

    assert!(lent.is_ok(), "{lent:?}");
    assert_eq!(accepted.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_refused_password_fails_at_once() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = scripted(listener, vec![Answer::Refuse("28P01")]).await;
    let pool = bare_pool(port, Duration::from_secs(5));

    let lent = pool.lend().await;

    assert!(
        matches!(&lent, Err(SqlError::Server(server)) if *server.code() == SqlState::INVALID_PASSWORD),
        "{lent:?}"
    );
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_port_nothing_listens_on_is_reported_as_refused_once_the_wait_runs_out() {
    let wait = Duration::from_millis(300);
    let pool = bare_pool(1, wait);

    let started = std::time::Instant::now();
    let lent = pool.lend().await;

    assert!(
        matches!(&lent, Err(SqlError::Connect { source, .. }) if source.kind() == io::ErrorKind::ConnectionRefused),
        "{lent:?}"
    );
    assert!(
        started.elapsed() >= wait / 2 && started.elapsed() <= wait * 2,
        "{:?}",
        started.elapsed()
    );
}

/// Drops the connection it holds when a silence reaches it, as a query woken
/// by the silence does before the pool is cut.
#[derive(Debug, Default)]
struct DropsOnSilence(Mutex<Option<Lent>>);

impl CutOnSilence for DropsOnSilence {
    fn condemn(&self) {}

    fn cut(&self) {
        drop(self.0.lock().unwrap().take());
    }
}

#[tokio::test]
async fn a_connection_dropped_as_the_silence_is_declared_sends_no_cancel() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = scripted(listener, Vec::new()).await;
    let pool = bare_pool(port, Duration::from_secs(5));
    let health = pool.shared.health.clone();
    let woken = Arc::new(DropsOnSilence::default());
    health.cut_on_silence(Arc::downgrade(&woken) as Weak<dyn CutOnSilence>);
    health.cut_on_silence(Arc::downgrade(&pool.shared) as Weak<dyn CutOnSilence>);
    let mut lent = pool.lend().await.unwrap();
    let abandoned =
        tokio::time::timeout(Duration::from_millis(100), lent.execute("SELECT 1", &[])).await;
    assert!(abandoned.is_err(), "{abandoned:?}");
    *woken.0.lock().unwrap() = Some(lent);

    health.declare_silent();
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert!(woken.0.lock().unwrap().is_none());
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_connection_lent_across_a_cut_is_discarded_without_a_cancel() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = scripted(listener, Vec::new()).await;
    let pool = bare_pool(port, Duration::from_secs(5));
    let mut lent = pool.lend().await.unwrap();
    let abandoned =
        tokio::time::timeout(Duration::from_millis(100), lent.execute("SELECT 1", &[])).await;
    assert!(abandoned.is_err(), "{abandoned:?}");

    pool.shared.pool.manager().sockets.cut_all();
    drop(lent);
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}
