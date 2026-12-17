use super::*;

fn fresh() -> Freshness {
    Freshness {
        state: State::Idle,
        closed: false,
        age: Duration::from_secs(60),
        idle: Duration::from_secs(5),
        untested: Duration::from_secs(5),
    }
}

#[test]
fn a_closed_connection_is_never_lent() {
    let closed = Freshness {
        closed: true,
        untested: Duration::ZERO,
        ..fresh()
    };
    assert!(matches!(on_lend(&closed), Lending::Discard(_)));
    assert!(expired(&closed));
}

#[test]
fn a_connection_past_its_lifetime_is_closed() {
    let old = Freshness {
        age: MAX_LIFETIME + Duration::from_secs(1),
        ..fresh()
    };
    assert!(matches!(on_lend(&old), Lending::Discard(_)));
    assert!(expired(&old));
}

#[test]
fn an_idle_connection_past_ten_minutes_is_closed() {
    let idle = Freshness {
        idle: IDLE_TIMEOUT + Duration::from_secs(1),
        ..fresh()
    };
    assert!(matches!(on_lend(&idle), Lending::Discard(_)));
    assert!(expired(&idle));
    assert!(!expired(&fresh()));
}

#[test]
fn one_tested_within_a_second_is_lent_untested() {
    let just = Freshness {
        untested: JUST_TESTED,
        ..fresh()
    };
    assert_eq!(on_lend(&just), Lending::Ready);
}

#[test]
fn one_tested_earlier_is_tested() {
    let earlier = Freshness {
        untested: JUST_TESTED + Duration::from_millis(1),
        ..fresh()
    };
    assert_eq!(on_lend(&earlier), Lending::Test);
}

#[test]
fn a_connection_dropped_mid_query_is_cancelled_and_discarded() {
    let in_query = Freshness {
        state: State::InQuery,
        ..fresh()
    };
    assert_eq!(on_return(&in_query), Returned::Cancel);
}

#[test]
fn a_cut_connection_dropped_mid_query_is_discarded_without_a_cancel() {
    let cut = Freshness {
        state: State::InQuery,
        closed: true,
        ..fresh()
    };
    assert!(matches!(on_return(&cut), Returned::Discard(_)));
}

#[test]
fn a_statement_dropped_inside_a_transaction_is_cancelled_and_discarded() {
    let running = Freshness {
        state: State::InTransactionQuery,
        ..fresh()
    };
    assert_eq!(on_return(&running), Returned::Cancel);
}

#[test]
fn a_connection_dropped_mid_transaction_is_discarded() {
    let open = Freshness {
        state: State::InTransaction,
        ..fresh()
    };
    assert!(matches!(on_return(&open), Returned::Discard(_)));
}

#[test]
fn a_broken_connection_is_discarded() {
    let broken = Freshness {
        state: State::Broken,
        ..fresh()
    };
    assert!(matches!(on_return(&broken), Returned::Discard(_)));
}

#[test]
fn a_closed_or_expired_one_is_discarded() {
    let closed = Freshness {
        closed: true,
        ..fresh()
    };
    let old = Freshness {
        age: MAX_LIFETIME + Duration::from_secs(1),
        ..fresh()
    };
    assert!(matches!(on_return(&closed), Returned::Discard(_)));
    assert!(matches!(on_return(&old), Returned::Discard(_)));
}

#[test]
fn a_connection_whose_statement_just_succeeded_is_returned_untested() {
    let answered = Freshness {
        untested: Duration::ZERO,
        ..fresh()
    };
    let answered_a_second_ago = Freshness {
        untested: JUST_TESTED,
        ..fresh()
    };
    assert_eq!(on_return(&answered), Returned::Keep);
    assert_eq!(on_return(&answered_a_second_ago), Returned::Keep);
}

#[test]
fn one_not_answered_within_a_second_is_tested() {
    let tested_long_ago = Freshness {
        untested: Duration::from_secs(600),
        idle: Duration::from_secs(600),
        ..fresh()
    };
    let failed = Freshness {
        untested: Duration::MAX,
        ..fresh()
    };
    assert_eq!(on_return(&fresh()), Returned::Test);
    assert_eq!(on_return(&tested_long_ago), Returned::Test);
    assert_eq!(on_return(&failed), Returned::Test);
}

#[test]
fn a_connection_just_answered_but_mid_query_or_in_a_transaction_is_not_kept() {
    let in_query = Freshness {
        state: State::InQuery,
        untested: Duration::ZERO,
        ..fresh()
    };
    let in_transaction = Freshness {
        state: State::InTransaction,
        untested: Duration::ZERO,
        ..fresh()
    };
    let closed = Freshness {
        closed: true,
        untested: Duration::ZERO,
        ..fresh()
    };
    assert_eq!(on_return(&in_query), Returned::Cancel);
    assert!(matches!(on_return(&in_transaction), Returned::Discard(_)));
    assert!(matches!(on_return(&closed), Returned::Discard(_)));
}

#[test]
fn batch_execute_refuses_transaction_control() {
    let refused = [
        "BEGIN",
        "start transaction",
        " COMMIT",
        "END",
        "ROLLBACK",
        "ABORT",
        "SAVEPOINT a",
        "RELEASE a",
        "PREPARE TRANSACTION 'x'",
        "CREATE TABLE t (v int); BEGIN",
        "SELECT 1;\n  commit",
        "DO $$ BEGIN PERFORM 1; END $$; COMMIT",
        "SELECT '$$'; BEGIN",
    ];
    for sql in refused {
        assert!(
            matches!(refuse_transaction_control(sql), Err(SqlError::Setup(_))),
            "{sql:?}"
        );
    }
    let allowed = [
        "SELECT 1",
        "CREATE TABLE begin_log (v int)",
        "SET LOCAL statement_timeout = 0",
        "PREPARE plan AS SELECT 1",
        "ALTER TABLE t ADD COLUMN ended boolean",
        "DO $$ BEGIN RAISE NOTICE 'x'; END $$",
        "DO $body$ BEGIN PERFORM 1; COMMIT; END $body$; SELECT 1",
        "SELECT 'a;begin'; SELECT \"x;commit\" FROM t",
        "ALTER TABLE \"x; commit\" REPLICA IDENTITY FULL",
        "",
    ];
    for sql in allowed {
        assert!(refuse_transaction_control(sql).is_ok(), "{sql:?}");
    }
}
