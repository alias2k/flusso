use std::collections::VecDeque;
use std::future::pending;

use sqlx::error::{DatabaseError, ErrorKind};

use super::*;

fn documents() -> Purpose {
    Purpose::Documents(IndexName::try_new("orders").unwrap())
}

#[tokio::test(start_paused = true)]
async fn a_query_is_reported_as_slow_past_its_limit_and_still_answers() {
    let health = SourceHealth::default();
    let query = health.attend(documents(), async {
        sleep(Duration::from_secs(100)).await;
        Ok(7)
    });
    let watched = async {
        sleep(SLOW_QUERY - Duration::from_secs(1)).await;
        let before = health.slow_query();
        sleep(Duration::from_secs(2)).await;
        (before, health.slow_query())
    };

    let (answer, (before, during)) = tokio::join!(query, watched);

    assert_eq!(answer.unwrap(), 7);
    assert_eq!(before, None);
    assert_eq!(
        during,
        Some(SlowQuery {
            running: SLOW_QUERY + Duration::from_secs(1),
            purpose: "building documents of index `orders`".to_owned(),
        })
    );
    assert_eq!(health.slow_query(), None, "it ended");
}

#[tokio::test(start_paused = true)]
async fn the_slow_query_is_the_one_running_longest() {
    let health = SourceHealth::default();
    let keys = health.attend(Purpose::CATALOG, pending::<sqlx::Result<()>>());
    let later = health.attend(documents(), pending::<sqlx::Result<()>>());
    let watched = async {
        sleep(Duration::from_secs(60)).await;
        health.slow_query().unwrap()
    };

    let slow = tokio::select! {
        slow = watched => slow,
        _ = async { tokio::join!(keys, async { sleep(Duration::from_secs(5)).await; later.await }) } => unreachable!(),
    };

    assert_eq!(slow.purpose, "reading the catalog");
    assert_eq!(slow.running, Duration::from_secs(60));
}

