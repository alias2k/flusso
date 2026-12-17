#![allow(clippy::unwrap_used)]

use super::*;

fn refused() -> ServerError {
    ServerError {
        code: SqlState::DIVISION_BY_ZERO,
        message: "division by zero".to_owned(),
        detail: Some("the divisor was 0".to_owned()),
        hint: Some("divide by something else".to_owned()),
        routine: Some("int4div".to_owned()),
    }
}

#[test]
fn a_server_error_keeps_its_message_detail_and_hint() {
    assert_eq!(
        SqlError::Server(refused()).to_string(),
        "division by zero\nDETAIL: the divisor was 0\nHINT: divide by something else"
    );
    let bare = ServerError::new(SqlState::QUERY_CANCELED, "canceling statement");
    assert_eq!(SqlError::Server(bare).to_string(), "canceling statement");
}

#[test]
fn a_driver_error_renders_every_cause_once() {
    let error = "port=notanumber"
        .parse::<tokio_postgres::Config>()
        .unwrap_err();
    let cause = std::error::Error::source(&error).unwrap().to_string();
    let text = SqlError::from_driver(error).to_string();
    assert!(text.starts_with("invalid connection string: "), "{text}");
    assert_eq!(text.matches(&cause).count(), 1, "{text}");
}

#[test]
fn a_closed_connection_names_how_it_ended() {
    let closed = |ending| SqlError::Closed { ending }.to_string();
    assert_eq!(
        closed(Some(Ending::Server(ServerError::new(
            SqlState::ADMIN_SHUTDOWN,
            "terminating connection due to administrator command",
        )))),
        "connection closed: the server ended it: terminating connection due to administrator command"
    );
    assert_eq!(
        closed(Some(Ending::Io {
            kind: io::ErrorKind::TimedOut,
            text: "error communicating with the server: Connection timed out (os error 110)"
                .to_owned(),
        })),
        "connection closed: error communicating with the server: Connection timed out (os error 110)"
    );
    assert_eq!(
        closed(Some(Ending::Closed(
            "the server closed the socket without a word".to_owned()
        ))),
        "connection closed: the server closed the socket without a word"
    );
    assert_eq!(
        closed(None),
        "connection closed: cut after the source went silent"
    );
}

#[test]
fn sqlstate_is_only_a_servers() {
    assert_eq!(
        SqlError::Server(refused()).sqlstate(),
        Some(&SqlState::DIVISION_BY_ZERO)
    );
    for error in [
        SqlError::NoRow,
        SqlError::WentSilent,
        SqlError::Closed { ending: None },
        SqlError::Closed {
            ending: Some(Ending::Server(refused())),
        },
        SqlError::Setup("bad".to_owned()),
    ] {
        assert_eq!(error.sqlstate(), None, "{error:?}");
    }
}

#[test]
fn a_silence_reads_as_before() {
    assert_eq!(
        SqlError::WentSilent.to_string(),
        "the connections to the source went silent: Postgres stopped answering on them without \
         closing them"
    );
    assert_eq!(
        SqlError::NoAnswer {
            within: Duration::from_secs(5)
        }
        .to_string(),
        "no answer within 5s"
    );
}

#[test]
fn a_server_errors_message_leaves_out_its_detail_and_hint() {
    assert_eq!(refused().message(), "division by zero");
}

#[test]
fn a_stale_statement_is_told_by_the_error_itself() {
    let changed = ServerError::new(SqlState::FEATURE_NOT_SUPPORTED, "refused")
        .with_routine("RevalidateCachedQuery");

    assert_eq!(SqlError::Server(changed).stale(), Some(Stale::ResultType));
    assert_eq!(SqlError::Server(refused()).stale(), None);
}
