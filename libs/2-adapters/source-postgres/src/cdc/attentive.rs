//! Notices a replication connection that died without a word.
//!
//! A connection a middlebox dropped, or whose server froze, delivers no event
//! and no error, so waiting on it looks the same as a database with nothing to
//! say. Postgres offers the difference: a walsender that has heard nothing for
//! half its `wal_sender_timeout` pings the client, and ends once it has heard
//! nothing for all of it. The session asks for a short one ([`ping_setting`]),
//! so an idle connection speaks within half of [`SILENT_AFTER`].
//!
//! Silence alone proves nothing, though: a walsender decoding a transaction it
//! streams little of (a rewritten table, before Postgres 16) or sending one
//! huge value delivers no event for minutes. So [`Attentive`] asks the server,
//! over SQL, whether the walsender still serves the slot. One whose connection
//! died has heard nothing from flusso either, and is gone by then; one at work
//! stays, because the client's idle reports reach it.
//!
//! ```text
//! last event ── 15 s ── server pings ── 15 s ── ask ── walsender gone ── silent
//!                                                └── still there: ask again
//! ```
//!
//! The same timeout frees the slot for the next connection. A server that
//! refuses the question out loud (no connection slot free, a pooler with none
//! left) says nothing about the stream: it is asked again.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::time::Duration;

use pgwire_replication::{Lsn, PgWireError, ReplicationEvent};
use tokio::time::{Instant, sleep_until};

use super::stream::Replication;
use crate::source_health::{ANSWER_WITHIN, Purpose};
use crate::sql::{self, SqlError, Type};

/// How long a connection stays quiet before it is suspected: the server's
/// `wal_sender_timeout` for the session, so two of its pings. Half of
/// Postgres's default, which leaves fifteen seconds for a ping to cross a slow
/// link.
pub(super) const SILENT_AFTER: Duration = Duration::from_secs(30);

/// The pause before a walsender found at work is asked about again.
const ASK_AGAIN: Duration = Duration::from_secs(5);

/// How long the question waits for a connection of the admin pool. Past it
/// the pool answers with the server's last refusal, or that it is full, both
/// refusals, before [`ANSWER_WITHIN`] would call the server silent.
pub(super) const QUESTION_LEND: Duration = Duration::from_secs(7);

// The lend's last refusal must come back with room left for the question's
// round trip.
const _: () = assert!(QUESTION_LEND.as_secs() + 2 <= ANSWER_WITHIN.as_secs());

/// How often the warning that the server refused the question repeats.
const REFUSAL_WARNING_REPEAT: Duration = Duration::from_secs(60);

/// The session setting that makes the server ping every half of
/// [`SILENT_AFTER`], whatever the server or role sets.
pub(super) fn ping_setting() -> String {
    format!("SET wal_sender_timeout = '{}s'", SILENT_AFTER.as_secs())
}

/// What a walsender check found.
#[derive(Debug)]
pub(super) enum Asked {
    /// The slot is active under the stream's pid.
    Serves,
    /// It is not: the walsender is gone.
    Gone,
    /// The server refused to answer, so nothing is known about the stream.
    Refused(String),
}

/// The server's end of a replication connection. A seam so tests can stand in
/// for the server.
pub(super) trait Walsender: Clone + Send + Sync + 'static {
    /// What the server says of the walsender.
    ///
    /// # Errors
    ///
    /// The question failed without the server refusing it: no answer, no
    /// route.
    fn serves(self) -> impl Future<Output = Result<Asked, SqlError>> + Send;
}

/// The walsender `pid`, streaming `slot`.
#[derive(Debug, Clone)]
pub(super) struct SlotWalsender {
    /// The admin pool, its lends bounded by [`QUESTION_LEND`].
    pool: sql::Pool,
    slot: String,
    pid: i32,
}

impl SlotWalsender {
    /// The walsender `pid`, asked about on `admin`'s connections, each lend
    /// bounded by [`QUESTION_LEND`].
    pub(super) fn new(admin: &sql::Pool, slot: String, pid: i32) -> Self {
        Self {
            pool: admin.lending_within(QUESTION_LEND),
            slot,
            pid,
        }
    }
}