#[tokio::test]
async fn a_dropped_query_is_forgotten() {
    let health = SourceHealth::default();

    let dropped = timeout(
        Duration::from_millis(5),
        health.attend(documents(), pending::<sqlx::Result<()>>()),
    )
    .await;

    assert!(dropped.is_err());
    assert!(health.lock_running().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_silence_fails_the_queries_running_and_no_later_one() {
    let health = SourceHealth::default();
    let running = health.attend(documents(), pending::<sqlx::Result<()>>());
    let silence = async {
        sleep(Duration::from_secs(1)).await;
        health.0.silences.send_modify(|count| *count += 1);
    };

    let (failed, ()) = tokio::join!(running, silence);
    let later = health.attend(documents(), async { Ok(()) }).await;

    let error = failed.unwrap_err().to_string();
    assert!(error.contains("went silent"), "{error}");
    later.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_small_question_waits_longer_only_while_the_server_is_busy() {
    let started = Instant::now();
    let health = SourceHealth::default();
    health.0.busy.store(true, Ordering::Relaxed);
    let recovers = async {
        sleep(Duration::from_secs(25)).await;
        health.0.busy.store(false, Ordering::Relaxed);
    };

    let (answer, ()) = tokio::join!(health.answer_soon(pending::<sqlx::Result<()>>()), recovers);

    answer.unwrap_err();
    assert_eq!(started.elapsed(), ANSWER_WITHIN * 3);
}

/// What a connection does with each question, or with being opened.
#[derive(Debug, Clone, Copy)]
enum Does {
    Answer,
    AnswerAfter(Duration),
    /// The server says no.
    TurnAway,
    /// The connection fails.
    Refuse,
    Nothing,
}

#[derive(Debug)]
struct TooManyConnections;

impl fmt::Display for TooManyConnections {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for TooManyConnections {}

impl DatabaseError for TooManyConnections {
    fn message(&self) -> &str {
        "sorry, too many clients already"
    }

    fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
        self
    }

    fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
        self
    }

    fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        self
    }

    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

impl Does {
    async fn act(self) -> sqlx::Result<()> {
        match self {
            Self::Answer => Ok(()),
            Self::AnswerAfter(delay) => {
                sleep(delay).await;
                Ok(())
            }
            Self::TurnAway => Err(sqlx::Error::Database(Box::new(TooManyConnections))),
            Self::Refuse => Err(sqlx::Error::PoolClosed),
            Self::Nothing => pending().await,
        }
    }
}

/// A server that opens the listed connections in turn, each with how its
/// opening goes and what it does with every question.
struct Scripted(Mutex<VecDeque<(Does, Does)>>);

impl Beats for Scripted {
    type Connection = Does;

    async fn connect(&self) -> sqlx::Result<Does> {
        let (opening, asked) = self.0.lock().unwrap().pop_front().unwrap();
        opening.act().await?;
        Ok(asked)
    }

    async fn ask(&self, connection: &mut Does) -> sqlx::Result<()> {
        connection.act().await
    }
}

fn heartbeat(open: Option<Does>, later: &[(Does, Does)]) -> Heartbeat<Scripted> {
    Heartbeat {
        server: Scripted(Mutex::new(later.iter().copied().collect())),
        connection: open,
    }
}

#[tokio::test(start_paused = true)]
async fn a_beat_on_an_open_connection_tells_silent_from_busy() {
    const ANSWERED: (Does, Does) = (Does::Answer, Does::Answer);
    const LATE: Does = Does::AnswerAfter(Duration::from_secs(15));
    for (open, fresh, pulse, keeps) in [
        (Does::Answer, ANSWERED, Pulse::Heard, true),
        (Does::Refuse, ANSWERED, Pulse::Heard, false),
        (LATE, (Does::Answer, Does::Nothing), Pulse::Heard, true),
        (Does::Nothing, ANSWERED, Pulse::Silent, true),
        (
            Does::Nothing,
            (Does::Refuse, Does::Nothing),
            Pulse::Silent,
            false,
        ),
        (
            Does::Nothing,
            (Does::Nothing, Does::Nothing),
            Pulse::Silent,
            false,
        ),
        (
            Does::Nothing,
            (Does::Answer, Does::Nothing),
            Pulse::Busy,
            true,
        ),
        (
            Does::Nothing,
            (Does::TurnAway, Does::Nothing),
            Pulse::Busy,
            true,
        ),
    ] {
        let mut heartbeat = heartbeat(Some(open), &[fresh]);

        assert_eq!(heartbeat.beat().await, pulse, "{open:?} {fresh:?}");
        assert_eq!(heartbeat.connection.is_some(), keeps, "{open:?} {fresh:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_silence_behind_a_busy_moment_is_found_by_the_next_beat() {
    let mut heartbeat = heartbeat(
        Some(Does::Nothing),
        &[
            (Does::TurnAway, Does::Nothing),
            (Does::Answer, Does::Answer),
        ],
    );

    assert_eq!(heartbeat.beat().await, Pulse::Busy);
    assert_eq!(heartbeat.beat().await, Pulse::Silent);
}

#[tokio::test(start_paused = true)]
async fn a_beat_with_no_connection_opens_one() {
    for (fresh, pulse, keeps) in [
        ((Does::Answer, Does::Answer), Pulse::Heard, true),
        ((Does::TurnAway, Does::Answer), Pulse::Heard, false),
        ((Does::Refuse, Does::Answer), Pulse::Heard, false),
        ((Does::Nothing, Does::Answer), Pulse::Silent, false),
        ((Does::Answer, Does::Nothing), Pulse::Busy, false),
    ] {
        let mut heartbeat = heartbeat(None, &[fresh]);

        assert_eq!(heartbeat.beat().await, pulse, "{fresh:?}");
        assert_eq!(heartbeat.connection.is_some(), keeps, "{fresh:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn silent_connections_are_noticed_within_thirty_seconds() {
    let started = Instant::now();
    let (found, mut finds) = tokio::sync::mpsc::unbounded_channel();
    // The connection dies right after it answered the first beat.
    let heartbeat = heartbeat(
        None,
        &[
            (Does::Answer, Does::AnswerAfter(Duration::ZERO)),
            (Does::Nothing, Does::Nothing),
        ],
    );
    let dies = async {
        let mut heartbeat = heartbeat;
        assert_eq!(heartbeat.beat().await, Pulse::Heard);
        heartbeat.connection = Some(Does::Nothing);
        sleep(BEAT_EVERY).await;
        heartbeat
            .run(move |pulse| {
                assert_eq!(pulse, Pulse::Silent);
                found.send(Instant::now()).unwrap();
            })
            .await;
    };

    let noticed = tokio::select! {
        noticed = finds.recv() => noticed.unwrap(),
        () = dies => unreachable!(),
    };

    assert_eq!(noticed - started, Duration::from_secs(30));
}

#[tokio::test]
async fn the_heartbeat_ends_with_the_last_handle() {
    let health = SourceHealth::default();
    health
        .watch("postgres://unused@127.0.0.1:1/unused")
        .unwrap();
    health
        .watch("postgres://unused@127.0.0.1:1/unused")
        .unwrap();
    let shared = Arc::downgrade(&health.0);
    let other = health.clone();

    drop(health);
    assert!(shared.upgrade().is_some());
    drop(other);

    assert!(shared.upgrade().is_none(), "the task holds none");
}

#[test]
fn a_url_sqlx_refuses_fails_the_caller() {
    assert!(SourceHealth::default().watch("not a url").is_err());
}
