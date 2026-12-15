use std::collections::VecDeque;
use std::future::pending;
use std::io;

use tokio_postgres::error::SqlState;

use super::*;
use crate::sql::ServerError;

fn documents() -> Purpose {
    Purpose::Documents(IndexName::try_new("orders").unwrap())
}

#[tokio::test(start_paused = true)]
async fn a_query_is_reported_as_slow_past_its_limit_and_still_answers() {
    let health = SourceHealth::default();
    let query = health.attend(documents(), async {
        sleep(Duration::from_secs(100)).await;
        Ok::<_, SqlError>(7)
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
    let keys = health.attend(
        Purpose::CATALOG,
        pending::<std::result::Result<(), SqlError>>(),
    );
    let later = health.attend(documents(), pending::<std::result::Result<(), SqlError>>());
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
        health.attend(documents(), pending::<std::result::Result<(), SqlError>>()),
    )
    .await;

    assert!(dropped.is_err());
    assert!(health.lock_running().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_silence_fails_the_queries_running_and_no_later_one() {
    let health = SourceHealth::default();
    let running = health.attend(documents(), pending::<std::result::Result<(), SqlError>>());
    let silence = async {
        sleep(Duration::from_secs(1)).await;
        health.0.silences.send_modify(|count| *count += 1);
    };

    let (failed, ()) = tokio::join!(running, silence);
    let later = health
        .attend(documents(), async { Ok::<_, SqlError>(()) })
        .await;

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

    let (answer, ()) = tokio::join!(
        health.answer_soon(pending::<std::result::Result<(), SqlError>>()),
        recovers
    );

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
    /// The server refuses the login.
    RefuseLogin,
    /// No socket.
    Refuse,
    /// The connection had ended, as said.
    Close(Ends),
    Nothing,
}

/// How a connection ended.
#[derive(Debug, Clone, Copy)]
enum Ends {
    /// Keepalive declared the path dead.
    TimedOut,
    /// The server ended the session.
    Server,
    /// The server closed the socket.
    Socket,
}

impl Does {
    async fn act(self) -> std::result::Result<(), SqlError> {
        match self {
            Self::Answer => Ok(()),
            Self::AnswerAfter(delay) => {
                sleep(delay).await;
                Ok(())
            }
            Self::TurnAway => Err(SqlError::Server(ServerError::new(
                SqlState::TOO_MANY_CONNECTIONS,
                "sorry, too many clients already",
            ))),
            Self::RefuseLogin => Err(SqlError::Server(ServerError::new(
                SqlState::INVALID_PASSWORD,
                "password authentication failed for user \"flusso\"",
            ))),
            Self::Refuse => Err(SqlError::Connect {
                target: "db:5432".to_owned(),
                source: io::Error::from(io::ErrorKind::ConnectionRefused),
            }),
            Self::Close(ends) => Err(SqlError::Closed {
                ending: Some(match ends {
                    Ends::TimedOut => Ending::Io {
                        kind: io::ErrorKind::TimedOut,
                        text: "error communicating with the server: Connection timed out"
                            .to_owned(),
                    },
                    Ends::Server => Ending::Server(ServerError::new(
                        SqlState::ADMIN_SHUTDOWN,
                        "terminating connection due to administrator command",
                    )),
                    Ends::Socket => {
                        Ending::Closed("the server closed the socket without a word".to_owned())
                    }
                }),
            }),
            Self::Nothing => pending().await,
        }
    }
}

/// A server that opens the listed connections in turn, each with how its
/// opening goes and what it does with every question.
struct Scripted(Mutex<VecDeque<(Does, Does)>>);

impl Beats for Scripted {
    type Connection = Does;

    async fn connect(&self) -> std::result::Result<Does, SqlError> {
        let (opening, asked) = self.0.lock().unwrap().pop_front().unwrap();
        opening.act().await?;
        Ok(asked)
    }

    async fn ask(&self, connection: &mut Does) -> std::result::Result<(), SqlError> {
        connection.act().await
    }
}

fn heartbeat(open: Option<Does>, later: &[(Does, Does)]) -> Heartbeat<Scripted> {
    Heartbeat {
        server: Scripted(Mutex::new(later.iter().copied().collect())),
        connection: open,
        login_warned: Mutex::new(None),
    }
}

#[tokio::test(start_paused = true)]
async fn a_beat_on_an_open_connection_tells_silent_from_busy() {
    const ANSWERED: (Does, Does) = (Does::Answer, Does::Answer);
    const LATE: Does = Does::AnswerAfter(Duration::from_secs(15));
    for (open, fresh, pulse, keeps) in [
        (Does::Answer, ANSWERED, Pulse::Heard, true),
        (Does::TurnAway, ANSWERED, Pulse::Heard, false),
        (Does::Close(Ends::Server), ANSWERED, Pulse::Heard, false),
        (Does::Close(Ends::Socket), ANSWERED, Pulse::Heard, false),
        (Does::Close(Ends::TimedOut), ANSWERED, Pulse::Silent, true),
        (Does::Refuse, ANSWERED, Pulse::Silent, true),
        (
            Does::Close(Ends::TimedOut),
            (Does::Refuse, Does::Nothing),
            Pulse::Silent,
            false,
        ),
        (
            Does::Close(Ends::TimedOut),
            (Does::Answer, Does::Nothing),
            Pulse::Busy,
            false,
        ),
        (
            Does::Close(Ends::TimedOut),
            (Does::TurnAway, Does::Nothing),
            Pulse::Busy,
            false,
        ),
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

#[tokio::test]
async fn a_url_flusso_cannot_read_fails_the_caller() {
    for url in [
        "not a url",
        "postgres://u@db/d?sslmode=sometimes",
        "postgres://u@db/d?port=x",
    ] {
        assert!(SourceHealth::default().watch(url).is_err(), "{url}");
    }
}

/// Counts the silences that reached it.
#[derive(Debug, Default)]
struct Counting(AtomicU64);

impl CutOnSilence for Counting {
    fn condemn(&self) {}

    fn cut(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn hold(health: &SourceHealth) -> Arc<Counting> {
    let holder = Arc::new(Counting::default());
    let weak: Weak<dyn CutOnSilence> = Arc::downgrade(&holder) as Weak<dyn CutOnSilence>;
    health.cut_on_silence(weak);
    holder
}

#[tokio::test]
async fn a_silence_cuts_every_holder_still_alive_once() {
    let health = SourceHealth::default();
    let first = hold(&health);
    let second = hold(&health);
    let dropped = hold(&health);
    drop(dropped);

    health.declare_silent();

    assert_eq!(first.0.load(Ordering::Relaxed), 1);
    assert_eq!(second.0.load(Ordering::Relaxed), 1);
    assert_eq!(health.0.lock_cut().len(), 2, "the dropped holder is pruned");
}

#[test]
fn registering_a_holder_prunes_the_dead_ones() {
    let health = SourceHealth::default();
    let kept = hold(&health);
    for _ in 0..1000 {
        drop(hold(&health));
    }
    assert_eq!(
        health.0.lock_cut().len(),
        2,
        "the kept one and the last registered"
    );
    drop(kept);
}

#[tokio::test]
async fn a_silence_outranks_an_error_ready_in_the_same_poll() {
    let health = SourceHealth::default();
    let failed = health
        .attend(documents(), async {
            health.declare_silent();
            Err::<(), _>(SqlError::Closed { ending: None })
        })
        .await;
    assert!(matches!(failed, Err(SqlError::WentSilent)), "{failed:?}");
}

#[tokio::test]
async fn an_answer_ready_in_the_same_poll_as_a_silence_is_kept() {
    let health = SourceHealth::default();
    let answered = health
        .attend(documents(), async {
            health.declare_silent();
            Ok::<_, SqlError>(7)
        })
        .await;
    assert_eq!(answered.unwrap(), 7);
}

#[tokio::test(start_paused = true)]
async fn attend_serves_sqlx_and_sql_errors_alike() {
    let health = SourceHealth::default();
    let silence = async {
        sleep(Duration::from_secs(1)).await;
        health.declare_silent();
    };
    let (sqlx_query, sql_query, ()) = tokio::join!(
        health.attend(documents(), pending::<sqlx::Result<()>>()),
        health.attend(documents(), pending::<std::result::Result<(), SqlError>>()),
        silence,
    );
    let sqlx_error = sqlx_query.unwrap_err().to_string();
    let sql_error = sql_query.unwrap_err().to_string();
    assert!(sqlx_error.contains("went silent"), "{sqlx_error}");
    assert!(sql_error.contains("went silent"), "{sql_error}");
}

#[tokio::test(start_paused = true)]
async fn a_heartbeat_that_cannot_log_in_says_so_once_a_minute() {
    let heartbeat = heartbeat(None, &[]);
    let refused = Does::RefuseLogin.act().await.unwrap_err();
    assert!(refuses_login(&refused));
    assert!(!refuses_login(&Does::TurnAway.act().await.unwrap_err()));
    assert!(matches!(heartbeat.failed(&refused), Fresh::TurnedAway));

    let now = Instant::now();
    assert!(
        !heartbeat.login_warning_due(now),
        "the first refusal warned"
    );
    assert!(!heartbeat.login_warning_due(now + LOGIN_WARNING_REPEAT - Duration::from_secs(1)));
    assert!(heartbeat.login_warning_due(now + LOGIN_WARNING_REPEAT));
}

#[test]
fn the_mixed_environment_is_refused_while_sqlx_reads_it() {
    let host = Ignored {
        variable: "PGHOST",
        url_key: "host",
        found: Found::Set,
    };
    let error = refuse_mixed_environment(&[host]).unwrap_err().to_string();
    assert!(
        error.contains("PGHOST is set") && error.contains("unset PGHOST"),
        "{error}"
    );
    let application = Ignored {
        variable: "PGAPPNAME",
        url_key: "application_name",
        found: Found::Set,
    };
    assert!(refuse_mixed_environment(&[application]).is_ok());
    assert!(refuse_mixed_environment(&[]).is_ok());
}

#[test]
fn options_from_the_environment_are_refused_even_beside_options_in_the_url() {
    let with_options =
        ConnectSpec::parse("postgres://h/d?options=-c%20statement_timeout%3D0").unwrap();
    let environment = |name: &str| (name == "PGOPTIONS").then(|| "-c search_path=app".to_owned());

    let ignored = with_options.ignored_environment(environment, None);
    let error = refuse_environment_options(environment)
        .unwrap_err()
        .to_string();

    assert!(refuse_mixed_environment(&ignored).is_ok(), "{ignored:?}");
    assert!(
        error.contains("PGOPTIONS is set")
            && error.contains("document builder")
            && error.contains("Unset PGOPTIONS"),
        "{error}"
    );
}

#[test]
fn options_left_out_of_the_url_are_refused_by_the_options_check_alone() {
    let options = Ignored {
        variable: "PGOPTIONS",
        url_key: "options",
        found: Found::Set,
    };

    let mixed = refuse_mixed_environment(&[options]);
    let unset = refuse_environment_options(|_| None);
    let empty = refuse_environment_options(|_| Some(String::new()));

    assert!(mixed.is_ok() && unset.is_ok() && empty.is_ok());
}

#[test]
fn a_password_file_is_named_as_a_file_that_exists() {
    let file = Ignored {
        variable: "~/.pgpass",
        url_key: "password",
        found: Found::Exists,
    };

    let error = refuse_mixed_environment(&[file]).unwrap_err().to_string();

    assert!(
        error.contains("password file ~/.pgpass exists")
            && error.contains("has no password")
            && error.contains("replication-stream check")
            && error.contains("move ~/.pgpass"),
        "{error}"
    );
}