impl Walsender for SlotWalsender {
    async fn serves(self) -> Result<Asked, SqlError> {
        let binds = [(&self.slot as _, Type::TEXT), (&self.pid as _, Type::INT4)];
        let asked = self.pool.query_one(
            Purpose::Other("checking the replication connection"),
            "SELECT EXISTS (SELECT FROM pg_replication_slots \
             WHERE slot_name = $1 AND active_pid = $2)",
            &binds,
        );
        match self.pool.health().answer_soon(asked).await {
            Ok(row) if sql::get::<bool>(&row, 0)? => Ok(Asked::Serves),
            Ok(_) => Ok(Asked::Gone),
            Err(error @ (SqlError::Server(_) | SqlError::PoolTimedOut { .. })) => {
                Ok(Asked::Refused(error.to_string()))
            }
            Err(error) => Err(error),
        }
    }
}

type Question = Pin<Box<dyn Future<Output = Result<Asked, SqlError>> + Send>>;

/// A replication connection whose [`recv`](Replication::recv) fails once the
/// server has been silent for [`SILENT_AFTER`] and its walsender is gone.
pub(super) struct Attentive<C, W> {
    client: C,
    walsender: W,
    suspect_at: Instant,
    /// The question in flight, kept across dropped `recv`s: the stream loop
    /// drops one many times a second while it holds a transaction.
    asked: Option<Question>,
    /// When the warning that the server refused the question was last given.
    refusal_warned: Option<Instant>,
}

impl<C, W> Attentive<C, W> {
    /// `client`, which just started streaming from `walsender`.
    pub(super) fn new(client: C, walsender: W) -> Self {
        Self {
            client,
            walsender,
            suspect_at: Instant::now() + SILENT_AFTER,
            asked: None,
            refusal_warned: None,
        }
    }
}

/// The answer to `question`; never while there is none.
async fn answer(question: &mut Option<Question>) -> Result<Asked, SqlError> {
    match question {
        Some(question) => question.await,
        None => std::future::pending().await,
    }
}

impl<C: Replication, W: Walsender> Replication for Attentive<C, W> {
    /// Cancel-safe as the client's own `recv` is: what was heard and asked is
    /// kept on `self`. Events queued while nobody polled are taken before any
    /// question, so a stream the engine left alone for a while is not silent.
    async fn recv(&mut self) -> Result<Option<ReplicationEvent>, PgWireError> {
        loop {
            tokio::select! {
                biased;
                received = self.client.recv() => {
                    self.suspect_at = Instant::now() + SILENT_AFTER;
                    self.asked = None;
                    return received;
                }
                serves = answer(&mut self.asked) => {
                    self.asked = None;
                    match serves {
                        Ok(Asked::Serves) => self.suspect_at = Instant::now() + ASK_AGAIN,
                        Ok(Asked::Refused(why)) => {
                            self.warn_refused(&why);
                            self.suspect_at = Instant::now() + ASK_AGAIN;
                        }
                        Ok(Asked::Gone) => return Err(silent("its walsender is gone")),
                        Err(error) => return Err(silent(&format!("asking about it failed: {error}"))),
                    }
                }
                () = sleep_until(self.suspect_at), if self.asked.is_none() => {
                    self.asked = Some(Box::pin(self.walsender.clone().serves()));
                }
            }
        }
    }

    fn update_applied_lsn(&self, lsn: Lsn) {
        self.client.update_applied_lsn(lsn);
    }

    fn close(&mut self, report: Option<Lsn>) -> impl Future<Output = bool> + Send {
        self.client.close(report)
    }
}

impl<C, W> Attentive<C, W> {
    /// Warn that the server refused the question, at most once a minute.
    fn warn_refused(&mut self, why: &str) {
        let now = Instant::now();
        if self
            .refusal_warned
            .is_some_and(|at| now < at + REFUSAL_WARNING_REPEAT)
        {
            return;
        }
        self.refusal_warned = Some(now);
        tracing::warn!(
            reason = why,
            "could not ask the source whether the replication stream is alive; asking again",
        );
    }
}

fn silent(finding: &str) -> PgWireError {
    PgWireError::from(io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "the replication stream went silent: Postgres sent nothing for at least \
             {SILENT_AFTER:?}, and {finding}"
        ),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// A connection that delivers a ping at each of `pings`, then nothing.
    struct Pinging {
        pings: VecDeque<Instant>,
    }

    impl Replication for Pinging {
        async fn recv(&mut self) -> Result<Option<ReplicationEvent>, PgWireError> {
            let Some(at) = self.pings.front().copied() else {
                return std::future::pending().await;
            };
            sleep_until(at).await;
            self.pings.pop_front();
            Ok(Some(ReplicationEvent::KeepAlive {
                wal_end: Lsn::ZERO,
                reply_requested: true,
                server_time_micros: 0,
            }))
        }

        fn update_applied_lsn(&self, _: Lsn) {}
    }

    /// A walsender there until `gone_at`, taking `ANSWERS_IN` to say so.
    #[derive(Clone, Copy)]
    struct Leaves {
        gone_at: Instant,
    }

    const ANSWERS_IN: Duration = Duration::from_secs(1);

    impl Walsender for Leaves {
        async fn serves(self) -> Result<Asked, SqlError> {
            tokio::time::sleep(ANSWERS_IN).await;
            Ok(if Instant::now() < self.gone_at {
                Asked::Serves
            } else {
                Asked::Gone
            })
        }
    }

    #[derive(Clone, Copy)]
    struct Unreachable;

    impl Walsender for Unreachable {
        async fn serves(self) -> Result<Asked, SqlError> {
            Err(SqlError::NoAnswer {
                within: Duration::from_secs(10),
            })
        }
    }

    /// A server that refuses the question until `answers_at`, then says the
    /// walsender is gone.
    #[derive(Clone, Copy)]
    struct TurnsAway {
        answers_at: Instant,
    }

    impl Walsender for TurnsAway {
        async fn serves(self) -> Result<Asked, SqlError> {
            tokio::time::sleep(ANSWERS_IN).await;
            Ok(if Instant::now() < self.answers_at {
                Asked::Refused("sorry, too many clients already".to_owned())
            } else {
                Asked::Gone
            })
        }
    }

    fn seconds(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    fn pinging(after: &[u64], gone_after: u64) -> Attentive<Pinging, Leaves> {
        let now = Instant::now();
        let pings = after.iter().map(|at| now + seconds(*at)).collect();
        let gone_at = now + seconds(gone_after);
        Attentive::new(Pinging { pings }, Leaves { gone_at })
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_connection_that_pings_is_never_asked_about() {
        let started = Instant::now();
        let mut connection = pinging(&[15, 30, 45, 60, 75], 0);

        for _ in 0..5 {
            connection.recv().await.unwrap();
        }

        assert_eq!(started.elapsed(), seconds(75));
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_stops_pinging_fails_once_its_walsender_is_gone() {
        let started = Instant::now();
        let mut connection = pinging(&[15], 0);
        connection.recv().await.unwrap();

        let error = connection.recv().await.unwrap_err();

        assert!(error.to_string().contains("went silent"), "{error}");
        assert!(error.is_transient());
        assert_eq!(started.elapsed(), seconds(15) + SILENT_AFTER + ANSWERS_IN);
    }

    #[tokio::test(start_paused = true)]
    async fn a_walsender_at_work_keeps_its_connection_however_long_it_is_silent() {
        let mut connection = pinging(&[600], u64::from(u32::MAX));

        connection.recv().await.unwrap();

        assert_eq!(connection.suspect_at, Instant::now() + SILENT_AFTER);
    }

    #[tokio::test(start_paused = true)]
    async fn a_walsender_that_leaves_later_is_asked_about_again() {
        let started = Instant::now();

        let error = pinging(&[], 32).recv().await.unwrap_err();

        assert!(error.to_string().contains("walsender is gone"), "{error}");
        assert_eq!(
            started.elapsed(),
            SILENT_AFTER + ANSWERS_IN + ASK_AGAIN + ANSWERS_IN
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_cannot_be_asked_is_silent() {
        let pings = VecDeque::new();
        let mut connection = Attentive::new(Pinging { pings }, Unreachable);

        let error = connection.recv().await.unwrap_err();

        assert!(
            error.to_string().contains("asking about it failed"),
            "{error}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_question_is_asked_again_not_silent() {
        let started = Instant::now();
        let answers_at = started + SILENT_AFTER + seconds(20);
        let mut connection = Attentive::new(
            Pinging {
                pings: VecDeque::new(),
            },
            TurnsAway { answers_at },
        );

        let error = connection.recv().await.unwrap_err();

        assert!(error.to_string().contains("walsender is gone"), "{error}");
        assert!(
            started.elapsed() > SILENT_AFTER + seconds(20),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_dropped_and_taken_up_again_keeps_its_deadline_and_its_question() {
        let started = Instant::now();
        let mut connection = pinging(&[], 0);

        let error = loop {
            let wait = tokio::time::timeout(Duration::from_millis(70), connection.recv());
            if let Ok(received) = wait.await {
                break received.unwrap_err();
            }
        };

        assert!(error.to_string().contains("went silent"), "{error}");
        assert_eq!(started.elapsed(), SILENT_AFTER + ANSWERS_IN);
    }

    #[tokio::test(start_paused = true)]
    async fn events_queued_while_nobody_polled_count_as_heard() {
        let mut connection = pinging(&[15, 30, 45], 0);
        tokio::time::sleep(seconds(300)).await;

        for _ in 0..3 {
            connection.recv().await.unwrap();
        }
    }

    #[test]
    fn the_server_is_asked_to_ping_twice_within_the_silence() {
        assert_eq!(ping_setting(), "SET wal_sender_timeout = '30s'");
    }

    #[tokio::test(start_paused = true)]
    async fn an_admin_pool_with_no_connection_free_is_a_refusal_not_silence() {
        use tokio::net::TcpListener;

        use crate::source_health::SourceHealth;
        use crate::sql::{Pool, PoolOptions, Session};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut unanswered = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                unanswered.push(socket);
            }
        });
        let admin = Pool::connect_lazy(
            &format!("postgres://u@127.0.0.1:{port}/d?sslmode=disable"),
            PoolOptions::new(1, Session::Plain),
            SourceHealth::default(),
        )
        .unwrap();
        let busy = admin.clone();
        let holder = tokio::spawn(async move {
            busy.query_one(Purpose::Other("a test"), "SELECT 1", &[])
                .await
                .map(drop)
        });
        tokio::time::sleep(seconds(1)).await;
        let walsender = SlotWalsender::new(&admin, "flusso".to_owned(), 1);

        let started = Instant::now();
        let asked = walsender.serves().await;

        assert!(matches!(asked, Ok(Asked::Refused(_))), "{asked:?}");
        assert_eq!(started.elapsed(), QUESTION_LEND);
        holder.abort();
    }

    mod live {
        use testcontainers_modules::testcontainers::runners::AsyncRunner;

        use crate::sql::{Pool, PoolOptions, Session};

        use super::*;

        // Regression: #614.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "requires docker"]
        async fn a_refused_connection_is_a_refusal_not_silence() {
            let container = test_postgres::image().start().await.unwrap();
            let port = container.get_host_port_ipv4(5432).await.unwrap();
            let admin =
                format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres?sslmode=disable");
            let setup = Pool::unwatched(&admin, PoolOptions::new(1, Session::Plain)).unwrap();
            setup
                .batch_execute(
                    Purpose::Other("a test"),
                    "CREATE ROLE flusso_limited LOGIN PASSWORD 'limited' CONNECTION LIMIT 0",
                )
                .await
                .unwrap();
            let limited = format!(
                "postgres://flusso_limited:limited@127.0.0.1:{port}/postgres?sslmode=disable"
            );
            let admin = Pool::unwatched(&limited, PoolOptions::new(2, Session::Plain)).unwrap();
            let walsender = SlotWalsender::new(&admin, "flusso".to_owned(), 1);

            let started = Instant::now();
            let asked = walsender.serves().await;

            assert!(started.elapsed() < ANSWER_WITHIN, "{:?}", started.elapsed());
            match asked {
                Ok(Asked::Refused(why)) => {
                    assert!(why.contains("too many connections"), "{why}");
                }
                other => panic!("expected a refusal, got {other:?}"),
            }
        }
    }
}
